//! Embeds the installer payload and the changelog sections of this version,
//! and, on Windows, the version information and the FolderFox icon.
//!
//! `FOLDERFOX_SETUP_PAYLOAD=<zip>` selects the payload; without it an empty one
//! is embedded and the installer runs in demo mode (no files are touched).

use std::path::{Path, PathBuf};

#[path = "src/changelog.rs"]
#[allow(dead_code)]
mod changelog;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/changelog.rs");
    println!("cargo:rerun-if-env-changed=FOLDERFOX_SETUP_PAYLOAD");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();

    let payload = match std::env::var_os("FOLDERFOX_SETUP_PAYLOAD").filter(|v| !v.is_empty()) {
        Some(p) => {
            println!("cargo:rerun-if-changed={}", Path::new(&p).display());
            std::fs::read(&p).unwrap_or_else(|e| panic!("FOLDERFOX_SETUP_PAYLOAD {}: {e}", Path::new(&p).display()))
        }
        None => Vec::new(),
    };
    std::fs::write(out_dir.join("payload.zip"), payload).unwrap();

    for (file, out) in [("CHANGELOG.md", "changelog_en.md"), ("CHANGELOG.ru.md", "changelog_ru.md")] {
        let path = Path::new("../..").join(file);
        println!("cargo:rerun-if-changed={}", path.display());
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let section = changelog::extract_section(&text, &version)
            .map(|s| match s.date {
                Some(d) => format!("{d}\n{}", s.body),
                None => format!("\n{}", s.body),
            })
            .unwrap_or_default();
        std::fs::write(out_dir.join(out), section).unwrap();
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources(&out_dir, &version);
    }
}

/// Icon (the main crate's `packaging/folderfox.png` wrapped into an .ico) and
/// VERSIONINFO. gpui already embeds a `1 24` manifest (DPI awareness, Common
/// Controls; no `requestedExecutionLevel`, i.e. asInvoker); a second manifest
/// resource would fail with CVT1100, so none is added here.
fn embed_windows_resources(out_dir: &Path, version: &str) {
    let core_ver = version.split('-').next().unwrap_or(version);
    let mut parts: Vec<u32> = core_ver.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    let numeric = parts.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let mut extra_rc = String::new();
    let png_path = Path::new("../../packaging/folderfox.png");
    println!("cargo:rerun-if-changed={}", png_path.display());
    if let Ok(png) = std::fs::read(png_path)
        && png.len() >= 24
        && &png[0..8] == b"\x89PNG\r\n\x1a\n"
    {
        let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
        let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
        let bw = if w == 0 || w >= 256 { 0u8 } else { w as u8 };
        let bh = if h == 0 || h >= 256 { 0u8 } else { h as u8 };
        let mut ico = Vec::with_capacity(22 + png.len());
        // ICONDIR (one icon) + ICONDIRENTRY pointing at the PNG data.
        ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        ico.extend_from_slice(&[bw, bh, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&22u32.to_le_bytes());
        ico.extend_from_slice(&png);
        let ico_path = out_dir.join("folderfox.ico");
        if std::fs::write(&ico_path, ico).is_ok() {
            let esc = ico_path.to_string_lossy().replace('\\', "\\\\");
            extra_rc.push_str(&format!("1 ICON \"{esc}\"\n"));
        }
    }
    let rc = format!(
        r#"{extra_rc}1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "FolderFox setup\0"
      VALUE "ProductName", "FolderFox\0"
      VALUE "CompanyName", "FolderFox developers\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "ProductVersion", "{version}\0"
      VALUE "OriginalFilename", "folderfox-setup.exe\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
    );
    let out = out_dir.join("folderfox-setup.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().unwrap();
}
