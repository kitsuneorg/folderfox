//! Safe `rclone` CLI wrapper backend (zero new dependencies).
//!
//! Invokes `rclone` directly via `std::process::Command` argv with no shell,
//! `Stdin::null()`, explicit `--` argument separators, validated remote names
//! and paths, bounded stdout/stderr buffers, and hard command timeouts.

use std::fmt;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_STDOUT_BYTES: usize = 32 << 20;
const MAX_STDERR_BYTES: usize = 64 << 10;

/// Single entry returned by `rclone lsjson`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RcloneEntry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub mod_time: Option<String>,
    pub mime_type: Option<String>,
}

/// Typed error returned by `rclone` operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RcloneError {
    NotInstalled,
    InvalidRemote(String),
    InvalidPath(String),
    Timeout { cmd: String, secs: u64 },
    CommandFailed { cmd: String, code: Option<i32>, stderr: String },
    Parse(String),
}

impl fmt::Display for RcloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RcloneError::NotInstalled => f.write_str("rclone is not installed or not found on PATH"),
            RcloneError::InvalidRemote(msg) => write!(f, "invalid rclone remote: {msg}"),
            RcloneError::InvalidPath(msg) => write!(f, "invalid rclone path: {msg}"),
            RcloneError::Timeout { cmd, secs } => write!(f, "rclone {cmd} timed out after {secs}s"),
            RcloneError::CommandFailed { cmd, code, stderr } => {
                if let Some(code) = code {
                    write!(f, "rclone {cmd} failed (exit {code}): {stderr}")
                } else {
                    write!(f, "rclone {cmd} terminated unexpectedly: {stderr}")
                }
            }
            RcloneError::Parse(msg) => write!(f, "failed to parse rclone output: {msg}"),
        }
    }
}

impl std::error::Error for RcloneError {}

/// Validates an `rclone` remote name, stripping an optional single trailing `:`.
///
/// Rejects empty names, leading `-` (flag injection), control characters,
/// whitespace, slashes, and colons.
pub fn validate_remote_name(name: &str) -> Result<String, RcloneError> {
    let trimmed = name.trim();
    let base = trimmed.strip_suffix(':').unwrap_or(trimmed);
    if base.is_empty() {
        return Err(RcloneError::InvalidRemote("remote name is empty".into()));
    }
    if base.starts_with('-') {
        return Err(RcloneError::InvalidRemote("remote name must not start with '-'".into()));
    }
    for ch in base.chars() {
        if ch.is_control() || ch.is_whitespace() || matches!(ch, '/' | '\\' | ':') {
            return Err(RcloneError::InvalidRemote(format!(
                "remote name contains forbidden character {ch:?}"
            )));
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+' | '@')) {
            return Err(RcloneError::InvalidRemote(format!(
                "remote name contains unsupported character {ch:?}"
            )));
        }
    }
    Ok(base.to_string())
}

/// Validates and normalizes a path inside an `rclone` remote.
///
/// Rejects control characters, leading `-` (flag injection), and `..` traversal
/// segments. Returns a forward-slash relative path (empty string for root).
pub fn normalize_remote_path(path: &str) -> Result<String, RcloneError> {
    if path.chars().any(char::is_control) {
        return Err(RcloneError::InvalidPath("path contains control characters".into()));
    }
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    if trimmed.starts_with('-') {
        return Err(RcloneError::InvalidPath("path must not start with '-'".into()));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(RcloneError::InvalidPath("path must not contain '..' segments".into()));
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

fn remote_spec(remote: &str, path: &str) -> Result<String, RcloneError> {
    let r = validate_remote_name(remote)?;
    let p = normalize_remote_path(path)?;
    if p.is_empty() {
        Ok(format!("{r}:"))
    } else {
        Ok(format!("{r}:{p}"))
    }
}

fn require_non_empty_remote_spec(remote: &str, path: &str) -> Result<String, RcloneError> {
    let r = validate_remote_name(remote)?;
    let p = normalize_remote_path(path)?;
    if p.is_empty() {
        return Err(RcloneError::InvalidPath("path must not be empty".into()));
    }
    Ok(format!("{r}:{p}"))
}

fn local_path_arg(path: &Path) -> Result<String, RcloneError> {
    let s = path
        .to_str()
        .ok_or_else(|| RcloneError::InvalidPath("local path is not valid UTF-8".into()))?;
    if s.is_empty() {
        return Err(RcloneError::InvalidPath("local path is empty".into()));
    }
    if s.chars().any(char::is_control) {
        return Err(RcloneError::InvalidPath("local path contains control characters".into()));
    }
    let bytes = s.as_bytes();
    let is_windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !path.is_absolute() && !is_windows_drive {
        let first_sep = s.find(['/', '\\']).unwrap_or(s.len());
        if s[..first_sep].contains(':') {
            return Ok(format!("./{s}"));
        }
    }
    Ok(s.to_string())
}

/// Parses stdout from `rclone listremotes`, stripping trailing `:` and skipping
/// empty or invalid entries.
pub fn parse_listremotes(stdout: &str) -> Vec<String> {
    let mut remotes = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(name) = validate_remote_name(line) {
            remotes.push(name);
        }
    }
    remotes
}

#[derive(Deserialize)]
struct RawLsJsonEntry {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Path")]
    path: String,
    // rclone reports -1 for directories or unknown sizes.
    #[serde(rename = "Size", default)]
    size: i64,
    #[serde(rename = "IsDir", default)]
    is_dir: bool,
    #[serde(rename = "ModTime", default)]
    mod_time: Option<String>,
    #[serde(rename = "MimeType", default)]
    mime_type: Option<String>,
}

/// Parses JSON array output from `rclone lsjson`.
pub fn parse_lsjson(stdout: &str) -> Result<Vec<RcloneEntry>, RcloneError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<RawLsJsonEntry> =
        serde_json::from_str(trimmed).map_err(|e| RcloneError::Parse(e.to_string()))?;
    let entries = raw
        .into_iter()
        .map(|entry| RcloneEntry {
            name: entry.name,
            path: entry.path,
            size: u64::try_from(entry.size).unwrap_or(0),
            is_dir: entry.is_dir,
            mod_time: entry.mod_time.filter(|s| !s.is_empty()),
            mime_type: entry.mime_type.filter(|s| !s.is_empty()),
        })
        .collect();
    Ok(entries)
}

fn read_bounded<R: io::Read>(mut reader: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            let take = n.min(remaining);
            out.extend_from_slice(&buf[..take]);
        }
    }
    Ok(out)
}

fn run_rclone(cmd_name: &str, args: &[&str], timeout: Duration) -> Result<String, RcloneError> {
    let mut cmd = Command::new("rclone");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                RcloneError::NotInstalled
            } else {
                RcloneError::CommandFailed {
                    cmd: cmd_name.to_string(),
                    code: None,
                    stderr: e.to_string(),
                }
            }
        })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let start = Instant::now();

    let (status, stdout_res, stderr_res, timed_out) = std::thread::scope(|scope| {
        let stdout_handle = scope.spawn(move || match stdout_pipe {
            Some(pipe) => read_bounded(pipe, MAX_STDOUT_BYTES),
            None => Ok(Vec::new()),
        });
        let stderr_handle = scope.spawn(move || match stderr_pipe {
            Some(pipe) => read_bounded(pipe, MAX_STDERR_BYTES),
            None => Ok(Vec::new()),
        });

        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        timed_out = true;
                        let _ = child.kill();
                        break child.wait();
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
                Err(e) => break Err(e),
            }
        };

        let stdout_res = stdout_handle
            .join()
            .unwrap_or_else(|_| Ok(Vec::new()));
        let stderr_res = stderr_handle
            .join()
            .unwrap_or_else(|_| Ok(Vec::new()));
        (status, stdout_res, stderr_res, timed_out)
    });

    if timed_out {
        return Err(RcloneError::Timeout {
            cmd: cmd_name.to_string(),
            secs: timeout.as_secs(),
        });
    }

    let status = status.map_err(|e| RcloneError::CommandFailed {
        cmd: cmd_name.to_string(),
        code: None,
        stderr: e.to_string(),
    })?;
    let stdout = String::from_utf8_lossy(&stdout_res.unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&stderr_res.unwrap_or_default())
        .trim()
        .to_string();

    if !status.success() {
        return Err(RcloneError::CommandFailed {
            cmd: cmd_name.to_string(),
            code: status.code(),
            stderr,
        });
    }

    Ok(stdout)
}

/// Returns the first line of `rclone version` if `rclone` is available on `PATH`.
pub fn detect_rclone() -> Option<String> {
    let out = run_rclone("version", &["version"], VERSION_TIMEOUT).ok()?;
    out.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// Lists configured `rclone` remotes.
pub fn list_remotes() -> Result<Vec<String>, RcloneError> {
    let out = run_rclone("listremotes", &["listremotes"], DEFAULT_TIMEOUT)?;
    Ok(parse_listremotes(&out))
}

/// Lists direct children of `path` on `remote`.
pub fn list_dir(remote: &str, path: &str) -> Result<Vec<RcloneEntry>, RcloneError> {
    let spec = remote_spec(remote, path)?;
    let out = run_rclone("lsjson", &["lsjson", "--", &spec], DEFAULT_TIMEOUT)?;
    parse_lsjson(&out)
}

/// Copies a remote file to `local_dst`.
pub fn copy_to_local(remote: &str, remote_path: &str, local_dst: &Path) -> Result<(), RcloneError> {
    let spec = require_non_empty_remote_spec(remote, remote_path)?;
    let dst = local_path_arg(local_dst)?;
    let _ = run_rclone("copyto", &["copyto", "--", &spec, &dst], TRANSFER_TIMEOUT)?;
    Ok(())
}

/// Copies `local_src` to `remote_dst` on `remote`.
pub fn copy_from_local(local_src: &Path, remote: &str, remote_dst: &str) -> Result<(), RcloneError> {
    let src = local_path_arg(local_src)?;
    let spec = require_non_empty_remote_spec(remote, remote_dst)?;
    let _ = run_rclone("copyto", &["copyto", "--", &src, &spec], TRANSFER_TIMEOUT)?;
    Ok(())
}

/// Creates directory `path` on `remote`.
pub fn mkdir(remote: &str, path: &str) -> Result<(), RcloneError> {
    let spec = require_non_empty_remote_spec(remote, path)?;
    let _ = run_rclone("mkdir", &["mkdir", "--", &spec], DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Deletes a remote file (`deletefile`) or directory tree (`purge`).
pub fn delete(remote: &str, path: &str, is_dir: bool) -> Result<(), RcloneError> {
    let spec = require_non_empty_remote_spec(remote, path)?;
    let sub = if is_dir { "purge" } else { "deletefile" };
    let _ = run_rclone(sub, &[sub, "--", &spec], DEFAULT_TIMEOUT)?;
    Ok(())
}

/// Renames or moves `from` to `to` within `remote`.
pub fn rename(remote: &str, from: &str, to: &str) -> Result<(), RcloneError> {
    let src = require_non_empty_remote_spec(remote, from)?;
    let dst = require_non_empty_remote_spec(remote, to)?;
    let _ = run_rclone("moveto", &["moveto", "--", &src, &dst], DEFAULT_TIMEOUT)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_remote_name_accepts_valid_and_strips_colon() {
        assert_eq!(validate_remote_name("gdrive").unwrap(), "gdrive");
        assert_eq!(validate_remote_name("gdrive:").unwrap(), "gdrive");
        assert_eq!(validate_remote_name("  s3_backup-01.eu: ").unwrap(), "s3_backup-01.eu");
        assert_eq!(validate_remote_name("user@host+1").unwrap(), "user@host+1");
    }

    #[test]
    fn validate_remote_name_rejects_injection_and_bad_chars() {
        assert!(matches!(validate_remote_name(""), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name(":"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("-config"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("--help"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("bad/name"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("bad\\name"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("a:b"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("bad name"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("bad\nname"), Err(RcloneError::InvalidRemote(_))));
        assert!(matches!(validate_remote_name("bad\0name"), Err(RcloneError::InvalidRemote(_))));
    }

    #[test]
    fn normalize_remote_path_handles_normal_and_root() {
        assert_eq!(normalize_remote_path("").unwrap(), "");
        assert_eq!(normalize_remote_path("/").unwrap(), "");
        assert_eq!(normalize_remote_path("docs/reports/2026.pdf").unwrap(), "docs/reports/2026.pdf");
        assert_eq!(normalize_remote_path("/docs//./sub/file.txt/").unwrap(), "docs/sub/file.txt");
        assert_eq!(normalize_remote_path("docs\\sub\\file.txt").unwrap(), "docs/sub/file.txt");
    }

    #[test]
    fn normalize_remote_path_rejects_traversal_flags_and_control_chars() {
        assert!(matches!(normalize_remote_path(".."), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("../secret"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("docs/../../etc"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("docs\\..\\etc"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("-flag"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("--config=/tmp/x"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("/-flag"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("a\0b"), Err(RcloneError::InvalidPath(_))));
        assert!(matches!(normalize_remote_path("a\nb"), Err(RcloneError::InvalidPath(_))));
    }

    #[test]
    fn parse_listremotes_filters_and_strips_colons() {
        let out = "gdrive:\n\n  s3-prod:  \n--bad:\nvalid_2\nbad/remote:\n";
        assert_eq!(parse_listremotes(out), vec!["gdrive", "s3-prod", "valid_2"]);
        assert!(parse_listremotes("").is_empty());
    }

    #[test]
    fn parse_lsjson_parses_valid_empty_and_rejects_malformed() {
        let json = r#"[
            {
                "Path": "Docs",
                "Name": "Docs",
                "Size": -1,
                "MimeType": "inode/directory",
                "ModTime": "2026-01-02T03:04:05Z",
                "IsDir": true
            },
            {
                "Path": "report.pdf",
                "Name": "report.pdf",
                "Size": 4096,
                "MimeType": "",
                "ModTime": "2026-02-03T04:05:06Z",
                "IsDir": false
            }
        ]"#;
        let entries = parse_lsjson(json).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            RcloneEntry {
                name: "Docs".into(),
                path: "Docs".into(),
                size: 0,
                is_dir: true,
                mod_time: Some("2026-01-02T03:04:05Z".into()),
                mime_type: Some("inode/directory".into()),
            }
        );
        assert_eq!(
            entries[1],
            RcloneEntry {
                name: "report.pdf".into(),
                path: "report.pdf".into(),
                size: 4096,
                is_dir: false,
                mod_time: Some("2026-02-03T04:05:06Z".into()),
                mime_type: None,
            }
        );

        assert!(parse_lsjson("").unwrap().is_empty());
        assert!(parse_lsjson("   ").unwrap().is_empty());
        assert!(parse_lsjson("[]").unwrap().is_empty());
        assert!(matches!(parse_lsjson("{broken"), Err(RcloneError::Parse(_))));
        assert!(matches!(parse_lsjson("not json"), Err(RcloneError::Parse(_))));
    }

    #[test]
    fn remote_spec_rejects_empty_path_for_destructive_ops() {
        assert_eq!(remote_spec("gdrive", "").unwrap(), "gdrive:");
        assert_eq!(remote_spec("gdrive:", "/docs/a.txt").unwrap(), "gdrive:docs/a.txt");
        assert!(matches!(
            require_non_empty_remote_spec("gdrive", ""),
            Err(RcloneError::InvalidPath(_))
        ));
        assert!(matches!(
            require_non_empty_remote_spec("gdrive", "/"),
            Err(RcloneError::InvalidPath(_))
        ));
    }

    #[test]
    fn local_path_arg_prefixes_relative_colon_paths() {
        assert_eq!(local_path_arg(Path::new("foo:bar")).unwrap(), "./foo:bar");
        assert_eq!(local_path_arg(Path::new("sub/foo:bar")).unwrap(), "sub/foo:bar");
        assert_eq!(local_path_arg(Path::new("/tmp/foo:bar")).unwrap(), "/tmp/foo:bar");
        assert_eq!(local_path_arg(Path::new(r"C:\foo\bar")).unwrap(), r"C:\foo\bar");
        assert_eq!(local_path_arg(Path::new("C:/foo/bar")).unwrap(), "C:/foo/bar");
    }
}
