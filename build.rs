// SPDX-License-Identifier: GPL-3.0-or-later
//! Embeds the icon, the administrator manifest and version information into
//! the Windows executable. The version comes from Cargo.toml.

use std::path::PathBuf;

fn main() {
    for f in [
        "assets/diskman.rc",
        "assets/diskman.manifest",
        "assets/diskman.ico",
        "Cargo.toml",
    ] {
        println!("cargo:rerun-if-changed={f}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
    let nums: Vec<String> = ver
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse::<u16>().unwrap_or(0).to_string())
        .collect();
    let mut four = nums.clone();
    four.resize(4, "0".into());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let assets = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let esc = |p: PathBuf| p.display().to_string().replace('\\', "/");

    let manifest = std::fs::read_to_string(assets.join("diskman.manifest"))
        .unwrap()
        .replace("@VERSION4@", &four.join("."));
    let man_path = out.join("diskman.manifest");
    std::fs::write(&man_path, manifest).unwrap();

    let rc = std::fs::read_to_string(assets.join("diskman.rc"))
        .unwrap()
        .replace("@ICON@", &esc(assets.join("diskman.ico")))
        .replace("@MANIFEST@", &esc(man_path))
        .replace("@VERSIONC@", &four.join(","))
        .replace("@VERSION@", &ver);
    let rc_path = out.join("diskman.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed(&rc_path, &out);
}

#[cfg(windows)]
fn embed(rc: &std::path::Path, _out: &std::path::Path) {
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .unwrap();
}

#[cfg(not(windows))]
fn embed(rc: &std::path::Path, out: &std::path::Path) {
    // Cross-compiling from Linux: use the mingw resource compiler directly.
    let res = out.join("diskman.res.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let ok = std::process::Command::new(&windres)
        .arg("-i")
        .arg(rc)
        .arg("-o")
        .arg(&res)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=windres not found; building without icon/manifest");
    }
}
