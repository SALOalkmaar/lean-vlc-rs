// Embeds a Windows application manifest: Common Controls v6 (modern-looking
// buttons/trackbars), per-monitor-v2 DPI awareness and UTF-8 code page.
fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest::embed_manifest(embed_manifest::new_manifest("LeanVlcPlayer"))
            .expect("unable to embed manifest");
    }
    // The app icon: prebuilt resource (see assets/app.rc). The MSVC linker
    // takes a .res file as a plain input.
    let res = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/app.res");
    println!("cargo:rustc-link-arg-bins={}", res.display());
    println!("cargo:rerun-if-changed=assets/app.res");
    println!("cargo:rerun-if-changed=build.rs");
}
