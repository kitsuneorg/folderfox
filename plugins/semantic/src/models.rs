//! Resumable, SHA-256-verified downloader for EmbeddingGemma 2 GGUF weights
//! and prebuilt official `llama.cpp` server binaries.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::config::{Config, Device};

/// Pinned EmbeddingGemma 2 GGUF revision (same weights & checksums verified by DigUp).
pub const MODEL_REPO: &str = "ggml-org/embeddinggemma-2-GGUF";
pub const MODEL_REVISION: &str = "bfcd298762cc34d0357ece5ebdd31791a3a374d8";
pub const VECTOR_DIM: usize = 768;

/// Pinned official `llama.cpp` release tag.
pub const LLAMA_TAG: &str = "b13331";

#[derive(Clone, Copy, Debug)]
pub struct ModelFile {
    pub name: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

impl ModelFile {
    pub fn url(&self) -> String {
        format!("https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_REVISION}/{}", self.name)
    }
}

/// Text encoder (310 MB) — required for queries and text/code/document indexing.
pub const TEXT_MODEL: ModelFile = ModelFile {
    name: "embeddinggemma-2-Q8_0.gguf",
    bytes: 309_855_456,
    sha256: "2188ac1deca4b77dffefd603c2776a9d76d9d74ec01841392982ebb840b09135",
};

/// Multimodal projector (555 MB) — enables image & audio embeddings.
pub const MEDIA_MODEL: ModelFile = ModelFile {
    name: "mmproj-embeddinggemma-2-Q8_0.gguf",
    bytes: 554_821_024,
    sha256: "c4a8a52691ecef40618438928bdf9e68379b854e24166f292592353db0aab64f",
};

#[derive(Clone, Copy, Debug)]
pub struct RuntimeAsset {
    pub variant: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
    pub is_zip: bool,
}

impl RuntimeAsset {
    pub fn url(&self) -> String {
        format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_TAG}/{}", self.file)
    }
}

pub fn runtime_asset(device: Device) -> RuntimeAsset {
    #[cfg(windows)]
    match device {
        Device::Auto => RuntimeAsset {
            variant: "win-vulkan",
            file: "llama-b13331-bin-win-vulkan-x64.zip",
            sha256: "b57f05cb6a60f286764aeb308232b0afa639eac00a1d446a2bc3c8c9b5af49d7",
            is_zip: true,
        },
        Device::Cpu => RuntimeAsset {
            variant: "win-cpu",
            file: "llama-b13331-bin-win-cpu-x64.zip",
            sha256: "0bd6766ed70482cdc66a5cf51353df63129fdf85d85e963289ad05fcf413ff2f",
            is_zip: true,
        },
    }
    #[cfg(not(windows))]
    match device {
        Device::Auto => RuntimeAsset {
            variant: "linux-vulkan",
            file: "llama-b13331-bin-ubuntu-vulkan-x64.tar.gz",
            sha256: "e57c35533160f5f231a4b4041a66e1f2b9a15c26fd78a3eedff205256502e461",
            is_zip: false,
        },
        Device::Cpu => RuntimeAsset {
            variant: "linux-cpu",
            file: "llama-b13331-bin-ubuntu-x64.tar.gz",
            sha256: "08fc96b1721f3ab3126757ed58be1ffee2761411e1b2e439040fad1b5098e3cf",
            is_zip: false,
        },
    }
}

#[derive(Default)]
pub struct JobControl {
    pub paused: AtomicBool,
    pub cancelled: AtomicBool,
}

impl JobControl {
    pub fn wait_if_paused(&self) -> Result<(), String> {
        while self.paused.load(Ordering::Relaxed) {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        if self.cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        Ok(())
    }
}

pub fn text_model_path(cfg: &Config) -> PathBuf {
    cfg.models_dir().join(TEXT_MODEL.name)
}

pub fn media_model_path(cfg: &Config) -> PathBuf {
    cfg.models_dir().join(MEDIA_MODEL.name)
}

pub fn llama_server_path(cfg: &Config, device: Device) -> Option<PathBuf> {
    let asset = runtime_asset(device);
    let dir = cfg.runtime_dir().join(format!("{LLAMA_TAG}-{}", asset.variant));
    let exe = format!("llama-server{}", std::env::consts::EXE_SUFFIX);
    find_file_recursive(&dir, &exe)
}

fn find_file_recursive(dir: &Path, target: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(target) {
            return Some(path);
        }
        if path.is_dir() {
            if let Some(found) = find_file_recursive(&path, target) {
                return Some(found);
            }
        }
    }
    None
}

/// Serializes asset downloads and verification within this process.
static ASSETS_LOCK: Mutex<()> = Mutex::new(());
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Serialize, Deserialize)]
struct DigestStamp {
    size: u64,
    #[serde(default)]
    mtime_ns: u64,
    sha256: String,
}

/// Remembers SHA-256 digests already verified, keyed by `(size, mtime)` so
/// the huge model files are not re-hashed on every start.
#[derive(Default, Serialize, Deserialize)]
struct VerifiedCache {
    #[serde(default)]
    entries: HashMap<String, DigestStamp>,
}

impl VerifiedCache {
    fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self, path: &Path) {
        let Ok(json) = serde_json::to_vec(self) else { return };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        if fs::write(&tmp, json).is_ok() && fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }

    fn matches(&mut self, key: &str, path: &Path, expected_sha256: &str, expected_len: Option<u64>) -> bool {
        let Ok(meta) = fs::metadata(path) else { return false };
        if !meta.is_file() || meta.len() == 0 || expected_len.is_some_and(|len| len != meta.len()) {
            self.entries.remove(key);
            return false;
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs().saturating_mul(1_000_000_000).saturating_add(u64::from(d.subsec_nanos())))
            .unwrap_or(0);
        if let Some(stamp) = self.entries.get(key)
            && stamp.size == meta.len()
            && stamp.mtime_ns == mtime_ns
            && stamp.sha256.eq_ignore_ascii_case(expected_sha256)
        {
            return true;
        }
        let ok = sha256_file(path).is_ok_and(|sum| sum.eq_ignore_ascii_case(expected_sha256));
        if ok {
            self.record(key, path, expected_sha256);
        } else {
            self.entries.remove(key);
        }
        ok
    }

    fn record(&mut self, key: &str, path: &Path, sha256: &str) {
        let Ok(meta) = fs::metadata(path) else { return };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs().saturating_mul(1_000_000_000).saturating_add(u64::from(d.subsec_nanos())))
            .unwrap_or(0);
        self.entries.insert(
            key.to_string(),
            DigestStamp { size: meta.len(), mtime_ns, sha256: sha256.to_string() },
        );
    }
}

#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
pub(crate) fn ensure_tls_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Ensures both the `llama.cpp` server binary and the EmbeddingGemma 2 GGUF
/// model files exist and match their pinned SHA-256 digests.
pub fn ensure_assets(
    cfg: &Config,
    ctl: &JobControl,
    mut on_progress: impl FnMut(u64, u64, &str),
) -> Result<(), String> {
    let _one = ASSETS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(cfg.models_dir()).map_err(|e| e.to_string())?;
    fs::create_dir_all(cfg.runtime_dir()).map_err(|e| e.to_string())?;

    // Large downloads may take minutes, but a stalled read fails after 60 s.
    ensure_tls_provider();
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .new_agent();

    let cache_path = cfg.data.join("verified.json");
    let mut cache = VerifiedCache::load(&cache_path);

    let need_media = cfg.include_media;
    let total_model_bytes = TEXT_MODEL.bytes + if need_media { MEDIA_MODEL.bytes } else { 0 };
    let mut done_before = 0u64;

    // 1. Verify or install the llama.cpp server runtime.
    let asset = runtime_asset(cfg.device);
    let dest_dir = cfg.runtime_dir().join(format!("{LLAMA_TAG}-{}", asset.variant));
    let server_stamp = dest_dir.join(".server.sha256");
    let runtime_ok = match (llama_server_path(cfg, cfg.device), fs::read_to_string(&server_stamp).ok()) {
        (Some(server), Some(expected)) => {
            let expected = expected.trim();
            !expected.is_empty() && cache.matches(&format!("runtime:{}", asset.variant), &server, expected, None)
        }
        _ => false,
    };
    if !runtime_ok {
        let archive_path = cfg.runtime_dir().join(asset.file);
        let archive_key = format!("archive:{}", asset.file);
        let archive_ok =
            archive_path.is_file() && cache.matches(&archive_key, &archive_path, asset.sha256, None);
        if !archive_ok {
            on_progress(0, total_model_bytes, cfg.t("Downloading llama.cpp runtime…", "Скачивание движка llama.cpp…"));
            download_verified(&agent, &asset.url(), &archive_path, asset.sha256, ctl, |done, total| {
                let note = format!(
                    "{} ({:.1} / {:.1} MB)",
                    cfg.t("Downloading llama.cpp…", "Скачивание llama.cpp…"),
                    done as f64 / 1_048_576.0,
                    total.max(done) as f64 / 1_048_576.0
                );
                on_progress(done, total.max(total_model_bytes), &note);
            })?;
            cache.record(&archive_key, &archive_path, asset.sha256);
        }
        on_progress(0, total_model_bytes, cfg.t("Extracting llama.cpp…", "Распаковка llama.cpp…"));
        extract_runtime(&archive_path, &dest_dir, asset.is_zip)?;
        let _ = fs::remove_file(&archive_path);
        cache.entries.remove(&archive_key);
        let server = llama_server_path(cfg, cfg.device)
            .ok_or_else(|| "llama-server binary not found inside downloaded archive".to_string())?;
        let digest = sha256_file(&server)?;
        fs::write(&server_stamp, &digest).map_err(|e| e.to_string())?;
        cache.record(&format!("runtime:{}", asset.variant), &server, &digest);
    }

    // 2. Verify or download the text model (310 MB).
    let text_dst = text_model_path(cfg);
    let text_ok = text_dst.is_file()
        && cache.matches("model:text", &text_dst, TEXT_MODEL.sha256, Some(TEXT_MODEL.bytes));
    if !text_ok {
        let _ = fs::remove_file(&text_dst);
        download_verified(&agent, &TEXT_MODEL.url(), &text_dst, TEXT_MODEL.sha256, ctl, |done, _| {
            let note = format!(
                "{} ({:.0} / {:.0} MB)",
                TEXT_MODEL.name,
                done as f64 / 1_048_576.0,
                TEXT_MODEL.bytes as f64 / 1_048_576.0
            );
            on_progress(done_before + done, total_model_bytes, &note);
        })?;
        cache.record("model:text", &text_dst, TEXT_MODEL.sha256);
    }
    done_before += TEXT_MODEL.bytes;

    // 3. Verify or download the multimodal projector (555 MB) if enabled.
    if need_media {
        let media_dst = media_model_path(cfg);
        let media_ok = media_dst.is_file()
            && cache.matches("model:media", &media_dst, MEDIA_MODEL.sha256, Some(MEDIA_MODEL.bytes));
        if !media_ok {
            let _ = fs::remove_file(&media_dst);
            download_verified(&agent, &MEDIA_MODEL.url(), &media_dst, MEDIA_MODEL.sha256, ctl, |done, _| {
                let note = format!(
                    "{} ({:.0} / {:.0} MB)",
                    MEDIA_MODEL.name,
                    done as f64 / 1_048_576.0,
                    MEDIA_MODEL.bytes as f64 / 1_048_576.0
                );
                on_progress(done_before + done, total_model_bytes, &note);
            })?;
            cache.record("model:media", &media_dst, MEDIA_MODEL.sha256);
        }
    }

    cache.save(&cache_path);
    on_progress(total_model_bytes, total_model_bytes, cfg.t("Ready", "Готово"));
    Ok(())
}

/// Parses `bytes 100-199/1000` or `bytes 100-199/*`.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = match end.trim() {
        "" => None,
        e => Some(e.parse().ok()?),
    };
    Some((start, end, total))
}

fn promote_part(part: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    fs::rename(part, dest).map_err(|e| e.to_string())
}

/// Downloads `url` to `dest` with `.part` resume and SHA-256 verification.
pub fn download_verified(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    ctl: &JobControl,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    ctl.wait_if_paused()?;
    let part = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("bin")
    ));
    let mut existing = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    let mut range_total_hint = None;
    let mut restarted = false;
    let resp = loop {
        let mut req = agent.get(url);
        if existing > 0 {
            req = req.header("Range", &format!("bytes={existing}-"));
        }
        let resp = req.call().map_err(|e| format!("download failed: {e}"))?;
        let status = resp.status().as_u16();
        match status {
            200 => {
                // Server ignored Range; restart from 0.
                existing = 0;
                break resp;
            }
            206 => {
                let range_header = resp
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let Some((start, end, total)) = parse_content_range(range_header) else {
                    return Err(format!("invalid Content-Range from server: {range_header:?}"));
                };
                if start != existing {
                    return Err(format!(
                        "server sent a wrong range: expected start {existing}, got {range_header:?}"
                    ));
                }
                let content_len = resp
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                if let Some(end) = end
                    && content_len > 0
                    && end.checked_sub(start).and_then(|d| d.checked_add(1)) != Some(content_len)
                {
                    return Err(format!("Content-Range does not match Content-Length: {range_header:?}"));
                }
                if let Some(total) = total
                    && content_len > 0
                    && existing.checked_add(content_len) != Some(total)
                {
                    return Err(format!("Content-Range total does not match: {range_header:?}"));
                }
                range_total_hint = total;
                break resp;
            }
            416 => {
                if existing > 0 && !restarted {
                    // The `.part` may already be the complete file.
                    if let Ok(actual) = sha256_file(&part)
                        && actual.eq_ignore_ascii_case(expected_sha256)
                    {
                        promote_part(&part, dest)?;
                        on_progress(existing, existing);
                        return Ok(());
                    }
                    let _ = fs::remove_file(&part);
                    existing = 0;
                    restarted = true;
                    continue;
                }
                return Err(format!("unexpected HTTP status {status}"));
            }
            _ => return Err(format!("unexpected HTTP status {status}")),
        }
    };

    let content_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let total = if content_len > 0 {
        existing.saturating_add(content_len)
    } else {
        range_total_hint.unwrap_or(existing)
    };

    let mut file = if existing > 0 {
        OpenOptions::new().append(true).open(&part).map_err(|e| e.to_string())?
    } else {
        File::create(&part).map_err(|e| e.to_string())?
    };

    let mut reader = resp.into_body().into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = existing;
    let mut last_report = Instant::now();

    loop {
        ctl.wait_if_paused()?;
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        if last_report.elapsed() >= Duration::from_millis(180) {
            on_progress(done, total);
            last_report = Instant::now();
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);
    on_progress(done, total.max(done));

    // Verify SHA-256 of the complete `.part` file before atomic rename.
    let actual = sha256_file(&part)?;
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "SHA-256 mismatch for {}: expected {expected_sha256}, got {actual}",
            dest.file_name().and_then(|n| n.to_str()).unwrap_or("file")
        ));
    }
    promote_part(&part, dest)?;
    Ok(())
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

fn is_safe_rel_path(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components().all(|c| matches!(c, Component::Normal(_)))
}

fn extract_runtime(archive: &Path, dest: &Path, is_zip: bool) -> Result<(), String> {
    let staging = dest.with_file_name(format!(
        ".{}.staging-{}-{}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("runtime"),
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| e.to_string())?;

    let result = if is_zip {
        extract_zip(archive, &staging)
    } else {
        extract_tar_gz(archive, &staging)
    };
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }
    let _ = fs::remove_dir_all(dest);
    if let Err(e) = fs::rename(&staging, dest) {
        let _ = fs::remove_dir_all(&staging);
        return Err(e.to_string());
    }
    Ok(())
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = entry.enclosed_name().map(PathBuf::from) else { continue };
        if !is_safe_rel_path(&rel) {
            continue;
        }
        let out = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut w = File::create(&out).map_err(|e| e.to_string())?;
            io::copy(&mut entry, &mut w).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let rel = entry.path().map_err(|e| e.to_string())?.into_owned();
        if !is_safe_rel_path(&rel) {
            continue;
        }
        let kind = entry.header().entry_type();
        let out = dest.join(&rel);
        if kind.is_dir() {
            fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else if kind.is_file() {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut w = File::create(&out).map_err(|e| e.to_string())?;
            io::copy(&mut entry, &mut w).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if let Ok(mode) = entry.header().mode() {
                    let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode & 0o777));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_archive_paths() {
        assert!(is_safe_rel_path(Path::new("bin/llama-server")));
        assert!(!is_safe_rel_path(Path::new("../escape")));
        assert!(!is_safe_rel_path(Path::new("/abs/path")));
    }

    #[test]
    fn model_urls_point_to_pinned_revision() {
        assert!(TEXT_MODEL.url().contains(MODEL_REVISION));
        assert!(MEDIA_MODEL.url().contains(MODEL_REVISION));
    }

    #[test]
    fn parses_content_ranges() {
        assert_eq!(parse_content_range("bytes 100-199/1000"), Some((100, Some(199), Some(1000))));
        assert_eq!(parse_content_range("bytes 5-/*"), Some((5, None, None)));
        assert_eq!(parse_content_range("bytes */1000"), None);
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }

    #[test]
    fn verified_cache_rechecks_changed_files() {
        let dir = std::env::temp_dir().join(format!("ff-sem-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("data.bin");
        fs::write(&file, b"hello").unwrap();
        let sha = sha256_file(&file).unwrap();
        let mut cache = VerifiedCache::default();
        assert!(cache.matches("k", &file, &sha, Some(5)));
        // Same size and mtime: served from the cache.
        assert!(cache.matches("k", &file, &sha, Some(5)));
        // Wrong pinned digest is rejected and dropped from the cache.
        assert!(!cache.matches("k", &file, &"0".repeat(64), Some(5)));
        assert!(cache.entries.get("k").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
