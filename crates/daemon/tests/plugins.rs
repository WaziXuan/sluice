//! Plugins through the running service: install, approve a site, resolve, restart.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::json;
use sluice_core::protocol::{Command as Ask, PluginChange, Reply};
use sluice_ipc::Client;
use sluice_testserver::{Route, TestServer};

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start(home: &std::path::Path, pipe: &str) -> (Service, Client) {
    let child = Command::new(env!("CARGO_BIN_EXE_sluice"))
        .args(["--background", "--no-tray", "--no-window"])
        .env("SLUICE_HOME", home)
        .env("SLUICE_PIPE", pipe)
        .env("SLUICE_NO_AUTOSTART", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start");
    let service = Service(child);
    for _ in 0..100 {
        if let Ok(client) = Client::connect(pipe).await {
            return (service, client);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the service did not answer");
}

#[tokio::test]
async fn a_plugin_works_through_the_service() {
    let server = TestServer::start().await;
    server.set(
        "/list",
        Route {
            body: br#"["one.zip","two.zip"]"#.to_vec().into(),
            ..Route::default()
        },
    );
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    // The links are of a site that does not exist; only the local server is asked.
    let manifest = json!({"name":"demo","author":"me","version":"1.0.0",
        "scripts":[{"event":"onResolve","match":{"urls":["*://share.example.test/*"]},"entry":"i.js"}]});
    let code = format!(
        "gopeed.events.onResolve(async (ctx) => {{
            const names = await (await fetch('{0}')).json();
            ctx.res = {{ name: 'set', files: names.map((name) => ({{ name, req: {{ url: '{0}' }} }})) }}; }});",
        server.url("/list")
    );
    std::fs::write(source.path().join("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(source.path().join("i.js"), code).unwrap();
    let pipe = format!("sluice-plugins-{}", std::process::id());
    let link = || Ask::Resolve {
        url: "https://user:pass@share.example.test/1".into(),
    };

    let (service, client) = start(home.path(), &pipe).await;
    let ask = async |c| client.request(c).await.unwrap();
    assert!(matches!(ask(link()).await, Reply::Resolved { found: None }));
    let from = source.path().to_str().unwrap().to_string();
    let Reply::Plugin { plugin } = ask(Ask::InspectPlugin { source: from }).await else {
        panic!("not read");
    };
    assert_eq!(plugin.sites, ["share.example.test"]);
    assert!(matches!(ask(Ask::Plugins).await, Reply::Plugins { plugins } if plugins.is_empty()));
    let (id, digest) = (plugin.id.clone(), plugin.digest.clone());
    ask(Ask::InstallPlugin { id, digest }).await;

    let Reply::NeedsSites { id, sites, .. } = ask(link()).await else {
        panic!("a site was used without approval");
    };
    assert_eq!(sites, ["127.0.0.1"]);
    assert!(server.seen().is_empty());
    let change = PluginChange::Allow { sites };
    ask(Ask::ChangePlugin { id, change }).await;
    let Reply::Resolved { found: Some(found) } = ask(link()).await else {
        panic!("nothing found");
    };
    assert_eq!((found.name.as_str(), found.files.len()), ("set", 2));
    drop(client);
    drop(service);

    let (_service, client) = start(home.path(), &pipe).await;
    let Reply::Resolved { found: Some(_) } = client.request(link()).await.unwrap() else {
        panic!("forgotten after a restart");
    };
    let id = plugin.id.clone();
    let removed = client.request(Ask::RemovePlugin { id }).await.unwrap();
    assert_eq!(removed, Reply::Ok);
    let after = client.request(link()).await.unwrap();
    assert!(matches!(after, Reply::Resolved { found: None }));
}
