//! Pure-Rust persistent vector store (`index.bin`) and fast cosine similarity search.
//!
//! File layout:
//! - Magic: `b"FFSEM01\0"` (8 bytes)
//! - Dim: `u32` LE
//! - Metadata JSON length: `u32` LE
//! - Metadata JSON bytes (`MetaFile`)
//! - Flat little-endian `f32` vector slab (`chunks.len() * dim * 4` bytes)

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use folderfox_plugin::SearchHit;
use serde::{Deserialize, Serialize};

use crate::models::{MODEL_REVISION, VECTOR_DIM};

const MAGIC: &[u8; 8] = b"FFSEM01\0";
const HEADER_BYTES: u64 = 16;
const MAX_META_BYTES: u64 = 128 * 1024 * 1024;
static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_secs: u64,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChunkMeta {
    pub file_idx: usize,
    pub snippet: String,
    pub location: String,
}

#[derive(Serialize, Deserialize)]
struct MetaHeader {
    model_revision: String,
    files: Vec<IndexedFile>,
    chunks: Vec<ChunkMeta>,
}

pub struct VectorStore {
    dim: usize,
    files: Vec<IndexedFile>,
    path_to_idx: HashMap<PathBuf, usize>,
    chunks: Vec<ChunkMeta>,
    /// Flat array of L2-normalized vectors: `chunks.len() * dim`.
    vectors: Vec<f32>,
}

impl VectorStore {
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            files: Vec::new(),
            path_to_idx: HashMap::new(),
            chunks: Vec::new(),
            vectors: Vec::new(),
        }
    }

    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_else(|_| Self::new(VECTOR_DIM))
    }

    pub fn try_load(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let file_len = file.metadata().map_err(|e| e.to_string())?.len();
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(|e| e.to_string())?;
        if &magic != MAGIC {
            return Err("bad magic".into());
        }
        let mut u32_buf = [0u8; 4];
        r.read_exact(&mut u32_buf).map_err(|e| e.to_string())?;
        let dim = u32::from_le_bytes(u32_buf) as usize;
        if dim == 0 || dim > 4096 {
            return Err("bad vector dimension".into());
        }
        r.read_exact(&mut u32_buf).map_err(|e| e.to_string())?;
        let meta_len = u64::from(u32::from_le_bytes(u32_buf));
        if meta_len > MAX_META_BYTES {
            return Err("metadata too large".into());
        }
        let meta_end = HEADER_BYTES.checked_add(meta_len).ok_or("metadata length overflow")?;
        if meta_end > file_len {
            return Err("metadata length exceeds file size".into());
        }
        let meta_len = usize::try_from(meta_len).map_err(|_| "metadata too large")?;
        let mut meta_bytes = vec![0u8; meta_len];
        r.read_exact(&mut meta_bytes).map_err(|e| e.to_string())?;
        let header: MetaHeader = serde_json::from_slice(&meta_bytes).map_err(|e| e.to_string())?;
        if header.model_revision != MODEL_REVISION {
            return Err("model revision mismatch".into());
        }
        let remaining = file_len.checked_sub(meta_end).ok_or("bad file size")?;
        let count = header.chunks.len().checked_mul(dim).ok_or("vector count overflow")?;
        let byte_len = count.checked_mul(4).ok_or("vector size overflow")?;
        if byte_len as u64 != remaining {
            return Err("vector data length does not match file size".into());
        }
        for (i, ch) in header.chunks.iter().enumerate() {
            if ch.file_idx >= header.files.len() {
                return Err(format!("chunk {i} references missing file {}", ch.file_idx));
            }
        }
        let mut raw = vec![0u8; byte_len];
        r.read_exact(&mut raw).map_err(|e| e.to_string())?;
        let vectors: Vec<f32> = raw
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();

        let mut path_to_idx = HashMap::with_capacity(header.files.len());
        for (idx, f) in header.files.iter().enumerate() {
            path_to_idx.insert(f.path.clone(), idx);
        }
        Ok(Self {
            dim,
            files: header.files,
            path_to_idx,
            chunks: header.chunks,
            vectors,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("index.bin");
        let tmp = path.with_file_name(format!(
            ".{name}.{}.{}.tmp",
            std::process::id(),
            SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| -> Result<(), String> {
            let file = File::create(&tmp).map_err(|e| e.to_string())?;
            let mut w = BufWriter::new(file);

            let header = MetaHeader {
                model_revision: MODEL_REVISION.to_string(),
                files: self.files.clone(),
                chunks: self.chunks.clone(),
            };
            let meta_bytes = serde_json::to_vec(&header).map_err(|e| e.to_string())?;
            w.write_all(MAGIC).map_err(|e| e.to_string())?;
            w.write_all(&(self.dim as u32).to_le_bytes()).map_err(|e| e.to_string())?;
            w.write_all(&(meta_bytes.len() as u32).to_le_bytes()).map_err(|e| e.to_string())?;
            w.write_all(&meta_bytes).map_err(|e| e.to_string())?;
            for &v in &self.vectors {
                w.write_all(&v.to_le_bytes()).map_err(|e| e.to_string())?;
            }
            w.flush().map_err(|e| e.to_string())?;
            drop(w);
            replace_file(&tmp, path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.path_to_idx.clear();
        self.chunks.clear();
        self.vectors.clear();
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Returns `true` if `path` is not indexed yet or its `(size, mtime_secs)` changed.
    pub fn needs_index(&self, path: &Path, size: u64, mtime_secs: u64) -> bool {
        match self.path_to_idx.get(path) {
            Some(&idx) => {
                let f = &self.files[idx];
                f.size != size || f.mtime_secs != mtime_secs
            }
            None => true,
        }
    }

    /// Replaces all chunks for `file` with `new_chunks`.
    /// An empty list keeps the file's `(size, mtime)` record (so it is not
    /// re-indexed forever) but drops any stale chunks it had before.
    pub fn upsert_file(&mut self, file: IndexedFile, new_chunks: Vec<(String, String, Vec<f32>)>) {
        let file_idx = if let Some(&existing) = self.path_to_idx.get(&file.path) {
            self.remove_chunks_for(existing);
            self.files[existing] = file;
            existing
        } else {
            let idx = self.files.len();
            self.path_to_idx.insert(file.path.clone(), idx);
            self.files.push(file);
            idx
        };

        for (snippet, location, vec) in new_chunks {
            if vec.len() != self.dim {
                continue;
            }
            self.chunks.push(ChunkMeta { file_idx, snippet, location });
            self.vectors.extend_from_slice(&vec);
        }
    }

    fn remove_chunks_for(&mut self, target_file: usize) {
        let mut keep_chunks = Vec::with_capacity(self.chunks.len());
        let mut keep_vecs = Vec::with_capacity(self.vectors.len());
        for (i, ch) in self.chunks.iter().enumerate() {
            if ch.file_idx != target_file {
                keep_chunks.push(ch.clone());
                let base = i * self.dim;
                keep_vecs.extend_from_slice(&self.vectors[base..base + self.dim]);
            }
        }
        self.chunks = keep_chunks;
        self.vectors = keep_vecs;
    }

    /// Removes indexed files under `root` that no longer exist on disk.
    pub fn prune_missing_under(&mut self, root: &Path) {
        let mut removed = false;
        let mut new_files = Vec::with_capacity(self.files.len());
        let mut remap: Vec<Option<usize>> = vec![None; self.files.len()];
        for (old_idx, f) in self.files.iter().enumerate() {
            if f.path.starts_with(root) && !f.path.exists() {
                removed = true;
            } else {
                remap[old_idx] = Some(new_files.len());
                new_files.push(f.clone());
            }
        }
        if !removed {
            return;
        }
        let mut new_chunks = Vec::with_capacity(self.chunks.len());
        let mut new_vecs = Vec::with_capacity(self.vectors.len());
        for (i, ch) in self.chunks.iter().enumerate() {
            if let Some(new_idx) = remap[ch.file_idx] {
                new_chunks.push(ChunkMeta {
                    file_idx: new_idx,
                    snippet: ch.snippet.clone(),
                    location: ch.location.clone(),
                });
                let base = i * self.dim;
                new_vecs.extend_from_slice(&self.vectors[base..base + self.dim]);
            }
        }
        self.files = new_files;
        self.path_to_idx.clear();
        for (idx, f) in self.files.iter().enumerate() {
            self.path_to_idx.insert(f.path.clone(), idx);
        }
        self.chunks = new_chunks;
        self.vectors = new_vecs;
    }

    /// Searches L2-normalized vectors by cosine similarity, deduplicating by file.
    pub fn search(&self, query: &[f32], root: Option<&Path>, limit: usize) -> Vec<SearchHit> {
        if query.len() != self.dim || self.chunks.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut best_by_file: HashMap<usize, (f32, usize)> = HashMap::new();
        for (chunk_idx, ch) in self.chunks.iter().enumerate() {
            let file = &self.files[ch.file_idx];
            if let Some(r) = root {
                if !file.path.starts_with(r) {
                    continue;
                }
            }
            let base = chunk_idx * self.dim;
            let score = dot(&self.vectors[base..base + self.dim], query);
            match best_by_file.get_mut(&ch.file_idx) {
                Some(entry) if score > entry.0 => *entry = (score, chunk_idx),
                None => {
                    best_by_file.insert(ch.file_idx, (score, chunk_idx));
                }
                _ => {}
            }
        }
        let mut ranked: Vec<(f32, usize, usize)> = best_by_file
            .into_iter()
            .map(|(file_idx, (score, chunk_idx))| (score, file_idx, chunk_idx))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        ranked.truncate(limit);
        ranked
            .into_iter()
            .map(|(score, file_idx, chunk_idx)| {
                let file = &self.files[file_idx];
                let ch = &self.chunks[chunk_idx];
                SearchHit {
                    path: file.path.clone(),
                    score: score.clamp(0.0, 1.0),
                    kind: file.kind.clone(),
                    snippet: ch.snippet.clone(),
                    location: ch.location.clone(),
                }
            })
            .collect()
    }
}

#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        sum += x * y;
    }
    sum
}

/// Replaces `path` with `tmp` without ever removing the old file first.
fn replace_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ReplaceFileW(
                replaced: *const u16,
                replacement: *const u16,
                backup: *const u16,
                flags: u32,
                exclude: *mut std::ffi::c_void,
                reserved: *mut std::ffi::c_void,
            ) -> i32;
        }
        let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let (dst, src) = (wide(path), wide(tmp));
        if unsafe {
            ReplaceFileW(dst.as_ptr(), src.as_ptr(), std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut())
        } != 0
        {
            return Ok(());
        }
        if !path.exists() {
            return fs::rename(tmp, path);
        }
        // Safe fallback: keep the old file until the new one is in place.
        let backup = path.with_extension(format!(
            "bin.old-{}-{}",
            std::process::id(),
            SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::rename(path, &backup)?;
        match fs::rename(tmp, path) {
            Ok(()) => {
                let _ = fs::remove_file(&backup);
                Ok(())
            }
            Err(e) => {
                let _ = fs::rename(&backup, path);
                Err(e)
            }
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ff-sem-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_save_load_and_search() {
        let mut store = VectorStore::new(4);
        store.upsert_file(
            IndexedFile {
                path: PathBuf::from("/docs/cats.txt"),
                size: 100,
                mtime_secs: 1,
                kind: "text".into(),
            },
            vec![("cute cat".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
        );
        store.upsert_file(
            IndexedFile {
                path: PathBuf::from("/docs/rust.rs"),
                size: 200,
                mtime_secs: 2,
                kind: "code".into(),
            },
            vec![("fn main()".into(), "L1".into(), vec![0.0, 1.0, 0.0, 0.0])],
        );

        let dir = scratch("roundtrip");
        let tmp = dir.join("index.bin");
        store.save(&tmp).unwrap();
        let loaded = VectorStore::try_load(&tmp).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(loaded.file_count(), 2);
        let hits = loaded.search(&[0.95, 0.05, 0.0, 0.0], None, 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, PathBuf::from("/docs/cats.txt"));
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn empty_upsert_removes_chunks_but_keeps_record() {
        let mut store = VectorStore::new(4);
        let file = |size, mtime| IndexedFile {
            path: PathBuf::from("/docs/a.txt"),
            size,
            mtime_secs: mtime,
            kind: "text".into(),
        };
        store.upsert_file(file(10, 1), vec![("a".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])]);
        assert_eq!(store.chunk_count(), 1);
        store.upsert_file(file(20, 2), Vec::new());
        assert_eq!(store.chunk_count(), 0);
        assert_eq!(store.file_count(), 1);
        assert!(!store.needs_index(Path::new("/docs/a.txt"), 20, 2));
    }

    #[test]
    fn rejects_corrupt_headers_without_allocating() {
        let dir = scratch("corrupt");
        let path = dir.join("index.bin");
        // Huge meta_len in a tiny file.
        let mut bad = MAGIC.to_vec();
        bad.extend(4u32.to_le_bytes());
        bad.extend(u32::MAX.to_le_bytes());
        fs::write(&path, &bad).unwrap();
        assert!(VectorStore::try_load(&path).is_err());

        // meta_len claims more bytes than the file holds.
        let mut bad = MAGIC.to_vec();
        bad.extend(4u32.to_le_bytes());
        bad.extend(100u32.to_le_bytes());
        bad.extend(b"{}");
        fs::write(&path, &bad).unwrap();
        assert!(VectorStore::try_load(&path).is_err());

        // Valid metadata but the dangling vector bytes are missing.
        let header = serde_json::to_vec(&MetaHeader {
            model_revision: MODEL_REVISION.to_string(),
            files: vec![IndexedFile {
                path: PathBuf::from("/a"),
                size: 1,
                mtime_secs: 1,
                kind: "text".into(),
            }],
            chunks: vec![ChunkMeta { file_idx: 0, snippet: "s".into(), location: "L1".into() }],
        })
        .unwrap();
        let mut bad = MAGIC.to_vec();
        bad.extend(4u32.to_le_bytes());
        bad.extend((header.len() as u32).to_le_bytes());
        bad.extend(&header);
        fs::write(&path, &bad).unwrap();
        assert!(VectorStore::try_load(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_chunk_referencing_missing_file() {
        let dir = scratch("oob");
        let path = dir.join("index.bin");
        let header = serde_json::to_vec(&MetaHeader {
            model_revision: MODEL_REVISION.to_string(),
            files: Vec::new(),
            chunks: vec![ChunkMeta { file_idx: 0, snippet: "s".into(), location: "L1".into() }],
        })
        .unwrap();
        let mut bad = MAGIC.to_vec();
        bad.extend(4u32.to_le_bytes());
        bad.extend((header.len() as u32).to_le_bytes());
        bad.extend(&header);
        bad.extend([0u8; 16]); // dim 4 * 4 bytes for the one chunk
        fs::write(&path, &bad).unwrap();
        assert!(VectorStore::try_load(&path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
