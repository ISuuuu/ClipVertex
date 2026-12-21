//! Embeds `app.rc` (icon + version info + manifest) on Windows.
//!
//! `embed-resource` picks `rc.exe` for the MSVC toolchain and `windres` for the
//! GNU toolchain, so the same build script works for both (plan §4.4 / 1-B).
//! Local builds automatically sync Windows PE version metadata from
//! `CARGO_PKG_VERSION` via a generated copy in `OUT_DIR` without dirtying
//! `app.rc` in the working tree.

use std::fs;
use std::path::PathBuf;

fn parse_numeric_version(pkg_ver: &str) -> (u32, u32, u32) {
    let core = pkg_ver.split('-').next().unwrap_or(pkg_ver);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

fn generate_versioned_rc(
    manifest_dir: &std::path::Path,
    out_dir: &std::path::Path,
) -> Option<PathBuf> {
    let pkg_ver = std::env::var("CARGO_PKG_VERSION").ok()?;
    let rc_src = fs::read_to_string(manifest_dir.join("app.rc")).ok()?;
    let (maj, min, pat) = parse_numeric_version(&pkg_ver);
    let rc_ver = format!("{maj},{min},{pat},0");
    let file_ver = format!("{maj}.{min}.{pat}.0");
    let ico_abs = manifest_dir
        .join("assets")
        .join("app.ico")
        .to_string_lossy()
        .replace('\\', "/");
    let manifest_abs = manifest_dir
        .join("assets")
        .join("app.manifest")
        .to_string_lossy()
        .replace('\\', "/");

    let mut out = String::with_capacity(rc_src.len() + 256);
    for line in rc_src.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("FILEVERSION") {
            out.push_str(&format!("FILEVERSION     {rc_ver}"));
        } else if trimmed.starts_with("PRODUCTVERSION") {
            out.push_str(&format!("PRODUCTVERSION  {rc_ver}"));
        } else if trimmed.contains("\"FileDescription\"") {
            out.push_str(&format!(
                "            VALUE \"FileDescription\",  \"ClipVertex v{pkg_ver} Native Clipboard Manager\""
            ));
        } else if trimmed.contains("\"FileVersion\"") {
            out.push_str(&format!(
                "            VALUE \"FileVersion\",      \"{file_ver}\""
            ));
        } else if trimmed.contains("\"ProductVersion\"") {
            out.push_str(&format!(
                "            VALUE \"ProductVersion\",   \"{pkg_ver}\""
            ));
        } else if trimmed.contains("\"assets/app.ico\"") {
            out.push_str(&line.replace("\"assets/app.ico\"", &format!("\"{ico_abs}\"")));
        } else if trimmed.contains("\"assets/app.manifest\"") {
            out.push_str(&line.replace("\"assets/app.manifest\"", &format!("\"{manifest_abs}\"")));
        } else {
            out.push_str(line);
        }
        out.push_str("\r\n");
    }

    let generated = out_dir.join("app.generated.rc");
    fs::write(&generated, out).ok()?;
    Some(generated)
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=../../Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let rc_path = generate_versioned_rc(&manifest_dir, &out_dir)
        .unwrap_or_else(|| manifest_dir.join("app.rc"));

    // `manifest_optional` keeps the build green when no resource compiler is
    // installed; every other failure is surfaced as a build warning.
    if let Err(error) = embed_resource::compile(rc_path, embed_resource::NONE).manifest_optional() {
        println!("cargo:warning=embed-resource failed ({error}); building without resources");
    }
}
