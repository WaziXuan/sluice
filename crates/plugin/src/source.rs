//! Reads a plugin from a folder or from GitHub. Nothing is run or kept here.

use std::collections::BTreeMap;
use std::path::Path;

use futures_util::StreamExt;
use reqwest::Client;
use sluice_core::{Error, ErrorKind, Result};
use url::Url;

use crate::manifest::{MAX_MANIFEST, MAX_SCRIPTS, Manifest, Package, bad};

const RAW: &str = "https://raw.githubusercontent.com";

/// Where the files of a GitHub plugin are, for `https://github.com/owner/repo#folder`.
fn github(source: &str, raw: &str) -> Option<String> {
    let url = Url::parse(source).ok()?;
    let https = url.scheme() == "https" && url.host_str() == Some("github.com");
    let mut parts = url.path_segments()?.filter(|p| !p.is_empty());
    let (owner, repo) = (parts.next()?, parts.next()?);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let plain = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let mut folder = String::new();
    for part in url
        .fragment()
        .unwrap_or_default()
        .split('/')
        .filter(|p| !p.is_empty())
    {
        if !plain(part) {
            return None;
        }
        folder += &format!("{part}/");
    }
    (https && parts.next().is_none() && plain(owner) && plain(repo))
        .then(|| format!("{raw}/{owner}/{repo}/HEAD/{folder}"))
}

async fn get(client: &Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let offline = || Error::new(ErrorKind::Network, "无法读取插件：连不上 GitHub");
    let response = client.get(url).send().await.map_err(|_| offline())?;
    match response.status().as_u16() {
        200 => {}
        404 => return Err(Error::new(ErrorKind::NotFound, "这个地址没有插件")),
        _ => return Err(offline()),
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(part) = stream.next().await {
        data.extend_from_slice(&part.map_err(|_| offline())?);
        if data.len() > limit {
            return Err(bad("无法读取插件：文件过大"));
        }
    }
    Ok(data)
}

async fn load(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let gone = |_| Error::new(ErrorKind::NotFound, "无法读取插件：文件夹里缺少文件");
    let size = tokio::fs::metadata(path).await.map_err(gone)?.len();
    if size > limit as u64 {
        return Err(bad("无法读取插件：文件过大"));
    }
    tokio::fs::read(path).await.map_err(gone)
}

pub async fn read(client: &Client, source: &str) -> Result<Package> {
    read_from(client, source, RAW).await
}

pub(crate) async fn read_from(client: &Client, source: &str, raw: &str) -> Result<Package> {
    let source = source.trim();
    let web = github(source, raw);
    let folder = Path::new(source);
    if web.is_none() && (source.contains("://") || !folder.is_absolute()) {
        return Err(bad("请填写 GitHub 仓库地址或插件文件夹"));
    }
    let file = async |name: &str, limit| match &web {
        Some(base) => get(client, &format!("{base}{name}"), limit).await,
        None => load(&folder.join(name), limit).await,
    };
    let text = |data| String::from_utf8(data).map_err(|_| bad("无法读取插件：文件不是 UTF-8"));
    let manifest = text(file("manifest.json", MAX_MANIFEST).await?)?;
    let mut package = Package {
        scripts: BTreeMap::new(),
        manifest,
    };
    let mut left = MAX_SCRIPTS;
    for script in Manifest::parse(package.manifest.as_bytes())?.resolves() {
        if !package.scripts.contains_key(&script.entry) {
            let code = text(file(&script.entry, left).await?)?;
            left -= code.len();
            package.scripts.insert(script.entry.clone(), code);
        }
    }
    package.parse()?;
    Ok(package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_testserver::{Route, TestServer};

    const MANIFEST: &str = r#"{"name":"demo","author":"me","scripts":[{"event":"onResolve",
        "match":{"urls":["*://example.com/*"]},"entry":"dist/index.js"}]}"#;

    fn client() -> Client {
        sluice_http::build_page_client(&sluice_core::ProxySetting::None, true, &[]).unwrap()
    }

    #[test]
    fn only_github_repositories_count() {
        let at = |s| github(s, "R");
        assert_eq!(at("https://github.com/a/b").as_deref(), Some("R/a/b/HEAD/"));
        assert_eq!(
            at("https://github.com/a/b.git#x/y").as_deref(),
            Some("R/a/b/HEAD/x/y/")
        );
        for bad in [
            "http://github.com/a/b",
            "https://github.com.evil.org/a/b",
            "https://github.com/a",
            "https://github.com/a/b/tree/main",
            "https://github.com/a/b#../c",
            "https://github.com/a/%2e%2e",
        ] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn a_plugin_is_read_from_github_and_from_a_folder() {
        let server = TestServer::start().await;
        let route = |text: &str| Route {
            body: text.as_bytes().to_vec().into(),
            ..Route::default()
        };
        server.set("/a/b/HEAD/p/manifest.json", route(MANIFEST));
        server.set("/a/b/HEAD/p/dist/index.js", route("// code"));
        let raw = server.url("");
        let raw = raw.trim_end_matches('/');
        let from_web = read_from(&client(), "https://github.com/a/b#p", raw)
            .await
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("dist")).unwrap();
        std::fs::write(dir.path().join("manifest.json"), MANIFEST).unwrap();
        let place = dir.path().to_str().unwrap();
        assert!(
            read(&client(), place).await.is_err(),
            "the script is missing"
        );
        std::fs::write(dir.path().join("dist/index.js"), "// code").unwrap();
        let from_disk = read(&client(), place).await.unwrap();
        assert_eq!(from_web.digest(), from_disk.digest());

        for bad in ["", "relative", "https://example.com/a/b", "file:///C:/x"] {
            assert!(read(&client(), bad).await.is_err(), "{bad}");
        }
    }
}
