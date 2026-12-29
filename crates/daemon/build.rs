use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;

#[path = "../core/exe_icon.rs"]
mod exe_icon;

fn collect_extension_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| entry.expect("dir entry"))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') {
            continue;
        }
        if dir == root && matches!(name_str.as_ref(), "test" | "store") {
            continue;
        }
        let file_type = entry.file_type().expect("file type");
        if file_type.is_dir() {
            collect_extension_files(root, &path, out);
        } else if file_type.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path
                .strip_prefix(root)
                .expect("under root")
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push((rel, path));
        }
    }
}

fn pack_extension() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("MANIFEST_DIR"));
    let root = manifest_dir.join("../../extension");
    let mut files = Vec::new();
    collect_extension_files(&root, &root, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let pkg_version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::with_capacity(files.len());
    for (rel, path) in files {
        let mut bytes =
            fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        if rel == "manifest.json" {
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&bytes).expect("extension/manifest.json must be valid JSON");
            // Keep the embedded manifest version aligned with CARGO_PKG_VERSION even during
            // pre-release bumps where Cargo.toml was updated first.
            manifest["version"] = serde_json::Value::String(pkg_version.clone());
            bytes = serde_json::to_vec_pretty(&manifest).expect("serialize manifest.json");
            bytes.push(b'\n');
        }
        payloads.push((rel, bytes));
    }

    let header: Vec<serde_json::Value> = payloads
        .iter()
        .map(|(name, data)| serde_json::json!({ "name": name, "size": data.len() }))
        .collect();
    let mut raw = serde_json::to_vec(&header).expect("serialize bundle header");
    raw.push(b'\n');
    for (_, data) in &payloads {
        raw.extend_from_slice(data);
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out_dir.join("extension.bundle.gz");
    let out_file = fs::File::create(&dest).expect("create extension.bundle.gz");
    let mut gz = GzEncoder::new(out_file, Compression::best());
    gz.write_all(&raw).expect("compress extension.bundle");
    gz.finish().expect("finish extension.bundle.gz");
}

fn main() {
    exe_icon::embed();
    pack_extension();
}
