//! Writes the dependency list for Settings -> "О программе" (`about.rs` in
//! OUT_DIR) and, on Windows, embeds version information into folderfox.exe.

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    write_about();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Match Linux's 8 MiB main-thread stack on Windows (MSVC defaults to 1 MiB,
    // which debug GPUI render trees like Settings -> Look and Git History can exceed).
    match std::env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => println!("cargo:rustc-link-arg=/STACK:8388608"),
        Ok("gnu") => println!("cargo:rustc-link-arg=-Wl,--stack,8388608"),
        _ => {}
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let core_ver = version.split('-').next().unwrap_or(&version);
    let mut parts: Vec<u32> = core_ver.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    let numeric = parts.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut extra_rc = String::new();
    let png_path = Path::new("packaging/folderfox.png");
    if png_path.exists() {
        println!("cargo:rerun-if-changed=packaging/folderfox.png");
        if let Ok(png) = std::fs::read(png_path)
            && png.len() >= 24
            && &png[0..8] == b"\x89PNG\r\n\x1a\n"
        {
            let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
            let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
            let bw = if w == 0 || w >= 256 { 0u8 } else { w as u8 };
            let bh = if h == 0 || h >= 256 { 0u8 } else { h as u8 };
            let size = (png.len() as u32).to_le_bytes();
            let offset = 22u32.to_le_bytes();
            let mut ico = Vec::with_capacity(22 + png.len());
            // ICONDIR: reserved=0, type=1 (icon), count=1
            ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
            // ICONDIRENTRY: width, height, colors=0, reserved=0, planes=1, bpp=32, size, offset
            ico.extend_from_slice(&[bw, bh, 0, 0, 1, 0, 32, 0]);
            ico.extend_from_slice(&size);
            ico.extend_from_slice(&offset);
            ico.extend_from_slice(&png);
            let ico_path = out_dir.join("folderfox.ico");
            if std::fs::write(&ico_path, ico).is_ok() {
                let esc = ico_path.to_string_lossy().replace('\\', "\\\\");
                extra_rc.push_str(&format!("1 ICON \"{esc}\"\n"));
            }
        }
    }
    // gpui already embeds a 1 24 Win32 manifest (DPI awareness, SegmentHeap,
    // Common Controls); embedding a second 1 24 resource causes CVT1100.
    let rc = format!(
        r#"{extra_rc}1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "FolderFox file manager\0"
      VALUE "ProductName", "FolderFox\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "ProductVersion", "{version}\0"
      VALUE "OriginalFilename", "folderfox.exe\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
    );
    let out = out_dir.join("folderfox.rc");
    std::fs::write(&out, rc).unwrap();
    embed_resource::compile(&out, embed_resource::NONE).manifest_optional().unwrap();
}

/// Direct dependencies (all `*dependencies` tables but dev/build) with the
/// locked version and the license from the crate's own manifest. Best effort:
/// anything not found is left empty, the build never fails here.
fn write_about() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("about.rs");
    let manifest = std::fs::read_to_string("Cargo.toml").unwrap_or_default();
    let lock = std::fs::read_to_string("Cargo.lock").unwrap_or_default();

    // Crates not in this program: build/dev-only ones, other platforms'
    // ones and optional ones whose feature is off.
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let unix = std::env::var_os("CARGO_CFG_UNIX").is_some();
    let section_on = |t: &str| {
        if t.contains("build-dependencies") || t.contains("dev-dependencies") {
            false
        } else if t.contains("cfg(windows)") {
            os == "windows"
        } else if t.contains("cfg(unix)") {
            unix
        } else if let Some(i) = t.find("target_os = \"") {
            t[i + 13..].split('"').next() == Some(os.as_str())
        } else {
            true
        }
    };
    let feature_on = |dep: &str| {
        let mut in_features = false;
        manifest.lines().any(|line| {
            let t = line.trim();
            if t.starts_with('[') {
                in_features = t == "[features]";
                return false;
            }
            let Some((feat, list)) = t.split_once('=').filter(|_| in_features) else { return false };
            let env = format!("CARGO_FEATURE_{}", feat.trim().to_uppercase().replace('-', "_"));
            std::env::var_os(env).is_some()
                && list.split('"').skip(1).step_by(2).any(|x| x == format!("dep:{dep}") || x == dep)
        })
    };
    let mut tooling: Vec<String> = Vec::new();
    let mut in_deps = false;
    let mut on = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_deps = t.ends_with("dependencies]");
            on = in_deps && section_on(t);
            continue;
        }
        if !in_deps || t.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = t.split_once('=') else { continue };
        let rest_no_comment = rest.split('#').next().unwrap_or(rest);
        let mut name = key.trim().trim_matches('"').to_string();
        if let Some(i) = rest_no_comment.find("package")
            && let Some(v) = rest_no_comment[i..].split('"').nth(1)
        {
            name = v.to_string();
        }
        if !on || (rest_no_comment.contains("optional = true") && !feature_on(key.trim())) {
            tooling.push(name);
        }
    }

    // Cargo.lock packages: (name, version, source); the root's own block
    // lists its dependencies as "name" or "name version" when ambiguous.
    let mut locked: Vec<(String, String, String)> = Vec::new();
    let mut root_deps: Vec<String> = Vec::new();
    let root = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    for block in lock.split("[[package]]").skip(1) {
        let field = |k: &str| {
            block.lines().find_map(|l| l.strip_prefix(&format!("{k} = \"")).map(|v| v.trim_end_matches('"').to_string()))
        };
        if let (Some(n), Some(v)) = (field("name"), field("version")) {
            if n == root
                && field("source").is_none()
                && let Some(list) = block.split("dependencies = [").nth(1)
            {
                let list = list.split(']').next().unwrap_or("");
                root_deps = list.split('"').skip(1).step_by(2).map(str::to_string).collect();
            }
            locked.push((n, v, field("source").unwrap_or_default()));
        }
    }
    let total = locked.len().saturating_sub(1);
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| PathBuf::from(h).join(".cargo")));
    let mut rows = Vec::new();
    root_deps.sort();
    for dep in &root_deps {
        let mut parts = dep.split(' ');
        let name = parts.next().unwrap_or_default();
        let want = parts.next();
        if tooling.iter().any(|t| t == name) {
            continue;
        }
        let Some((_, version, source)) =
            locked.iter().find(|(n, v, _)| n == name && want.is_none_or(|w| w == v))
        else {
            continue;
        };
        let license = home.as_deref().and_then(|h| license_of(h, name, version, source)).unwrap_or_default();
        rows.push(format!("    ({name:?}, {version:?}, {license:?}),"));
    }
    let code = format!(
        "/// (crate, version, license) of every direct dependency.\npub const DEPS: &[(&str, &str, &str)] = &[\n{}\n];\n/// Packages in Cargo.lock (all platforms).\npub const TOTAL: usize = {total};\n",
        rows.join("\n")
    );
    let _ = std::fs::write(out, code);
}

/// `license` of a crate from the registry sources or a git checkout.
fn license_of(home: &Path, name: &str, version: &str, source: &str) -> Option<String> {
    if source.starts_with("registry") {
        for index in std::fs::read_dir(home.join("registry/src")).ok()?.flatten() {
            let m = index.path().join(format!("{name}-{version}")).join("Cargo.toml");
            if let Some(l) = std::fs::read_to_string(&m).ok().and_then(|t| field(&t, "license")) {
                return Some(l);
            }
        }
        return None;
    }
    // git: find the crate's manifest in the checkouts (shallow walk).
    let rev = source.rsplit('#').next().unwrap_or("");
    let short = &rev[..rev.len().min(7)];
    for repo in std::fs::read_dir(home.join("git/checkouts")).ok()?.flatten() {
        for co in std::fs::read_dir(repo.path()).ok()?.flatten() {
            if !short.is_empty() && !co.file_name().to_string_lossy().starts_with(short) {
                continue;
            }
            if let Some(l) = find_git(&co.path(), name, 0) {
                return Some(l);
            }
        }
    }
    None
}

fn find_git(dir: &Path, name: &str, depth: usize) -> Option<String> {
    if depth > 3 {
        return None;
    }
    let manifest = dir.join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&manifest)
        && field(&text, "name").as_deref() == Some(name)
    {
        return field(&text, "license").or_else(|| {
            // license.workspace = true: the workspace root above.
            dir.ancestors().skip(1).take(4).find_map(|a| {
                let t = std::fs::read_to_string(a.join("Cargo.toml")).ok()?;
                t.contains("[workspace.package]")
                    .then(|| field(t.split("[workspace.package]").nth(1)?, "license"))
                    .flatten()
            })
        });
    }
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let n = e.file_name();
        if p.is_dir()
            && !n.to_string_lossy().starts_with('.')
            && n != "target"
            && let Some(l) = find_git(&p, name, depth + 1)
        {
            return Some(l);
        }
    }
    None
}

/// First `key = "value"` of a manifest section (before the next table).
fn field(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            // Only the [package] table (or the text after [workspace.package]) counts.
            if t == "[package]" || t == "[workspace.package]" {
                continue;
            }
            break;
        }
        if let Some((k, v)) = t.split_once('=')
            && k.trim() == key
        {
            let v = v.trim();
            if let Some(s) = v.strip_prefix('"') {
                return Some(s.trim_end_matches('"').to_string());
            }
        }
    }
    None
}
