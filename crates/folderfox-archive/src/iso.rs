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
use crate::{ArchiveItem, safe_rel};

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

fn device(path: &Path) -> Result<Device, String> {
    let src = open_source(path).map_err(|e| format!("Не удалось открыть ISO: {e}"))?;
    StreamDevice::new(ReadOnly::new(StdIo::new(src)), BlockSize::new(2048).unwrap())
        .map_err(|e| format!("Ошибка чтения ISO: {e:?}"))
}

fn walk<F: FileSystem>(fs: &mut F) -> Result<Vec<Node>, String> {
    let mut out = Vec::new();
    let mut stack: Vec<(NodeId, String, usize)> = vec![(fs.root(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth >= MAX_DEPTH {
            return Err("Слишком глубокое дерево каталогов ISO".into());
        }
        let mut children = Vec::new();
        let mut cursor = DirCursor::START;
        while let Some(e) = fs.readdir(dir, cursor).map_err(|e| format!("Ошибка ISO: {e}"))? {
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
                return Err("Слишком много записей в ISO".into());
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
            modified: n.mtime,
            encrypted: false,
        })
        .collect()
}

pub fn list(path: &Path) -> Result<Vec<ArchiveItem>, String> {
    if let Ok(dev) = device(path)
        && let Ok(mut udf) = UdfFs::mount(dev, MountOptions::new())
    {
        return Ok(to_items(walk(&mut udf)?));
    }
    let dev = device(path)?;
    let mut iso = IsoFs::mount(dev, MountOptions::new())
        .map_err(|e| format!("Не удалось смонтировать ISO: {e}"))?;
    Ok(to_items(walk(&mut iso)?))
}

/// Extracts all entries matching `inner` (empty = everything; file or folder prefix) into `dest`.
pub fn extract(path: &Path, inner: &str, dest: &Path) -> Result<PathBuf, String> {
    extract_limited(path, inner, dest, 50u64 * 1024 * 1024 * 1024)
}

/// Extracts entries matching `inner` into `dest`, aborting if total written bytes exceed `limit`.
pub fn extract_limited(path: &Path, inner: &str, dest: &Path, limit: u64) -> Result<PathBuf, String> {
    let motw = crate::read_motw(path);
    if let Ok(dev) = device(path)
        && let Ok(mut udf) = UdfFs::mount(dev, MountOptions::new())
    {
        return extract_fs(&mut udf, inner, dest, limit, motw.as_deref());
    }
    let dev = device(path)?;
    let mut iso = IsoFs::mount(dev, MountOptions::new())
        .map_err(|e| format!("Не удалось смонтировать ISO: {e}"))?;
    extract_fs(&mut iso, inner, dest, limit, motw.as_deref())
}

fn extract_fs<F: FileSystem>(
    fs: &mut F,
    inner: &str,
    dest: &Path,
    limit: u64,
    motw: Option<&[u8]>,
) -> Result<PathBuf, String> {
    let nodes = walk(fs)?;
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
        let rel_str = if inner.is_empty() {
            n.path.as_str()
        } else if n.path == inner {
            n.path.rsplit('/').next().unwrap_or(&n.path)
        } else if let Some(rest) = n.path.strip_prefix(&prefix) {
            let root_name = inner.rsplit('/').next().unwrap_or(inner);
            let combined = format!("{root_name}/{rest}");
            let Some(rel) = safe_rel(&combined) else { continue };
            let target = dest.join(rel);
            written = write_node(fs, n, dest, &target, &mut buf, written, limit, motw)?;
            if first_out.is_none() {
                first_out = Some(dest.join(root_name));
            }
            continue;
        } else {
            continue;
        };

        let Some(rel) = safe_rel(rel_str) else { continue };
        let target = dest.join(rel);
        written = write_node(fs, n, dest, &target, &mut buf, written, limit, motw)?;
        if first_out.is_none() {
            first_out = Some(target);
        }
    }
    first_out.ok_or_else(|| format!("Запись не найдена в ISO: {inner}"))
}

fn write_node<F: FileSystem>(
    fs: &mut F,
    n: &Node,
    root: &Path,
    target: &Path,
    buf: &mut [u8],
    written: u64,
    limit: u64,
    motw: Option<&[u8]>,
) -> Result<u64, String> {
    if n.is_dir {
        crate::create_dir_all_no_symlink(root, target).map_err(|e| e.to_string())?;
        return Ok(written);
    }
    if let Some(parent) = target.parent() {
        crate::create_dir_all_no_symlink(root, parent).map_err(|e| e.to_string())?;
    }
    fs.open(n.id, OpenMode::Read)
        .map_err(|e| format!("Ошибка открытия файла ISO: {e}"))?;
    let mut created: Option<PathBuf> = None;
    let mut total = written;
    let res = (|| -> Result<(), String> {
        let (mut f, actual) = crate::create_new_unique(target).map_err(|e| e.to_string())?;
        created = Some(actual);
        let mut off = 0u64;
        while off < n.size {
            let k = fs
                .read(n.id, off, buf)
                .map_err(|e| format!("Ошибка чтения ISO: {e}"))?;
            if k == 0 {
                break;
            }
            total = total.saturating_add(k as u64);
            if total > limit {
                return Err("распакованный файл больше допустимого".into());
            }
            f.write_all(&buf[..k]).map_err(|e| e.to_string())?;
            off += k as u64;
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
    res.map(|()| total)
}
