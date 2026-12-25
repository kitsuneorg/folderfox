//! ISO 9660 and UDF disc image browsing & extraction via `hadris-iso` / `hadris-udf`.
//!
//! UDF (1.02–2.01) is tried first so bridge discs (Windows installers, DVDs) show
//! their full Unicode tree; plain/Joliet/Rock Ridge ISO 9660 is used as fallback.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hadris_fs::sync::FileSystem;
use hadris_fs::{DirCursor, FileType, MountOptions, NodeId, OpenMode};
use hadris_io::StdIo;
use hadris_iso::sync::IsoFs;
use hadris_storage::sync::StreamDevice;
use hadris_storage::{BlockSize, ReadOnly};
use hadris_udf::sync::UdfFs;

use crate::volume::{ReadSeek, open_source};
use crate::{ArchiveError, ArchiveItem, NoObserver, Observer, safe_rel};

const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 1_500_000;

type Device = StreamDevice<ReadOnly<StdIo<Box<dyn ReadSeek>>>>;

struct Node {
    path: String,
    id: NodeId,
    is_dir: bool,
    size: u64,
    mtime: Option<SystemTime>,
}

fn device(path: &Path) -> Result<Device, ArchiveError> {
    let src = open_source(path).map_err(|e| ArchiveError::Other(format!("Не удалось открыть ISO: {e}")))?;
    StreamDevice::new(ReadOnly::new(StdIo::new(src)), BlockSize::new(2048).unwrap())
        .map_err(|e| ArchiveError::Other(format!("Ошибка чтения ISO: {e:?}")))
}

fn walk<F: FileSystem>(fs: &mut F, obs: &dyn Observer) -> Result<Vec<Node>, ArchiveError> {
    let mut out = Vec::new();
    let mut stack: Vec<(NodeId, String, usize)> = vec![(fs.root(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        if depth >= MAX_DEPTH {
            return Err(ArchiveError::Other("Слишком глубокое дерево каталогов ISO".into()));
        }
        let mut children = Vec::new();
        let mut cursor = DirCursor::START;
        while let Some(e) = fs
            .readdir(dir, cursor)
            .map_err(|e| ArchiveError::Other(format!("Ошибка ISO: {e}")))?
        {
            if obs.cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            cursor = e.next_cursor();
            let name = String::from_utf8_lossy(e.name().as_bytes()).into_owned();
            if name == "." || name == ".." || name.is_empty() {
                continue;
            }
            let meta = e.metadata();
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let mtime = meta.modified().map(|d| {
                let s = d.unix_seconds();
                if s >= 0 {
                    UNIX_EPOCH + Duration::from_secs(s as u64)
                } else {
                    UNIX_EPOCH - Duration::from_secs(s.unsigned_abs())
                }
            });
            match meta.file_type() {
                FileType::Dir => children.push(Node { path, id: e.node(), is_dir: true, size: 0, mtime }),
                FileType::File => children.push(Node { path, id: e.node(), is_dir: false, size: meta.len(), mtime }),
                _ => {}
            }
            if out.len() + children.len() > MAX_ENTRIES {
                return Err(ArchiveError::Other("Слишком много записей в ISO".into()));
            }
        }
        let mut dirs = Vec::new();
        for c in children {
            if c.is_dir {
                dirs.push((c.id, c.path.clone(), depth + 1));
            }
            out.push(c);
        }
        stack.extend(dirs.into_iter().rev());
    }
    Ok(out)
}

fn to_items(nodes: Vec<Node>) -> Vec<ArchiveItem> {
    nodes
        .into_iter()
        .map(|n| ArchiveItem {
            path: n.path,
            is_dir: n.is_dir,
            size: n.size,
            compressed_size: None,
            modified: n.mtime,
            encrypted: false,
        })
        .collect()
}

pub fn list(path: &Path) -> Result<Vec<ArchiveItem>, ArchiveError> {
    if let Ok(dev) = device(path)
        && let Ok(mut udf) = UdfFs::mount(dev, MountOptions::new())
    {
        return Ok(to_items(walk(&mut udf, &NoObserver)?));
    }
    let dev = device(path)?;
    let mut iso = IsoFs::mount(dev, MountOptions::new())
        .map_err(|e| ArchiveError::Other(format!("Не удалось смонтировать ISO: {e}")))?;
    Ok(to_items(walk(&mut iso, &NoObserver)?))
}

/// Extracts all entries matching `inner` (empty = everything; file or folder prefix) into `dest`.
pub fn extract(path: &Path, inner: &str, dest: &Path, obs: &dyn Observer) -> Result<PathBuf, ArchiveError> {
    extract_limited(path, inner, dest, 50u64 * 1024 * 1024 * 1024, obs)
}

/// Extracts entries matching `inner` into `dest`, aborting if total written bytes exceed `limit`.
pub fn extract_limited(
    path: &Path,
    inner: &str,
    dest: &Path,
    limit: u64,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    let motw = crate::read_motw(path);
    if let Ok(dev) = device(path)
        && let Ok(mut udf) = UdfFs::mount(dev, MountOptions::new())
    {
        return extract_fs(&mut udf, inner, dest, limit, motw.as_deref(), obs);
    }
    let dev = device(path)?;
    let mut iso = IsoFs::mount(dev, MountOptions::new())
        .map_err(|e| ArchiveError::Other(format!("Не удалось смонтировать ISO: {e}")))?;
    extract_fs(&mut iso, inner, dest, limit, motw.as_deref(), obs)
}

fn extract_fs<F: FileSystem>(
    fs: &mut F,
    inner: &str,
    dest: &Path,
    limit: u64,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
) -> Result<PathBuf, ArchiveError> {
    let nodes = walk(fs, obs)?;
    let inner = inner.trim_matches('/');
    let prefix = if inner.is_empty() {
        String::new()
    } else {
        format!("{inner}/")
    };
    let mut first_out: Option<PathBuf> = None;
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;

    for n in &nodes {
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let rel_str = if inner.is_empty() {
            n.path.as_str()
        } else if n.path == inner {
            n.path.rsplit('/').next().unwrap_or(&n.path)
        } else if let Some(rest) = n.path.strip_prefix(&prefix) {
            let root_name = inner.rsplit('/').next().unwrap_or(inner);
            let combined = format!("{root_name}/{rest}");
            let Some(rel) = safe_rel(&combined) else { continue };
            let target = dest.join(rel);
            written = write_node(fs, n, dest, &target, &mut buf, written, limit, motw, obs)?;
            if first_out.is_none() {
                first_out = Some(dest.join(root_name));
            }
            continue;
        } else {
            continue;
        };

        let Some(rel) = safe_rel(rel_str) else { continue };
        let target = dest.join(rel);
        written = write_node(fs, n, dest, &target, &mut buf, written, limit, motw, obs)?;
        if first_out.is_none() {
            first_out = Some(target);
        }
    }
    first_out.ok_or_else(|| ArchiveError::Other(format!("Запись не найдена в ISO: {inner}")))
}

#[allow(clippy::too_many_arguments)]
fn write_node<F: FileSystem>(
    fs: &mut F,
    n: &Node,
    root: &Path,
    target: &Path,
    buf: &mut [u8],
    written: u64,
    limit: u64,
    motw: Option<&[u8]>,
    obs: &dyn Observer,
) -> Result<u64, ArchiveError> {
    if obs.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    if n.is_dir {
        crate::create_dir_all_no_symlink(root, target)?;
        return Ok(written);
    }
    if let Some(parent) = target.parent() {
        crate::create_dir_all_no_symlink(root, parent)?;
    }
    fs.open(n.id, OpenMode::Read)
        .map_err(|e| ArchiveError::Other(format!("Ошибка открытия файла ISO: {e}")))?;
    let mut created: Option<PathBuf> = None;
    let mut total = written;
    let res = (|| -> Result<(), ArchiveError> {
        let (mut f, actual) = crate::create_new_unique(target)?;
        created = Some(actual);
        obs.begin_file(&n.path);
        let mut off = 0u64;
        while off < n.size {
            if obs.cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            let k = fs
                .read(n.id, off, buf)
                .map_err(|e| ArchiveError::Other(format!("Ошибка чтения ISO: {e}")))?;
            if k == 0 {
                break;
            }
            total = total.saturating_add(k as u64);
            if total > limit {
                return Err(ArchiveError::LimitExceeded("распакованный файл больше допустимого".into()));
            }
            f.write_all(&buf[..k])?;
            obs.bytes(k as u64);
            off += k as u64;
        }
        if obs.cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        if let Some(t) = n.mtime {
            let _ = f.set_modified(t);
        }
        Ok(())
    })();
    let _ = fs.close(n.id);
    if res.is_err() {
        // Do not leave a truncated file behind.
        if let Some(partial) = created.as_ref() {
            let _ = std::fs::remove_file(partial);
        }
    }
    if res.is_ok()
        && let (Some(data), Some(path)) = (motw, created.as_ref())
    {
        crate::write_motw(path, data);
    }
    res?;
    obs.file_done();
    Ok(total)
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    fn put_both32(buf: &mut [u8], off: usize, value: u32) {
        buf[off..off + 4].copy_from_slice(&value.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&value.to_be_bytes());
    }

    fn put_both16(buf: &mut [u8], off: usize, value: u16) {
        buf[off..off + 2].copy_from_slice(&value.to_le_bytes());
        buf[off + 2..off + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn dir_record(id: &[u8], extent: u32, len: u32, is_dir: bool) -> Vec<u8> {
        let mut rec = vec![0u8; 33 + id.len() + usize::from(id.len().is_multiple_of(2))];
        rec[0] = rec.len() as u8;
        put_both32(&mut rec, 2, extent);
        put_both32(&mut rec, 10, len);
        rec[18] = 124;
        rec[19] = 1;
        rec[20] = 1;
        rec[25] = u8::from(is_dir) * 2;
        put_both16(&mut rec, 28, 1);
        rec[32] = id.len() as u8;
        rec[33..33 + id.len()].copy_from_slice(id);
        rec
    }

    /// A minimal ISO 9660 image with one file in the root directory.
    fn make_iso(path: &Path, name: &str, data: &[u8]) {
        let blocks = 21 + data.len().div_ceil(2048).max(1);
        let mut img = vec![0u8; blocks * 2048];
        // Primary Volume Descriptor at sector 16.
        let pvd = &mut img[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        pvd[8..40].fill(b' ');
        pvd[40..46].copy_from_slice(b"TEST  ");
        pvd[48..72].fill(b' ');
        put_both32(pvd, 80, blocks as u32);
        put_both16(pvd, 120, 1);
        put_both16(pvd, 124, 1);
        put_both16(pvd, 128, 2048);
        put_both32(pvd, 132, 10);
        pvd[140..144].copy_from_slice(&19u32.to_le_bytes());
        pvd[148..152].copy_from_slice(&20u32.to_be_bytes());
        let root = dir_record(&[0], 18, 2048, true);
        pvd[156..156 + root.len()].copy_from_slice(&root);
        pvd[190..318].fill(b' ');
        pvd[318..446].fill(b' ');
        pvd[446..574].fill(b' ');
        pvd[574..702].fill(b' ');
        pvd[702..739].fill(b' ');
        pvd[739..776].fill(b' ');
        pvd[776..813].fill(b' ');
        pvd[881] = 1;
        // Volume Descriptor Set Terminator at sector 17.
        let term = &mut img[17 * 2048..18 * 2048];
        term[0] = 255;
        term[1..6].copy_from_slice(b"CD001");
        term[6] = 1;
        // Root directory at sector 18.
        let mut dir = Vec::new();
        dir.extend(dir_record(&[0], 18, 2048, true));
        dir.extend(dir_record(&[1], 18, 2048, true));
        dir.extend(dir_record(name.as_bytes(), 21, data.len() as u32, false));
        img[18 * 2048..18 * 2048 + dir.len()].copy_from_slice(&dir);
        // Path tables at sectors 19 (little-endian) and 20 (big-endian).
        let lpt = &mut img[19 * 2048..20 * 2048];
        lpt[0] = 1;
        lpt[2..6].copy_from_slice(&18u32.to_le_bytes());
        lpt[6..8].copy_from_slice(&1u16.to_le_bytes());
        let mpt = &mut img[20 * 2048..21 * 2048];
        mpt[0] = 1;
        mpt[2..6].copy_from_slice(&18u32.to_be_bytes());
        mpt[6..8].copy_from_slice(&1u16.to_be_bytes());
        img[21 * 2048..21 * 2048 + data.len()].copy_from_slice(data);
        std::fs::write(path, img).unwrap();
    }

    struct CountingObserver {
        bytes: AtomicU64,
        files: AtomicUsize,
        cancelled: AtomicBool,
        cancel_at: Option<u64>,
    }

    impl Observer for CountingObserver {
        fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Relaxed)
        }
        fn bytes(&self, n: u64) {
            let total = self.bytes.fetch_add(n, Ordering::Relaxed) + n;
            if self.cancel_at.is_some_and(|at| total >= at) {
                self.cancelled.store(true, Ordering::Relaxed);
            }
        }
        fn file_done(&self) {
            self.files.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn observer(cancel_at: Option<u64>) -> CountingObserver {
        CountingObserver {
            bytes: AtomicU64::new(0),
            files: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
            cancel_at,
        }
    }

    #[test]
    fn extracts_with_progress_and_cancels_mid_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![b'x'; 600_000];
        let iso = dir.path().join("test.iso");
        make_iso(&iso, "BIG.BIN;1", &data);
        let items = list(&iso).unwrap();
        assert_eq!(items.len(), 1, "{items:?}");
        let name = items[0].path.clone();
        assert_eq!(items[0].size, data.len() as u64);

        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let obs = observer(Some(262_144));
        let err = extract_limited(&iso, "", &out, u64::MAX, &obs).unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        assert!(obs.bytes.load(Ordering::Relaxed) >= 262_144);
        assert_eq!(obs.files.load(Ordering::Relaxed), 0);
        assert!(!out.join(&name).exists(), "partial file must be removed");

        let obs = observer(None);
        let got = extract_limited(&iso, "", &out, u64::MAX, &obs).unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), data);
        assert_eq!(obs.bytes.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(obs.files.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn extraction_obeys_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![b'y'; 4096];
        let iso = dir.path().join("small.iso");
        make_iso(&iso, "SMALL.BIN", &data);
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let err = extract_limited(&iso, "", &out, 1024, &NoObserver).unwrap_err();
        assert!(matches!(err, ArchiveError::LimitExceeded(_)), "{err}");
        assert!(!out.join("SMALL.BIN").exists());
    }
}
