// SPDX-License-Identifier: GPL-3.0-or-later
fn main() {
    println!("cargo:rerun-if-changed=assets/diskman.rc");
    println!("cargo:rerun-if-changed=assets/diskman.manifest");
    println!("cargo:rerun-if-changed=assets/diskman.ico");
    #[cfg(windows)]
    {}
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed();
    }
}

#[cfg(windows)]
fn embed() {
    embed_resource::compile("assets/diskman.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}

#[cfg(not(windows))]
fn embed() {
    // Cross-compiling from Linux: use the mingw resource compiler directly.
    let out = std::env::var("OUT_DIR").unwrap();
    let res = format!("{out}/diskman.res.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let ok = std::process::Command::new(&windres)
        .args(["-I", "assets", "-i", "assets/diskman.rc", "-o", &res])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        println!("cargo:rustc-link-arg-bins={res}");
    } else {
        println!("cargo:warning=windres not found; building without icon/manifest");
    }
}
