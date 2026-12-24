//! Plugins as they run for real: in their own process, against a local server.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::json;
use sluice_core::protocol::PluginChange;
use sluice_core::{ErrorKind, ProxySetting, Resolved};
use sluice_plugin::{Job, Manifest, Package, Registry, Run, Tried};
use sluice_testserver::{Route, TestServer};

fn program() -> PathBuf {
    env!("CARGO_BIN_EXE_try-plugin").into()
}

fn client() -> reqwest::Client {
    sluice_http::build_page_client(&ProxySetting::None, true, &[]).unwrap()
}

fn package(code: &str) -> Package {
    Package {
        manifest: json!({"name":"demo","author":"me","title":"Demo","version":"1.0.0",
            "scripts":[{"event":"onResolve","match":{"urls":["*://127.0.0.1/*"]},"entry":"i.js"}],
            "settings":[{"name":"cookie","type":"string","value":"none"},
                        {"name":"size","type":"number","value":7}]})
        .to_string(),
        scripts: BTreeMap::from([("i.js".to_string(), code.to_string())]),
    }
}

async fn run(code: &str, url: &str, sites: &[&str]) -> Run {
    let package = package(code);
    let manifest = Manifest::parse(package.manifest.as_bytes()).unwrap();
    let sites: Vec<String> = sites.iter().map(|s| s.to_string()).collect();
    sluice_plugin::resolve(Job {
        program: &program(),
        client: &client(),
        package: &package,
        manifest: &manifest,
        sites: &sites,
        settings: BTreeMap::from([("cookie".to_string(), json!("sid=1"))]),
        storage: BTreeMap::from([("kept".to_string(), "before".to_string())]),
        url,
    })
    .await
}

/// Runs code that checks itself and returns `ctx.res` from the list `out`.
async fn texts(code: &str) -> Vec<String> {
    let code = format!(
        "gopeed.events.onResolve(async (ctx) => {{ const out = []; {code};
         ctx.res = {{ files: out.map((o) => ({{ name: 'x', path: '', req: {{ url: 'http://h/?' +
         encodeURIComponent(String(o)) }} }})) }}; }})"
    );
    let run = run(&code, "http://127.0.0.1/", &[]).await;
    let found = run
        .result
        .unwrap_or_else(|e| panic!("{e} {:?}", run.log))
        .unwrap();
    let text = |u: &str| {
        let query = u.split_once('?').unwrap().1;
        url_decode(query)
    };
    found.files.iter().map(|f| text(&f.request.url)).collect()
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let pair = [bytes.next().unwrap(), bytes.next().unwrap()];
            out.push(u8::from_str_radix(std::str::from_utf8(&pair).unwrap(), 16).unwrap());
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).unwrap()
}

fn page(body: &str) -> Route {
    Route {
        body: body.as_bytes().to_vec().into(),
        ..Route::default()
    }
}

#[tokio::test]
async fn a_plugin_finds_the_files_behind_a_link() {
    let server = TestServer::start().await;
    server.set("/api", page(r#"{"files":["a.zip","../b.zip"]}"#));
    let code = r#"
        gopeed.events.onResolve(async (ctx) => {
          const api = new URL("/api", ctx.req.url);
          const r = await fetch(api, { headers: { Cookie: gopeed.settings.cookie } });
          const data = await r.json();
          gopeed.storage.set("kept", gopeed.storage.get("kept") + "+after");
          ctx.res = { name: "a/b:c", files: data.files.map((name) => ({
            name, size: gopeed.settings.size, path: "x/../y",
            req: { url: new URL("/f/" + name, api).href,
              extra: { header: { Referer: ctx.req.url, "Bad\nName": "x" } } } })) };
        });"#;
    let url = server.url("/share/1");
    let run = run(code, &url, &["127.0.0.1"]).await;
    let found: Resolved = run.result.unwrap().unwrap();
    assert_eq!(found.plugin, "Demo");
    assert!(!found.name.contains(['/', ':']), "{}", found.name);
    assert_eq!(found.files.len(), 2);
    assert_eq!(found.files[0].request.url, server.url("/f/a.zip"));
    assert_eq!(
        found.files[0].request.headers,
        [("Referer".to_string(), url)]
    );
    assert_eq!(found.files[0].size, Some(7));
    assert_eq!(found.files[1].name, "b.zip");
    assert!(
        found.files.iter().all(|f| f.path == "x/y"),
        "{:?}",
        found.files
    );
    assert_eq!(run.storage.unwrap()["kept"], "before+after");
    let asked = server.seen();
    assert_eq!(asked.len(), 1);
    assert!(format!("{:?}", asked[0].headers).contains("sid=1"));
}

#[tokio::test]
async fn a_site_without_approval_is_never_asked() {
    let server = TestServer::start().await;
    server.set("/x", page("secret"));
    let code = r#"gopeed.events.onResolve(async (ctx) => { await fetch(ctx.req.url); });"#;
    for sites in [&[][..], &["*"], &["example.com"]] {
        let run = run(code, &server.url("/x"), sites).await;
        assert!(run.result.is_err());
        assert_eq!(run.refused.iter().collect::<Vec<_>>(), ["127.0.0.1"]);
    }
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn a_redirect_is_checked_like_any_request() {
    let server = TestServer::start().await;
    let port = server
        .url("")
        .rsplit(':')
        .next()
        .unwrap()
        .trim_matches('/')
        .to_string();
    let mut away = page("");
    away.status = 302;
    away.headers = vec![("Location".into(), format!("http://localhost:{port}/secret"))];
    server.set("/go", away);
    server.set("/secret", page("secret"));
    let code = r#"gopeed.events.onResolve(async (ctx) => {
        const r = await fetch(ctx.req.url, { headers: { Cookie: "sid=1", "X-A": "1",
            "Accept-Language": "de" } });
        throw new MessageError(await r.text()); });"#;
    let kept = run(code, &server.url("/go"), &["127.0.0.1"]).await;
    assert_eq!(kept.refused.iter().collect::<Vec<_>>(), ["localhost"]);
    assert!(server.seen().iter().all(|s| s.path != "/secret"));

    // With both approved it goes on, but whatever could be a sign-in stays behind.
    let run = run(code, &server.url("/go"), &["127.0.0.1", "localhost"]).await;
    assert_eq!(run.result.unwrap_err().message, "secret");
    let seen = server.seen();
    let last = format!("{:?}", seen.last().unwrap().headers).to_lowercase();
    assert!(last.contains("accept-language"), "{last}");
    assert!(!last.contains("x-a") && !last.contains("sid=1"), "{last}");

    // On the same site everything is sent on.
    let mut near = page("");
    near.status = 302;
    near.headers = vec![("Location".into(), "/secret".into())];
    server.set("/go", near);
    let run = self::run(code, &server.url("/go"), &["127.0.0.1"]).await;
    assert_eq!(run.result.unwrap_err().message, "secret");
    let last = format!("{:?}", server.seen().last().unwrap().headers).to_lowercase();
    assert!(last.contains("x-a") && last.contains("sid=1"), "{last}");
}

#[tokio::test]
async fn a_script_has_no_way_out_of_its_process() {
    let code = r#"
        for (const n of ["require", "process", "Deno", "os", "std", "__host", "scriptArgs", "host"])
          out.push(typeof globalThis[n]);
        try { await import("fs"); out.push("module"); } catch { out.push("undefined"); }
        for (const u of ["file:///C:/Windows/win.ini", "ftp://127.0.0.1/", "data:,x"])
          try { await fetch(u); out.push(u); } catch { out.push("undefined"); }"#;
    for got in texts(code).await {
        assert_eq!(got, "undefined");
    }
}

#[tokio::test]
async fn endless_and_greedy_scripts_are_stopped() {
    let began = Instant::now();
    let greedy = r#"gopeed.events.onResolve(() => { const a = []; for (;;) a.push(new Array(1e6).fill(1)); });"#;
    assert!(run(greedy, "http://127.0.0.1/", &[]).await.result.is_err());
    let deep = "gopeed.events.onResolve(() => { const f = () => [f()]; f(); });";
    assert!(run(deep, "http://127.0.0.1/", &[]).await.result.is_err());
    assert!(began.elapsed() < Duration::from_secs(50));

    let url = "http://127.0.0.1/";
    let endless = "gopeed.events.onResolve(() => { for (;;); });";
    let short = tokio::time::timeout(Duration::from_secs(2), run(endless, url, &[])).await;
    assert!(short.is_err(), "it ends only from outside");
}

#[tokio::test]
async fn only_errors_for_the_user_are_shown() {
    let url = "http://127.0.0.1/";
    let told = "gopeed.events.onResolve(() => { throw new MessageError('Sign in first'); });";
    assert_eq!(
        run(told, url, &[]).await.result.unwrap_err().message,
        "Sign in first"
    );
    let other = "gopeed.events.onResolve(() => { throw new Error('https://x/?token=SECRET'); });";
    let e = run(other, url, &[]).await.result.unwrap_err();
    assert!(!e.message.contains("SECRET"), "{}", e.message);
    for broken in [
        "syntax error(",
        "throw 1",
        "gopeed.events.onResolve(null.x)",
    ] {
        assert!(run(broken, url, &[]).await.result.is_err(), "{broken}");
    }
    let nothing = "gopeed.events.onResolve(() => {});";
    assert_eq!(run(nothing, url, &[]).await.result.unwrap(), None);
}

#[tokio::test]
async fn answers_that_cannot_be_downloaded_are_refused() {
    for res in [
        "{files:[]}",
        "{files:[{name:'x',req:{url:'file:///C:/x'}}]}",
        "{files:[{name:'x',req:{url:'javascript:1'}}]}",
        "{files:[{name:'x',req:{url:'http://h/',extra:{method:'DELETE'}}}]}",
        "{files:Array.from({length:6000},()=>({name:'x'}))}",
    ] {
        let code = format!("gopeed.events.onResolve((ctx) => {{ ctx.res = {res}; }});");
        let e = run(&code, "http://127.0.0.1/", &[])
            .await
            .result
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "{res}");
    }
}

#[tokio::test]
async fn the_browser_parts_plugins_use_behave_like_a_browser() {
    let code = r#"
        const u = new URL("../b?x=1&y=a+b#h", "https://u:p@Example.com:8080/a/c/d");
        out.push(u.href, u.origin, u.host, u.pathname, u.search, u.hash, u.searchParams.get("y"));
        u.searchParams.set("x", "ä&"); u.hash = ""; u.port = "";
        out.push(u.toString());
        try { new URL("nope"); } catch (e) { out.push(e.name); }
        out.push(btoa("hi\xff"), atob("aGk="), new TextDecoder().decode(new TextEncoder().encode("中文")));
        out.push(new URLSearchParams({ a: "1 2", b: "c" }).toString());
        const order = [];
        setTimeout(() => order.push(2), 20); setTimeout(() => order.push(1), 1);
        clearTimeout(setTimeout(() => order.push(9), 5));
        await new Promise((r) => setTimeout(r, 40));
        out.push(order.join());
        const c = new AbortController(); setTimeout(() => c.abort(), 1);
        out.push(await new Promise((r) => c.signal.addEventListener("abort", () => r("cut"))));
        out.push(Function("return this")() === globalThis, new Error("x") instanceof Error);"#;
    assert_eq!(
        texts(code).await,
        [
            "https://u:p@example.com:8080/a/b?x=1&y=a+b#h",
            "https://example.com:8080",
            "example.com:8080",
            "/a/b",
            "?x=1&y=a+b",
            "#h",
            "a b",
            "https://u:p@example.com/a/b?x=%C3%A4%26&y=a+b",
            "TypeError",
            "aGn/",
            "hi",
            "中文",
            "a=1+2&b=c",
            "1,2",
            "cut",
            "true",
            "true",
        ]
    );
}

#[tokio::test]
async fn xhr_and_forms_reach_the_server() {
    let server = TestServer::start().await;
    server.set(
        "/api",
        Route {
            accept_post: true,
            ..page("answer")
        },
    );
    let code = r#"gopeed.events.onResolve((ctx) => new Promise((done, fail) => {
        const x = new XMLHttpRequest();
        x.open("POST", ctx.req.url); x.setRequestHeader("X-Test", "yes");
        x.onload = () => fail(new MessageError(x.status + x.responseText + x.readyState));
        const f = new FormData(); f.append("k", "v"); x.send(f); }));"#;
    let run = run(code, &server.url("/api"), &["127.0.0.1"]).await;
    let e = run.result.unwrap_err();
    assert!(e.message.ends_with("answer4"), "{}", e.message);
    let seen = server.seen();
    assert_eq!(seen[0].method, "POST");
    let headers = format!("{:?}", seen[0].headers).to_lowercase();
    assert!(headers.contains("multipart/form-data") && headers.contains("x-test"));
}

fn folder(code: &str, version: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), code, version);
    dir
}

fn write(dir: &Path, code: &str, version: &str) {
    let manifest = package(code).manifest.replace("1.0.0", version);
    std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    std::fs::write(dir.join("i.js"), code).unwrap();
}

#[tokio::test]
async fn installing_approves_exactly_what_was_shown() {
    let ok = "gopeed.events.onResolve((ctx) => { ctx.res = { files: [{ name: 'a' }] }; });";
    let source = folder(ok, "1.0.0");
    let from = source.path().to_str().unwrap().to_string();
    let home = tempfile::tempdir().unwrap();
    let client = client();
    let (registry, _) = Registry::open(home.path().join("plugins"), program());

    let seen = registry.inspect(&client, &from).await.unwrap();
    assert!(seen.installed.is_none() && registry.list().is_empty());
    assert!(registry.install(&seen.id, "other").is_err());
    registry.install(&seen.id, &seen.digest).unwrap();
    assert!(registry.install(&seen.id, &seen.digest).is_err(), "used up");

    // The folder changing does not change what runs.
    write(source.path(), "throw 1", "2.0.0");
    let url = "http://127.0.0.1/x";
    let tried = registry
        .resolve(&ProxySetting::None, true, url)
        .await
        .unwrap();
    assert!(matches!(tried, Tried::Found(Some(f)) if f.files[0].request.url == url));
    let next = registry.inspect(&client, &from).await.unwrap();
    assert_eq!(next.installed.as_deref(), Some("1.0.0"));
    assert_eq!(registry.list()[0].version, "1.0.0");

    registry
        .change(&seen.id, PluginChange::Enabled { on: false })
        .unwrap();
    let tried = registry
        .resolve(&ProxySetting::None, true, url)
        .await
        .unwrap();
    assert!(matches!(tried, Tried::Found(None)));
    registry.remove(&seen.id).unwrap();
    assert!(registry.list().is_empty() && registry.remove(&seen.id).is_err());
    assert_eq!(
        std::fs::read_dir(home.path().join("plugins"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn settings_and_approvals_outlive_a_restart_and_an_update() {
    let server = TestServer::start().await;
    server.set("/x", page("ok"));
    let port = server
        .url("")
        .rsplit(':')
        .next()
        .unwrap()
        .trim_matches('/')
        .to_string();
    let code = format!(
        "gopeed.events.onResolve(async (ctx) => {{
            gopeed.storage.set('seen', 'yes');
            await fetch('http://localhost:{port}/x');
            ctx.res = {{ files: [{{ name: gopeed.settings.cookie + gopeed.storage.get('seen') }}] }}; }});"
    );
    let source = folder(&code, "1.0.0");
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("plugins");
    let client = client();
    let (registry, _) = Registry::open(dir.clone(), program());
    let seen = registry
        .inspect(&client, source.path().to_str().unwrap())
        .await
        .unwrap();
    registry.install(&seen.id, &seen.digest).unwrap();

    let url = "http://127.0.0.1/x";
    let Tried::NeedsSites { id, sites, .. } = registry
        .resolve(&ProxySetting::None, true, url)
        .await
        .unwrap()
    else {
        panic!("it was let through");
    };
    assert_eq!(sites, ["localhost"]);
    assert!(
        registry
            .change(
                &id,
                PluginChange::Allow {
                    sites: vec!["*".into()]
                }
            )
            .is_err()
    );
    registry.change(&id, PluginChange::Allow { sites }).unwrap();
    let set = |value: serde_json::Value| PluginChange::Setting {
        name: "cookie".into(),
        value,
    };
    assert!(registry.change(&id, set(json!(1))).is_err());
    let view = registry.change(&id, set(json!("SECRET"))).unwrap();
    assert!(!serde_json::to_string(&view).unwrap().contains("SECRET"));

    for entry in std::fs::read_dir(&dir).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("SECRET"));
    }
    drop(registry);
    let (registry, broken) = Registry::open(dir.clone(), program());
    assert_eq!(broken, 0);
    write(source.path(), &code, "1.1.0");
    let next = registry
        .inspect(&client, source.path().to_str().unwrap())
        .await
        .unwrap();
    assert!(
        next.sites.contains(&"localhost".to_string()),
        "shown again before updating"
    );
    registry.install(&next.id, &next.digest).unwrap();
    let Tried::Found(Some(found)) = registry
        .resolve(&ProxySetting::None, true, url)
        .await
        .unwrap()
    else {
        panic!("the approval was lost");
    };
    assert_eq!(found.files[0].name, "SECRETyes");

    let forbid = PluginChange::Forbid {
        site: "localhost".into(),
    };
    registry.change(&id, forbid).unwrap();
    let tried = registry
        .resolve(&ProxySetting::None, true, url)
        .await
        .unwrap();
    assert!(matches!(tried, Tried::NeedsSites { .. }));

    std::fs::write(dir.join("broken.json"), "{").unwrap();
    let (registry, broken) = Registry::open(dir, program());
    assert_eq!((registry.list().len(), broken), (1, 1));
}

#[tokio::test]
async fn the_example_lists_a_release() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/github-release");
    let mut package = sluice_plugin::read_source(&client(), dir.to_str().unwrap())
        .await
        .unwrap();
    let manifest = package.parse().unwrap();
    assert_eq!(manifest.sites(), ["api.github.com", "github.com"]);
    // In place of GitHub's answer, so that the test needs no network.
    let canned = r#"const fetch = async (url) => new Response(JSON.stringify({ tag_name: "v1",
        assets: ["a.zip", "a.zip.sha256"].map((name) => ({ name, size: 5,
          browser_download_url: url + "/" + name })) }));"#;
    let code = package.scripts.get_mut("index.js").unwrap();
    *code = format!("{{ {canned}\n{code} }}");
    let run = sluice_plugin::resolve(Job {
        program: &program(),
        client: &client(),
        package: &package,
        manifest: &manifest,
        sites: &[],
        settings: BTreeMap::from([("checksums".to_string(), json!(false))]),
        storage: BTreeMap::new(),
        url: "https://github.com/o/r/releases/tag/v1",
    })
    .await;
    let found = run.result.unwrap().unwrap();
    assert_eq!((found.name.as_str(), found.files.len()), ("r v1", 1));
    let url = &found.files[0].request.url;
    assert_eq!(
        url,
        "https://api.github.com/repos/o/r/releases/tags/v1/a.zip"
    );
}

#[tokio::test]
async fn names_that_published_plugins_rely_on_exist() {
    let out = texts(
        "global.__gopeed_setFingerprint('chrome');
         out.push(global === globalThis && self === global, typeof global.fetch)",
    )
    .await;
    assert_eq!(out, ["true", "function"]);
}
