//! LocalSend Protocol v2 data types (100% wire-compatible with official
//! LocalSend apps on Android, iOS, Windows, macOS, and Linux).

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: &str = "2.1";
pub const MULTICAST_ADDR: &str = "224.0.0.167";
pub const DEFAULT_PORT: u16 = 53317;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub alias: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    pub fingerprint: String,
    pub port: u16,
    /// `"https"` or `"http"`.
    pub protocol: String,
    #[serde(default)]
    pub download: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
}

/// Discovered LocalSend peer on the LAN.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    pub ip: IpAddr,
    pub info: DeviceInfo,
    pub last_seen_unix: u64,
    /// The user explicitly added this peer (the only way to allow plain `http`).
    pub explicit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMeta {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    pub file_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareUploadReq {
    pub info: DeviceInfo,
    pub files: BTreeMap<String, FileMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareUploadResp {
    pub session_id: String,
    /// Map of `file_id -> upload_token`.
    pub files: BTreeMap<String, String>,
}

/// Sanitizes an incoming LocalSend filename (may contain relative subfolders)
/// so it can never escape the destination directory or hit Windows device names.
pub fn safe_dest_rel(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for seg in name.split(['/', '\\']) {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            if s == ".." {
                return None;
            }
            continue;
        }
        let clean: String = s
            .chars()
            .map(|c| if c < ' ' || "<>:\"|?*".contains(c) { '_' } else { c })
            .collect();
        let clean = clean.trim_end_matches([' ', '.']);
        if clean.is_empty() {
            continue;
        }
        let stem = clean.split('.').next().unwrap_or("").to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0');
        if reserved {
            out.push(format!("_{clean}"));
        } else {
            out.push(clean);
        }
    }
    if out.as_os_str().is_empty()
        || !out.components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(out)
}

/// Basic MIME type guess from filename for LocalSend `fileType`.
pub fn guess_mime(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" | "md" | "rs" | "json" | "toml" => "text/plain",
        _ => "application/octet-stream",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_dest_blocks_traversal_and_reserved_names() {
        assert_eq!(safe_dest_rel("../hack.exe"), None);
        assert_eq!(safe_dest_rel("sub/photo.jpg"), Some(PathBuf::from("sub/photo.jpg")));
        assert_eq!(safe_dest_rel("CON.txt"), Some(PathBuf::from("_CON.txt")));
    }

    #[test]
    fn device_info_serializes_as_localsend_v2_json() {
        let info = DeviceInfo {
            alias: "FolderFox".into(),
            version: PROTOCOL_VERSION.into(),
            device_model: Some("Windows".into()),
            device_type: Some("desktop".into()),
            fingerprint: "abc123".into(),
            port: DEFAULT_PORT,
            protocol: "https".into(),
            download: false,
            announce: Some(true),
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"deviceModel\":\"Windows\""));
        assert!(json.contains("\"deviceType\":\"desktop\""));
        let back: DeviceInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(back, info);
    }
}
