//! Puts the logo into an exe as its icon. Shared by the build scripts of the programs; the
//! linker takes the resource file as it is, so no resource compiler is needed.

#[path = "src/logo.rs"]
mod logo;

const SIZES: [usize; 7] = [16, 20, 24, 32, 48, 64, 256];

pub fn embed() {
    println!("cargo:rerun-if-changed=../core/src/logo.rs");
    println!("cargo:rerun-if-changed=../core/exe_icon.rs");
    let is = |key: &str, value: &str| std::env::var(key).as_deref() == Ok(value);
    if !is("CARGO_CFG_TARGET_OS", "windows") || !is("CARGO_CFG_TARGET_ENV", "msvc") {
        return;
    }
    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]);
    let mut group: Vec<u8> = [0u16, 1, SIZES.len() as u16]
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect();
    for (i, size) in SIZES.into_iter().enumerate() {
        let (id, image) = (i as u16 + 1, bitmap(size));
        entry(&mut res, 3, id, &image);
        // 256 is written as 0.
        group.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        group.extend((image.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    let file = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&file, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", file.display());
}

fn entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for id in [kind, name] {
        out.extend([0xFF, 0xFF]);
        out.extend(id.to_le_bytes());
    }
    out.extend([0; 16]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// A 32-bit picture as icons keep it: bottom row first, then an empty mask.
fn bitmap(size: usize) -> Vec<u8> {
    let rgba = logo::render(size, size <= 24, false);
    let mut out = Vec::new();
    for n in [40, size as u32, 2 * size as u32, 1 | 32 << 16] {
        out.extend(n.to_le_bytes());
    }
    out.extend([0; 24]);
    for row in rgba.chunks_exact(size * 4).rev() {
        for p in row.chunks_exact(4) {
            out.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    out.resize(out.len() + size.div_ceil(32) * 4 * size, 0);
    out
}
