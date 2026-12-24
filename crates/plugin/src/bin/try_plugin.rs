//! `try-plugin <folder> <link> [--site host]... [--set name=value]...`: runs a plugin that
//! is being written and prints its log and result. Values can show up in the log.

use std::path::Path;

use sluice_core::ProxySetting;
use sluice_plugin::{CHILD_FLAG, Job};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == CHILD_FLAG) {
        sluice_plugin::run_child();
    }
    let [folder, link, rest @ ..] = args.as_slice() else {
        eprintln!("try-plugin <folder> <link> [--site host]... [--set name=value]...");
        std::process::exit(2);
    };
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let ok = runtime.block_on(run(folder, link, rest));
    std::process::exit(i32::from(!ok));
}

async fn run(folder: &str, link: &str, rest: &[String]) -> bool {
    let proxy = match std::env::var("TRY_PROXY") {
        Ok(url) => ProxySetting::Manual { url },
        Err(_) => ProxySetting::System,
    };
    let client = sluice_http::build_page_client(&proxy, true, &[]).expect("client");
    let folder = Path::new(folder).canonicalize().expect("folder");
    let source = folder.to_string_lossy();
    let package = match sluice_plugin::read_source(&client, &source).await {
        Ok(package) => package,
        Err(e) => {
            eprintln!("{}", e.message);
            return false;
        }
    };
    let manifest = package.parse().expect("read_source has parsed it");
    let mut sites = manifest.sites();
    let mut settings = std::collections::BTreeMap::new();
    for pair in rest.chunks(2) {
        match pair {
            [flag, site] if flag == "--site" => sites.push(site.clone()),
            [flag, set] if flag == "--set" => {
                let (name, value) = set.split_once('=').unwrap_or((set, ""));
                let value = serde_json::from_str(value).unwrap_or_else(|_| value.into());
                settings.insert(name.to_string(), value);
            }
            _ => eprintln!("not understood: {pair:?}"),
        }
    }
    let client = sluice_http::build_page_client(&proxy, true, &sites).expect("client");
    let run = sluice_plugin::resolve(Job {
        program: &std::env::current_exe().expect("own path"),
        client: &client,
        package: &package,
        manifest: &manifest,
        sites: &sites,
        settings,
        storage: Default::default(),
        url: link,
    })
    .await;
    run.log.iter().for_each(|l| println!("{l}"));
    if !run.refused.is_empty() {
        println!("not approved: {:?}", run.refused);
    }
    match &run.result {
        Ok(Some(found)) => {
            println!("{}: {} file(s)", found.name, found.files.len());
            for f in found.files.iter().take(20) {
                println!("  {}/{}  {:?}  {}", f.path, f.name, f.size, f.request.url);
            }
        }
        Ok(None) => println!("left as it is"),
        Err(e) => println!("failed: {}", e.message),
    }
    run.result.is_ok()
}
