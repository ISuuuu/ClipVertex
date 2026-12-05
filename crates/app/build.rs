//! Embeds `app.rc` (icon + version info + manifest) on Windows.
//!
//! `embed-resource` picks `rc.exe` for the MSVC toolchain and `windres` for the
//! GNU toolchain, so the same build script works for both (plan §4.4 / 1-B).

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // `manifest_optional` keeps the build green when no resource compiler is
    // installed; every other failure is surfaced as a build warning.
    if let Err(error) = embed_resource::compile("app.rc", embed_resource::NONE).manifest_optional()
    {
        println!("cargo:warning=embed-resource failed ({error}); building without resources");
    }
}
