//! `folderfox-cloud`: unified remote storage & self-hosted cloud VFS for FolderFox.
//!
//! Supported backends (Windows & Linux):
//! - **WebDAV** (Nextcloud, OwnCloud, Cloudreve WebDAV, generic WebDAV)
//! - **Immich** (REST API with `x-api-key`: Albums, Favorites, thumbnails, downloads)
//! - **Cloudreve** (REST API v3/v4 + WebDAV bridge)
//! - **SFTP** (`russh` + `russh-sftp`, pure Rust; host keys checked against `known_hosts`)
//! - **S3** (Amazon S3, MinIO, R2, B2, ...; Signature Version 4)
//! - **FTP** (`ftp://` plain, `ftps://` explicit TLS with certificate verification, via `suppaftp`)

pub mod cloudreve;
pub mod ftp;
pub mod immich;
pub mod known_hosts;
pub mod rclone;
pub mod s3;
pub mod sftp;
pub mod webdav;

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Timeout for establishing a connection (TCP and TLS) to a cloud server.
pub(crate) const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for sending request headers / a small request body.
pub(crate) const HTTP_SEND_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Timeout for receiving response headers (and the first body byte).
pub(crate) const HTTP_RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);
/// Idle timeout for each transport read/write while streaming a body.
pub(crate) const HTTP_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
/// Overall deadline for short metadata/API calls (never for file transfers).
pub(crate) const HTTP_API_TIMEOUT: Duration = Duration::from_secs(60);
/// Total time allowed for a small API response body (never a file transfer).
pub(crate) const HTTP_API_BODY_TIMEOUT: Duration = Duration::from_secs(120);

static TLS_ONCE: std::sync::Once = std::sync::Once::new();

/// Installs the ring CryptoProvider for rustls. `ureq` is built with
/// `rustls-no-provider`, so its agents use this process-wide default.
#[allow(deprecated)] // ring is required to keep aws-lc-rs out of the build
pub fn ensure_tls_provider() {
    TLS_ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloudKind {
    WebDav,
    Nextcloud,
    Immich,
    Cloudreve,
    Ftp,
    Sftp,
    S3,
}

impl CloudKind {
    pub fn label(self) -> &'static str {
        match self {
            CloudKind::WebDav => "WebDAV",
            CloudKind::Nextcloud => "Nextcloud",
            CloudKind::Immich => "Immich",
            CloudKind::Cloudreve => "Cloudreve",
            CloudKind::Ftp => "FTP",
            CloudKind::Sftp => "SFTP",
            CloudKind::S3 => "S3",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudProfile {
    pub id: String,
    pub name: String,
    pub kind: CloudKind,
    /// Base URL (e.g. `https://cloud.example.com`, `ftp://host:21`).
    pub endpoint: String,
    #[serde(default)]
    pub username: String,
    /// Password, App Password, or API Key (Immich `x-api-key` / Cloudreve token).
    #[serde(default)]
    pub secret: String,
    #[serde(default)]
    pub root_path: String,
    /// Skip TLS certificate verification (self-signed servers). Insecure; off
    /// by default. Only honoured by the Immich backend.
    #[serde(default)]
    pub insecure_tls: bool,
    /// SFTP: private key file (the `secret` is then its passphrase).
    #[serde(default)]
    pub key_file: String,
    /// SFTP: hosts to go through, the first one first. Taken from
    /// `~/.ssh/config` at every connection, never saved.
    #[serde(skip)]
    pub jumps: Vec<Jump>,
}

impl std::fmt::Debug for CloudProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudProfile")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("endpoint", &self.endpoint)
            .field("username", &self.username)
            // Never print the password / API key / passphrase.
            .field("secret", &"***")
            .field("root_path", &self.root_path)
            .field("insecure_tls", &self.insecure_tls)
            .field("key_file", &self.key_file)
            .field("jumps", &self.jumps)
            .finish()
    }
}

/// A host on the way to an SFTP server (`ProxyJump`). It is logged in to with
/// the agent or a key, never with the password of the account.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Jump {
    /// `host:port`
    pub endpoint: String,
    pub username: String,
    pub key_file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    /// Virtual path relative to profile root (`"Albums/Vacation/img.jpg"`).
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: Option<i64>,
    /// Optional opaque backend identifier (Immich asset/album UUID, Cloudreve object ID).
    pub remote_id: Option<String>,
    /// Optional thumbnail URL for fast gallery previews.
    pub thumbnail_url: Option<String>,
    /// Immich: the album an asset was listed in (its id), so that taking it
    /// out of the album never goes through the album's display name.
    pub parent_id: Option<String>,
    /// Immich: shape, length and local time of a photo or video.
    pub media: Option<MediaInfo>,
}

/// What a photo service knows about a picture or a video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaInfo {
    /// Pixels as shown (after rotation).
    pub width: u32,
    pub height: u32,
    /// Length of a video.
    pub secs: Option<u32>,
    /// Wall clock time where it was taken, as if it were UTC.
    pub local_unix: Option<i64>,
}

impl MediaInfo {
    pub fn aspect(&self) -> Option<f32> {
        (self.width > 0 && self.height > 0).then(|| self.width as f32 / self.height as f32)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudProfiles {
    pub profiles: Vec<CloudProfile>,
}

impl CloudProfiles {
    pub fn find(&self, id: &str) -> Option<&CloudProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn upsert(&mut self, profile: CloudProfile) {
        if let Some(slot) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *slot = profile;
        } else {
            self.profiles.push(profile);
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        self.profiles.len() != before
    }
}

/// Progress sink and cancel check for transfers. `bytes` is called with the
/// size of every chunk moved; `cancelled` is polled between chunks (it may
/// block while a job is paused) and a `true` stops the transfer.
pub trait Progress {
    fn bytes(&self, _n: u64) {}
    fn cancelled(&self) -> bool {
        false
    }
    /// Optional hard limit on the number of bytes a single download may write.
    fn max_bytes(&self) -> Option<u64> {
        None
    }
}

/// A [`Progress`] that ignores everything.
pub struct NoProgress;
impl Progress for NoProgress {}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A number that is unique within this run (for temporary file names).
pub(crate) fn next_seq() -> u64 {
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// An unguessable, per-call token for temporary/backup remote filenames so
/// concurrent clients or restarted processes never collide on `.part`/`.bak`.
pub(crate) fn unique_temp_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher as _;
    let seq = next_seq();
    let pid = std::process::id();
    let a = RandomState::new().hash_one((pid, seq, 0u8));
    let b = RandomState::new().hash_one((pid, seq, 1u8));
    format!("{a:016x}{b:016x}-{seq}")
}

/// Error text of a transfer stopped by [`Progress::cancelled`].
pub const CANCELLED: &str = "cancelled";

/// Error text of a download that would exceed [`Progress::max_bytes`].
pub const TOO_LARGE: &str = "too large";

/// True for the error of a cancelled transfer.
pub fn is_cancelled(err: &str) -> bool {
    err == CANCELLED
}

/// A reader that reports every chunk to a [`Progress`] and fails once it is
/// cancelled.
pub(crate) struct ProgressReader<'a, R> {
    inner: R,
    progress: &'a dyn Progress,
}

impl<'a, R> ProgressReader<'a, R> {
    pub(crate) fn new(inner: R, progress: &'a dyn Progress) -> Self {
        Self { inner, progress }
    }
}

impl<R: std::io::Read> std::io::Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.progress.cancelled() {
            return Err(std::io::Error::other(CANCELLED));
        }
        let n = self.inner.read(buf)?;
        self.progress.bytes(n as u64);
        Ok(n)
    }
}

/// Reads at most a fixed number of bytes from another reader.
struct LimitedReader<'a, R: ?Sized> {
    inner: &'a mut R,
    remaining: u64,
}

impl<R: std::io::Read + ?Sized> std::io::Read for LimitedReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let max = self.remaining.min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..max])?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

/// Copies `reader` into `out` in chunks, reporting progress; stops with
/// [`CANCELLED`] once cancelled or [`TOO_LARGE`] past [`Progress::max_bytes`].
pub(crate) fn copy_with(
    reader: &mut dyn std::io::Read,
    out: &mut dyn std::io::Write,
    progress: &dyn Progress,
) -> Result<u64, String> {
    let limit = progress.max_bytes();
    // Read at most one byte past the limit, so an oversized body stops
    // immediately instead of being drained to EOF.
    let mut limited = limit.map(|limit| LimitedReader { inner: &mut *reader, remaining: limit.saturating_add(1) });
    let reader: &mut dyn std::io::Read = match &mut limited {
        Some(r) => r,
        None => reader,
    };
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        if progress.cancelled() {
            return Err(CANCELLED.into());
        }
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(total);
        }
        if let Some(limit) = limit
            && total.saturating_add(n as u64) > limit
        {
            return Err(TOO_LARGE.into());
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        progress.bytes(n as u64);
        total += n as u64;
    }
}

/// What a backend can do at a place. For `Upload` and `Mkdir` the path is the
/// target folder, for `Delete` and `Rename` the item itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Upload,
    Mkdir,
    Delete,
    Rename,
}

/// Whether `op` makes sense at `rel_path` for `kind` (no network access).
/// Plain file services allow everything everywhere; Immich is a photo
/// library whose folders are virtual: albums can be created, renamed and
/// deleted, photos uploaded into an album or `Recent` and removed, nothing
/// else.
pub fn supports(kind: CloudKind, op: Op, rel_path: &str) -> bool {
    if kind != CloudKind::Immich {
        return true;
    }
    immich::supports(op, rel_path)
}

/// Lists entries inside `rel_path` (empty = root) on `profile`.
pub fn list(profile: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::list(profile, rel_path),
        CloudKind::Immich => immich::list(profile, rel_path),
        CloudKind::Cloudreve => cloudreve::list(profile, rel_path),
        CloudKind::Ftp => ftp::list(profile, rel_path),
        CloudKind::Sftp => sftp::list(profile, rel_path),
        CloudKind::S3 => s3::list(profile, rel_path),
    }
}

/// Maximum body size for directory listing / API metadata responses (128 MiB).
pub(crate) const MAX_API_BODY_BYTES: u64 = 128 << 20;

/// Matches an HTTP/FTP numeric status code as a standalone token so host ports
/// (`host:4040`) and filenames (`report_5501.txt`) never look like errors.
fn has_status_code(low: &str, code: &str) -> bool {
    let bytes = low.as_bytes();
    let needle = code.as_bytes();
    let mut start = 0;
    while let Some(pos) = low[start..].find(code).map(|i| start + i) {
        let before_ok = pos == 0 || {
            let b = bytes[pos - 1];
            !(b.is_ascii_alphanumeric() || b == b':' || b == b'.' || b == b'/' || b == b'-' || b == b'_')
        };
        let end = pos + needle.len();
        let after_ok = end == bytes.len() || {
            let b = bytes[end];
            !(b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        };
        if before_ok && after_ok {
            return true;
        }
        start = pos + needle.len();
    }
    false
}

/// True when an error text means "no such folder" (and not a network or
/// permission failure).
pub fn looks_missing(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    has_status_code(&low, "404")
        || has_status_code(&low, "550")
        || low.contains("not found")
        || low.contains("not exist")
        || low.contains("no such")
}

/// Like [`list`], but `Ok(None)` for a folder that does not exist; every
/// other failure stays an error (so a failed listing is never read as "empty").
pub fn list_existing(profile: &CloudProfile, rel_path: &str) -> Result<Option<Vec<RemoteEntry>>, String> {
    match list(profile, rel_path) {
        Ok(v) => Ok(Some(v)),
        Err(e) if looks_missing(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Like [`list`], but fails when the answer could not be read in full (an
/// FTP line that does not parse), so it can be trusted to say a folder is
/// empty.
pub fn list_complete(profile: &CloudProfile, rel_path: &str) -> Result<Vec<RemoteEntry>, String> {
    match profile.kind {
        CloudKind::Ftp => ftp::list_strict(profile, rel_path),
        _ => list(profile, rel_path),
    }
}

/// Makes `entry` (an Immich photo) appear also in the folder `dest_dir`
/// without transferring it: added to an album or marked a favorite. Other
/// services have no such thing.
pub fn link_within(profile: &CloudProfile, entry: &RemoteEntry, dest_dir: &str, dest_id: Option<&str>) -> Result<(), String> {
    match profile.kind {
        CloudKind::Immich => immich::link(profile, entry, dest_dir, dest_id),
        _ => Err(UNSUPPORTED.into()),
    }
}

/// Takes `entry` (an Immich photo) out of the folder it was listed in
/// without deleting it: removed from its album or unmarked as a favorite.
/// Never moves it to the trash.
pub fn unlink_within(profile: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    match profile.kind {
        CloudKind::Immich => immich::unlink(profile, entry),
        _ => Err(UNSUPPORTED.into()),
    }
}

/// Splits `"a/b/c"` into `("a/b", "c")`; a single name has an empty parent.
pub fn split_rel(rel_path: &str) -> (&str, &str) {
    let rel = rel_path.trim_matches('/');
    match rel.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => ("", rel),
    }
}

/// Immich only: downloads the server-made thumbnail of `entry` to
/// `local_dest` (a small image). Other kinds have none.
pub fn download_thumbnail(profile: &CloudProfile, entry: &RemoteEntry, local_dest: &Path) -> Result<(), String> {
    match profile.kind {
        CloudKind::Immich => immich::download_thumbnail(profile, entry, local_dest),
        _ => Err(UNSUPPORTED.into()),
    }
}

/// Downloads a remote file to `local_dest`.
pub fn download(profile: &CloudProfile, entry: &RemoteEntry, local_dest: &Path) -> Result<(), String> {
    download_with(profile, entry, local_dest, &NoProgress)
}

/// Like [`download`], reporting progress and honouring cancel. A cancelled or
/// failed download may leave a partial `local_dest`.
pub fn download_with(
    profile: &CloudProfile,
    entry: &RemoteEntry,
    local_dest: &Path,
    progress: &dyn Progress,
) -> Result<(), String> {
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::download(profile, &entry.rel_path, local_dest, progress),
        CloudKind::Immich => immich::download(profile, entry, local_dest, progress),
        CloudKind::Cloudreve => cloudreve::download(profile, entry, local_dest, progress),
        CloudKind::Ftp => ftp::download(profile, &entry.rel_path, local_dest, progress),
        CloudKind::Sftp => sftp::download(profile, &entry.rel_path, local_dest, progress),
        CloudKind::S3 => s3::download(profile, &entry.rel_path, local_dest, progress),
    }
}

/// Uploads `local_src` into `remote_dir` under its own name.
pub fn upload(profile: &CloudProfile, local_src: &Path, remote_dir: &str) -> Result<(), String> {
    let name = local_src.file_name().and_then(|n| n.to_str()).ok_or("Некорректное имя файла")?;
    put(profile, local_src, remote_dir, name, false, &NoProgress)
}

/// Uploads `local_src` into `remote_dir` as `remote_name`. With `overwrite`
/// an existing item of that name is replaced (services that refuse to upload
/// over a file get it deleted first).
pub fn put(
    profile: &CloudProfile,
    local_src: &Path,
    remote_dir: &str,
    remote_name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    put_to(profile, local_src, remote_dir, None, remote_name, overwrite, progress)
}

/// Like [`put`]; `dest_id` is the remote id of the target folder as it was
/// listed (Immich albums are checked against it, never found by name alone).
pub fn put_to(
    profile: &CloudProfile,
    local_src: &Path,
    remote_dir: &str,
    dest_id: Option<&str>,
    remote_name: &str,
    overwrite: bool,
    progress: &dyn Progress,
) -> Result<(), String> {
    if !supports(profile.kind, Op::Upload, remote_dir) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::put(profile, local_src, remote_dir, remote_name, overwrite, progress),
        CloudKind::Immich => immich::put(profile, local_src, remote_dir, remote_name, dest_id, progress),
        CloudKind::Cloudreve => cloudreve::put(profile, local_src, remote_dir, remote_name, overwrite, progress),
        CloudKind::Ftp => ftp::put(profile, local_src, remote_dir, remote_name, overwrite, progress),
        CloudKind::Sftp => sftp::put(profile, local_src, remote_dir, remote_name, overwrite, progress),
        CloudKind::S3 => s3::put(profile, local_src, remote_dir, remote_name, overwrite, progress),
    }
}

/// Creates the folder `name` inside `parent_rel`.
pub fn mkdir(profile: &CloudProfile, parent_rel: &str, name: &str) -> Result<(), String> {
    if !supports(profile.kind, Op::Mkdir, parent_rel) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::mkdir(profile, parent_rel, name),
        CloudKind::Immich => immich::mkdir(profile, parent_rel, name),
        CloudKind::Cloudreve => cloudreve::mkdir(profile, parent_rel, name),
        CloudKind::Ftp => ftp::mkdir(profile, parent_rel, name),
        CloudKind::Sftp => sftp::mkdir(profile, parent_rel, name),
        CloudKind::S3 => s3::mkdir(profile, parent_rel, name),
    }
}

/// Renames an item inside its folder.
pub fn rename(profile: &CloudProfile, entry: &RemoteEntry, new_name: &str) -> Result<(), String> {
    if !supports(profile.kind, Op::Rename, &entry.rel_path) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::rename(profile, &entry.rel_path, new_name),
        CloudKind::Immich => immich::rename(profile, entry, new_name),
        CloudKind::Cloudreve => cloudreve::rename(profile, entry, new_name),
        CloudKind::Ftp => ftp::rename(profile, &entry.rel_path, new_name),
        CloudKind::Sftp => sftp::rename(profile, &entry.rel_path, new_name),
        CloudKind::S3 => s3::rename(profile, &entry.rel_path, new_name),
    }
}

/// Deletes a remote file or directory (folders with their contents).
pub fn delete(profile: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    if !supports(profile.kind, Op::Delete, &entry.rel_path) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::delete(profile, &entry.rel_path),
        CloudKind::Immich => immich::delete(profile, entry),
        CloudKind::Cloudreve => cloudreve::delete(profile, entry),
        CloudKind::Ftp => ftp::delete(profile, &entry.rel_path, entry.is_dir),
        CloudKind::Sftp => sftp::delete(profile, &entry.rel_path, entry.is_dir),
        CloudKind::S3 => s3::delete(profile, &entry.rel_path, entry.is_dir),
    }
}

/// Whether `kind` supports non-recursive removal of an empty folder.
/// WebDAV/Nextcloud/Cloudreve `DELETE` is recursive per RFC 4918 §9.6.1 and
/// Immich albums are collections, so those are intentionally excluded.
pub fn can_prune_empty_dir(kind: CloudKind) -> bool {
    matches!(kind, CloudKind::Ftp | CloudKind::Sftp | CloudKind::S3)
}

/// Removes a remote folder ONLY if it is empty (non-recursive).
/// Returns [`UNSUPPORTED`] on backends whose delete is recursive (WebDAV/Cloudreve/Immich).
pub fn delete_empty_dir(profile: &CloudProfile, entry: &RemoteEntry) -> Result<(), String> {
    if !entry.is_dir || !supports(profile.kind, Op::Delete, &entry.rel_path) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::Ftp => ftp::delete_empty_dir(profile, &entry.rel_path),
        CloudKind::Sftp => sftp::delete_empty_dir(profile, &entry.rel_path),
        CloudKind::S3 => s3::delete_empty_dir(profile, &entry.rel_path),
        CloudKind::WebDav | CloudKind::Nextcloud | CloudKind::Cloudreve | CloudKind::Immich => {
            Err(UNSUPPORTED.into())
        }
    }
}

/// Creates a download destination exclusively (`create_new`) and removes it on
/// drop unless [`ExclusivePart::keep`] is called. Prevents overwriting or
/// deleting a pre-existing file or symlink if creation fails.
pub(crate) struct ExclusivePart<'a> {
    path: &'a Path,
    keep: bool,
}

impl<'a> ExclusivePart<'a> {
    pub(crate) fn create(path: &'a Path) -> Result<(std::fs::File, Self), String> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        Ok((file, Self { path, keep: false }))
    }

    pub(crate) fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for ExclusivePart<'_> {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

/// Whether a server-side move inside one account exists for `kind`
/// (Immich moves photos by album links instead, see [`link_within`]).
pub fn can_move_within(kind: CloudKind) -> bool {
    !matches!(kind, CloudKind::Immich)
}

/// Moves `entry` into the folder `dest_dir` of the same account as
/// `new_name` on the server, without transferring data. Never replaces an
/// existing item. [`UNSUPPORTED`] means "copy and delete instead".
pub fn move_within(profile: &CloudProfile, entry: &RemoteEntry, dest_dir: &str, new_name: &str) -> Result<(), String> {
    if !supports(profile.kind, Op::Rename, &entry.rel_path) || !supports(profile.kind, Op::Upload, dest_dir) {
        return Err(unsupported(profile.kind));
    }
    match profile.kind {
        CloudKind::WebDav | CloudKind::Nextcloud => webdav::move_to(profile, &entry.rel_path, dest_dir, new_name),
        CloudKind::Cloudreve => cloudreve::move_to(profile, entry, dest_dir, new_name),
        CloudKind::Ftp => ftp::move_to(profile, &entry.rel_path, dest_dir, new_name),
        CloudKind::Sftp => sftp::move_to(profile, &entry.rel_path, dest_dir, new_name),
        CloudKind::S3 => s3::move_to(profile, &entry.rel_path, dest_dir, new_name),
        CloudKind::Immich => Err(unsupported(profile.kind)),
    }
}

/// Error text for an action the service cannot do at that place.
pub const UNSUPPORTED: &str = "unsupported";

fn unsupported(_kind: CloudKind) -> String {
    UNSUPPORTED.into()
}

/// True for the error of an action the service does not support there.
pub fn is_unsupported(err: &str) -> bool {
    err == UNSUPPORTED
}

/// Adds a scheme to a user-typed endpoint. Public domains default to `https://`
/// so a redirect never strips auth headers; exact `localhost`, `*.local` and
/// loopback/private IP literals default to `http://`.
pub(crate) fn with_scheme(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/');
    if raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        || raw.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        return raw.to_string();
    }
    let authority = raw.split(['/', '?', '#']).next().unwrap_or(raw);
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        // `[ipv6]` or `[ipv6]:port`
        rest.split_once(']').map_or(hostport, |(inside, tail)| {
            if tail.is_empty() || tail.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
                inside
            } else {
                hostport
            }
        })
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && !h.contains(':') && !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => h,
            _ => hostport,
        }
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if is_local_host(&host) { format!("http://{raw}") } else { format!("https://{raw}") }
}

fn is_local_v4(v4: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || (a == 100 && (64..128).contains(&b)) // 100.64.0.0/10 (CGNAT)
}

fn is_local_host(host: &str) -> bool {
    if host == "localhost" || (host.ends_with(".local") && host.len() > ".local".len()) {
        return true;
    }
    if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
        return is_local_v4(v4);
    }
    if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
        let s = v6.segments();
        let unique_local = (s[0] & 0xfe00) == 0xfc00;
        let link_local = (s[0] & 0xffc0) == 0xfe80;
        let mapped_v4 = s[..5] == [0, 0, 0, 0, 0] && s[5] == 0xffff;
        return v6.is_loopback()
            || v6.is_unspecified()
            || unique_local
            || link_local
            || (mapped_v4
                && is_local_v4(std::net::Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    s[6] as u8,
                    (s[7] >> 8) as u8,
                    s[7] as u8,
                )));
    }
    false
}

/// Percent-encodes one path segment (RFC 3986 unreserved characters kept).
pub(crate) fn pct_encode(s: &str) -> String {
    if s.bytes().all(is_unreserved) {
        return s.to_owned();
    }
    encode_bytes(s.as_bytes())
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn encode_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
    out
}

/// Parses an RFC 3339 timestamp (`2024-05-01T12:34:56.000Z`, with optional
/// fraction and `+hh:mm` offset) into unix seconds.
pub(crate) fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once(['T', 't', ' '])?;
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let (time, off) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (t, o) = rest.split_at(i);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let o = o.strip_prefix(['+', '-']).unwrap_or(o);
        let (oh, om) = o.split_once(':').unwrap_or((o, "0"));
        (t, sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60))
    } else {
        (rest, 0)
    };
    let time = time.split('.').next()?;
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t.next().unwrap_or("0").parse().ok()?;
    // Days from civil (Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60 + ss - off)
}

/// Parses an HTTP date (`Wed, 01 May 2024 12:34:56 GMT`) into unix seconds.
pub(crate) fn parse_http_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let s = s.split_once(',').map_or(s, |(_, rest)| rest).trim();
    let mut it = s.split_whitespace();
    let day: i64 = it.next()?.parse().ok()?;
    let mon = it.next()?;
    let year: i64 = it.next()?.parse().ok()?;
    let time = it.next()?;
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let prefix = mon.get(..3)?;
    let m = MONTHS.iter().position(|n| prefix.eq_ignore_ascii_case(n))? as i64 + 1;
    let iso = format!("{year:04}-{m:02}-{day:02}T{time}Z");
    parse_rfc3339(&iso)
}

/// Builds the `cloud://<profile_id>/<rel_path>` URI.
pub fn make_uri(profile_id: &str, rel_path: &str) -> String {
    let rel = rel_path.trim_matches('/');
    if rel.is_empty() {
        format!("cloud://{profile_id}/")
    } else {
        format!("cloud://{profile_id}/{rel}")
    }
}

/// Parses `cloud://<profile_id>/<rel_path>` into `(profile_id, rel_path)`.
pub fn parse_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("cloud://")?;
    match rest.split_once('/') {
        Some((id, rel)) if !id.is_empty() => Some((id, rel.trim_matches('/'))),
        None if !rest.is_empty() => Some((rest, "")),
        _ => None,
    }
}

/// Drops cached tokens and idle pooled connections for `p` (after edit or disconnect).
pub fn evict_account(p: &CloudProfile) {
    match p.kind {
        CloudKind::Immich => immich::evict(p),
        CloudKind::Cloudreve => cloudreve::evict(p),
        CloudKind::Sftp => sftp::evict(p),
        CloudKind::Ftp => ftp::evict(p),
        CloudKind::Nextcloud | CloudKind::WebDav | CloudKind::S3 => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_profile_json_defaults_to_verified_tls() {
        let j = r#"{"id":"a","name":"n","kind":"Immich","endpoint":"https://x"}"#;
        let p: CloudProfile = serde_json::from_str(j).unwrap();
        assert!(!p.insecure_tls);
    }

    #[test]
    fn profile_debug_redacts_secret() {
        let p = CloudProfile {
            id: "acc".into(),
            name: "Backup".into(),
            kind: CloudKind::WebDav,
            endpoint: "https://dav.example".into(),
            username: "bob".into(),
            secret: "s3cret-token".into(),
            root_path: "/home/bob".into(),
            insecure_tls: false,
            key_file: String::new(),
            jumps: Vec::new(),
        };
        let text = format!("{p:?}");
        assert!(!text.contains("s3cret-token"), "{text}");
        assert!(text.contains("***"), "{text}");
        // Nested profile lists go through the same Debug impl.
        let list = CloudProfiles { profiles: vec![p] };
        assert!(!format!("{list:?}").contains("s3cret-token"));
    }

    #[test]
    fn rfc3339_and_encoding() {
        assert_eq!(parse_rfc3339("1970-01-02T00:00:00Z"), Some(86400));
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56.789Z"), Some(1714566896));
        assert_eq!(parse_rfc3339("2024-05-01T14:34:56+02:00"), Some(1714566896));
        assert_eq!(parse_rfc3339("garbage"), None);
        assert_eq!(pct_encode("a b/ф"), "a%20b%2F%D1%84");
        assert_eq!(with_scheme("cloud.example.com/"), "https://cloud.example.com");
        assert_eq!(with_scheme("192.168.1.5:5212"), "http://192.168.1.5:5212");
    }

    #[test]
    fn scheme_defaults_follow_the_exact_host_not_a_prefix() {
        for local in [
            "localhost",
            "localhost:2283",
            "LOCALHOST.",
            "nas.local",
            "nas.local:8443",
            "127.0.0.1",
            "127.0.0.1:8080",
            "10.0.0.5",
            "10.0.0.5:8443",
            "172.16.1.2:5212",
            "192.168.1.50:2283",
            "169.254.1.1",
            "100.64.0.1",
            "[::1]:8443",
            "[fd00::1]",
            "[fe80::1]:8080",
        ] {
            assert_eq!(with_scheme(local), format!("http://{local}"), "{local}");
        }
        for public in [
            "cloud.example.com",
            "cloud.example.com:8443",
            "cloud.example.com:443",
            "localhost.evil.com",
            "localhost.evil.com:8443",
            "10.example.com",
            "192.168.backup.example.com",
            "127.example.com",
            "example.com/path",
            "8.8.8.8",
            "[2001:db8::1]:443",
        ] {
            assert_eq!(with_scheme(public), format!("https://{public}"), "{public}");
        }
        assert_eq!(with_scheme("HTTP://nas.local/"), "HTTP://nas.local");
    }

    #[test]
    fn only_a_missing_folder_reads_as_missing() {
        assert!(looks_missing("WebDAV PROPFIND error: http status: 404"));
        assert!(looks_missing("FTP LIST error: 550 No such file or directory"));
        assert!(!looks_missing("WebDAV PROPFIND error: http status: 401"));
        assert!(!looks_missing("FTP connect host:21: connection timed out"));
        assert!(!looks_missing("Immich 500"));
    }

    #[test]
    fn http_dates_and_rel_split() {
        assert_eq!(parse_http_date("Wed, 01 May 2024 12:34:56 GMT"), Some(1714566896));
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("1 май 2024 12:00:00 GMT"), None);
        assert_eq!(parse_http_date("nonsense"), None);
        assert_eq!(split_rel("a/b/c.txt"), ("a/b", "c.txt"));
        assert_eq!(split_rel("/c.txt/"), ("", "c.txt"));
        assert_eq!(split_rel(""), ("", ""));
    }

    #[test]
    fn plain_services_allow_everything_immich_is_selective() {
        for op in [Op::Upload, Op::Mkdir, Op::Delete, Op::Rename] {
            assert!(supports(CloudKind::Nextcloud, op, "a/b"));
            assert!(supports(CloudKind::Ftp, op, ""));
        }
        assert!(!supports(CloudKind::Immich, Op::Upload, ""));
        assert!(supports(CloudKind::Immich, Op::Upload, "Albums/Trip"));
        assert!(supports(CloudKind::Immich, Op::Mkdir, "Albums"));
        assert!(!supports(CloudKind::Immich, Op::Mkdir, "Albums/Trip"));
        assert!(!supports(CloudKind::Immich, Op::Rename, "Albums/Trip/a.jpg"));
        assert!(supports(CloudKind::Immich, Op::Rename, "Albums/Trip"));
        assert!(supports(CloudKind::Immich, Op::Delete, "Recent/a.jpg"));
        assert!(!supports(CloudKind::Immich, Op::Delete, "Albums"));
    }

    struct Counting(std::cell::Cell<u64>, bool);
    impl Progress for Counting {
        fn bytes(&self, n: u64) {
            self.0.set(self.0.get() + n);
        }
        fn cancelled(&self) -> bool {
            self.1
        }
    }

    #[test]
    fn copy_reports_bytes_and_stops_on_cancel() {
        let data = vec![7u8; 600_000];
        let (p, mut out) = (Counting(Default::default(), false), Vec::new());
        assert_eq!(copy_with(&mut &data[..], &mut out, &p), Ok(600_000));
        assert_eq!((out.len(), p.0.get()), (600_000, 600_000));
        let c = Counting(Default::default(), true);
        assert_eq!(copy_with(&mut &data[..], &mut Vec::new(), &c), Err(CANCELLED.to_string()));
        let mut r = ProgressReader::new(&data[..], &c);
        assert!(std::io::Read::read(&mut r, &mut [0u8; 8]).is_err());

        struct Limited(u64);
        impl Progress for Limited {
            fn max_bytes(&self) -> Option<u64> {
                Some(self.0)
            }
        }
        let data = [1u8; 100];
        assert_eq!(copy_with(&mut &data[..], &mut Vec::new(), &Limited(100)), Ok(100));
        assert_eq!(copy_with(&mut &data[..], &mut Vec::new(), &Limited(99)), Err(TOO_LARGE.to_string()));
        // A huge body is abandoned right after limit + 1 bytes are read.
        struct Count<'a>(&'a [u8], usize);
        impl std::io::Read for Count<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let cap = buf.len().min(4096);
                let n = self.0.read(&mut buf[..cap])?;
                self.1 += n;
                Ok(n)
            }
        }
        let huge = vec![2u8; 100_000];
        let mut c = Count(&huge, 0);
        assert_eq!(copy_with(&mut c, &mut Vec::new(), &Limited(10)), Err(TOO_LARGE.to_string()));
        assert_eq!(c.1, 11);
    }

    #[test]
    fn cloud_uri_roundtrip() {
        let u = make_uri("immich-home", "Albums/Trip 2026");
        assert_eq!(u, "cloud://immich-home/Albums/Trip 2026");
        assert_eq!(parse_uri(&u), Some(("immich-home", "Albums/Trip 2026")));
        assert_eq!(parse_uri("cloud://nc/"), Some(("nc", "")));
    }

    #[test]
    fn uri_and_scheme_edge_cases() {
        assert_eq!(make_uri("p", ""), "cloud://p/");
        assert_eq!(make_uri("p", "///"), "cloud://p/");
        assert_eq!(make_uri("p", "/a//b/"), "cloud://p/a//b");
        assert_eq!(parse_uri("cloud://p/a//b"), Some(("p", "a//b")));
        assert_eq!(parse_uri("cloud://p"), Some(("p", "")));
        assert_eq!(parse_uri("cloud://p///a//"), Some(("p", "a")));
        assert_eq!(parse_uri("cloud://"), None);
        assert_eq!(parse_uri("cloud:///a"), None);
        assert_eq!(parse_uri("http://p/a"), None);
        assert_eq!(parse_uri("cloud://p/a?x=1"), Some(("p", "a?x=1")));

        assert_eq!(pct_encode(""), "");
        assert_eq!(pct_encode("A-z_~.!"), "A-z_~.%21");
        assert_eq!(pct_encode("é"), "%C3%A9");
        assert_eq!(with_scheme("  https://Example.com/// "), "https://Example.com");
        assert_eq!(with_scheme("user@10.0.0.1:80"), "http://user@10.0.0.1:80");
        assert_eq!(with_scheme("nas.local."), "http://nas.local.");
        assert_eq!(with_scheme("  cloud.example.com  "), "https://cloud.example.com");
    }

    #[test]
    fn rfc3339_http_date_and_split_edges() {
        assert_eq!(parse_rfc3339("2024-05-01t12:34:56z"), Some(1714566896));
        assert_eq!(parse_rfc3339("2024-05-01 12:34:56"), Some(1714566896));
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56+02:00"), Some(1714559696));
        assert_eq!(parse_rfc3339("2024-05-01T12:34:56-01:30"), Some(1714572296));
        assert_eq!(parse_rfc3339("2024-05-01T12:34"), Some(1714566840));
        for bad in ["", "2024-05-01", "2024-05-01T", "2024-13-01T00:00:00Z", "2024-05-32T00:00:00Z", "garbage"] {
            assert_eq!(parse_rfc3339(bad), None, "{bad:?}");
        }
        assert_eq!(parse_http_date("Wed, 01 May 2024 12:34:56 GMT"), Some(1714566896));
        assert_eq!(parse_http_date("01 may 2024 12:34:56 GMT"), Some(1714566896));
        assert_eq!(parse_http_date("wed, 01 May 2024 12:34:56 +0000"), Some(1714566896));
        for bad in ["", ",", "01 May 2024", "01 Foo 2024 12:34:56 GMT", "01 May 2024 notatime GMT"] {
            assert_eq!(parse_http_date(bad), None, "{bad:?}");
        }
        assert_eq!(split_rel("///"), ("", ""));
        assert_eq!(split_rel("/a/b/"), ("a", "b"));
        assert_eq!(split_rel("a//b"), ("a/", "b"));
        assert!(looks_missing("404 NOT FOUND") && looks_missing("no such file"));
        assert!(!looks_missing("WebDAV connect http://host:4040/dav failed"));
        assert!(!looks_missing("WebDAV connect http://host:404/dav failed"));
        assert!(!looks_missing("cannot open report_550.txt"));
        assert!(!looks_missing("status 5501"));
        assert!(!looks_missing(""));
        assert!(is_unsupported(UNSUPPORTED) && !is_unsupported("other"));
        assert!(can_prune_empty_dir(CloudKind::Ftp) && can_prune_empty_dir(CloudKind::Sftp) && can_prune_empty_dir(CloudKind::S3));
        assert!(!can_prune_empty_dir(CloudKind::WebDav) && !can_prune_empty_dir(CloudKind::Immich));
        assert!(!can_move_within(CloudKind::Immich) && can_move_within(CloudKind::WebDav));
    }
}
