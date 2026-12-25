//! Pure-Rust persistent vector store (`index.bin`) with an append-only
//! sidecar delta journal (`index.bin.wal`) and fast cosine similarity search.
//!
//! Snapshot file layout (`index.bin`):
//! - Magic: `b"FFSEM01\0"` (8 bytes)
//! - Dim: `u32` LE
//! - Metadata JSON length: `u32` LE
//! - Metadata JSON bytes (`MetaHeader`)
//! - Flat little-endian `f32` vector slab (`chunks.len() * dim * 4` bytes)
//!
//! WAL record layout (`index.bin.wal`, repeated framed records):
//! - Magic: `b"FFWAL01\0"` (8 bytes)
//! - CRC32: `u32` LE over all following bytes of this record
//! - Dim: `u32` LE
//! - Metadata JSON length: `u32` LE
//! - Vector slab byte length: `u32` LE (`chunks.len() * dim * 4`)
//! - Metadata JSON bytes (`WalRecord`)
//! - Flat little-endian `f32` vector slab

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use folderfox_plugin::SearchHit;
use serde::{Deserialize, Serialize};

use crate::models::{MODEL_REVISION, VECTOR_DIM};

const MAGIC: &[u8; 8] = b"FFSEM01\0";
const WAL_MAGIC: &[u8; 8] = b"FFWAL01\0";
const HEADER_BYTES: u64 = 16;
const WAL_RECORD_HEADER_BYTES: usize = 24;
const MAX_META_BYTES: u64 = 128 * 1024 * 1024;
const MAX_WAL_RECORD_META: usize = 16 * 1024 * 1024;
pub const WAL_COMPACT_RECORDS: usize = 256;
pub const WAL_COMPACT_BYTES: u64 = 8 * 1024 * 1024;
static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Returns the sidecar WAL path for `index_path` (e.g. `index.bin` -> `index.bin.wal`).
pub fn wal_path(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".wal");
    PathBuf::from(os)
}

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
    /// Monotonic WAL sequence watermark already merged into this snapshot.
    /// During WAL replay, records with `seq > 0 && seq <= wal_seq` are skipped
    /// so a stale `.wal` left behind after compaction/prune can never resurrect
    /// deleted files or overwrite newer snapshot state.
    #[serde(default)]
    wal_seq: u64,
    files: Vec<IndexedFile>,
    chunks: Vec<ChunkMeta>,
}

#[derive(Serialize, Deserialize)]
struct WalChunk {
    snippet: String,
    location: String,
}

#[derive(Serialize, Deserialize)]
struct WalRecord {
    model_revision: String,
    /// Monotonic sequence number for this WAL append (0 for pre-watermark records).
    #[serde(default)]
    seq: u64,
    file: IndexedFile,
    chunks: Vec<WalChunk>,
}

pub struct VectorStore {
    dim: usize,
    files: Vec<IndexedFile>,
    path_to_idx: HashMap<PathBuf, usize>,
    chunks: Vec<ChunkMeta>,
    /// Flat array of L2-normalized vectors: `chunks.len() * dim`.
    vectors: Vec<f32>,
    /// Highest WAL/snapshot sequence number applied to this store.
    wal_seq: u64,
    /// Number of uncompacted records currently appended to the WAL.
    wal_records: usize,
    /// Valid byte length of the current WAL file.
    wal_bytes: u64,
    /// True when an unreadable/corrupt `.wal` could neither be truncated nor
    /// quarantined; blocks further appends until compaction removes it cleanly.
    wal_poisoned: bool,
}

impl VectorStore {
    pub fn new(dim: usize) -> Self {
        Self {
            dim,
            files: Vec::new(),
            path_to_idx: HashMap::new(),
            chunks: Vec::new(),
            vectors: Vec::new(),
            wal_seq: 0,
            wal_records: 0,
            wal_bytes: 0,
            wal_poisoned: false,
        }
    }

    pub fn load(path: &Path) -> Self {
        match Self::try_load(path) {
            Ok(store) => store,
            Err(_) => {
                // If loading failed without a valid snapshot, isolate any corrupt
                // `.wal` so subsequent appends do not land behind unreadable bytes.
                let mut store = Self::new(VECTOR_DIM);
                let wal = wal_path(path);
                match wal.try_exists() {
                    Ok(false) => {}
                    Ok(true) => {
                        if isolate_corrupt_wal(&wal).is_err() {
                            store.wal_poisoned = true;
                        }
                    }
                    Err(_) => {
                        store.wal_poisoned = true;
                    }
                }
                store
            }
        }
    }

    pub fn try_load(path: &Path) -> Result<Self, String> {
        let wal = wal_path(path);
        let mut from_wal_only = false;
        let mut store = match Self::load_base(path) {
            Ok(s) => s,
            Err(base_err) => {
                // Recover directly from the WAL if no snapshot exists yet (e.g. crash before first compaction).
                let base_present = path.try_exists().unwrap_or(true);
                let wal_present = wal.try_exists().map_err(|e| format!("failed to probe WAL: {e}"))?;
                if base_present || !wal_present {
                    return Err(base_err);
                }
                let dim = peek_wal_dim(&wal)?;
                from_wal_only = true;
                Self::new(dim)
            }
        };
        match wal.try_exists() {
            Ok(true) => {
                let applied = store.replay_wal(&wal);
                if from_wal_only && applied == 0 {
                    return Err("WAL contained no valid records".into());
                }
            }
            Ok(false) => {}
            Err(_) => {
                store.wal_poisoned = true;
            }
        }
        Ok(store)
    }

    fn load_base(path: &Path) -> Result<Self, String> {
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
            wal_seq: header.wal_seq,
            wal_records: 0,
            wal_bytes: 0,
            wal_poisoned: false,
        })
    }

    fn replay_wal(&mut self, wal_path: &Path) -> usize {
        let Ok(file) = File::open(wal_path) else {
            match wal_path.try_exists() {
                Ok(false) => {}
                Ok(true) => {
                    if isolate_corrupt_wal(wal_path).is_err() {
                        self.wal_poisoned = true;
                    }
                }
                Err(_) => {
                    self.wal_poisoned = true;
                }
            }
            return 0;
        };
        let Ok(meta) = file.metadata() else {
            drop(file);
            if isolate_corrupt_wal(wal_path).is_err() {
                self.wal_poisoned = true;
            }
            return 0;
        };
        let file_len = meta.len();
        let mut r = BufReader::new(file);
        let mut valid_end: u64 = 0;
        let snapshot_seq = self.wal_seq;
        let mut applied_count: usize = 0;

        loop {
            let remaining = file_len.saturating_sub(valid_end);
            if remaining < WAL_RECORD_HEADER_BYTES as u64 {
                break;
            }
            let mut hdr = [0u8; WAL_RECORD_HEADER_BYTES];
            if r.read_exact(&mut hdr).is_err() {
                break;
            }
            if &hdr[0..8] != WAL_MAGIC {
                break;
            }
            let expected_crc = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
            let dim = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
            let meta_len = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
            let vec_bytes_len = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]) as usize;

            if dim != self.dim || meta_len > MAX_WAL_RECORD_META {
                break;
            }
            let Some(payload_len) = meta_len.checked_add(vec_bytes_len) else { break };
            let Some(record_len) = WAL_RECORD_HEADER_BYTES.checked_add(payload_len) else { break };
            if (record_len as u64) > remaining {
                // Truncated trailing record after an unclean shutdown.
                break;
            }

            let mut meta_bytes = vec![0u8; meta_len];
            if r.read_exact(&mut meta_bytes).is_err() {
                break;
            }
            let mut raw_vecs = vec![0u8; vec_bytes_len];
            if r.read_exact(&mut raw_vecs).is_err() {
                break;
            }

            let mut crc = 0xFFFF_FFFFu32;
            crc = crc32_update(crc, &hdr[12..24]);
            crc = crc32_update(crc, &meta_bytes);
            crc = crc32_update(crc, &raw_vecs);
            if !crc != expected_crc {
                break;
            }

            let Ok(record) = serde_json::from_slice::<WalRecord>(&meta_bytes) else {
                break;
            };
            if record.model_revision != MODEL_REVISION {
                break;
            }
            let Some(expected_floats) = record.chunks.len().checked_mul(self.dim) else {
                break;
            };
            let Some(expected_vec_bytes) = expected_floats.checked_mul(4) else {
                break;
            };
            if expected_vec_bytes != vec_bytes_len {
                break;
            }

            // Skip records already folded into the base snapshot (e.g. crash between
            // snapshot rename and `.wal` unlink, or transient unlink failure).
            if record.seq > 0 && record.seq <= snapshot_seq {
                valid_end += record_len as u64;
                continue;
            }

            let mut chunks_with_vecs = Vec::with_capacity(record.chunks.len());
            for (i, ch) in record.chunks.into_iter().enumerate() {
                let base = i * self.dim * 4;
                let slice = &raw_vecs[base..base + self.dim * 4];
                let vec: Vec<f32> = slice
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect();
                chunks_with_vecs.push((ch.snippet, ch.location, vec));
            }
            self.upsert_file(record.file, chunks_with_vecs);
            if record.seq > self.wal_seq {
                self.wal_seq = record.seq;
            }
            applied_count += 1;
            valid_end += record_len as u64;
            self.wal_records += 1;
            self.wal_bytes = valid_end;
        }

        // Release the read handle before truncating or removing stale/torn WAL files (required on Windows).
        drop(r);
        if applied_count == 0 && snapshot_seq > 0 {
            // Every valid record was already covered by the snapshot (or WAL was corrupt): clean it up.
            if fs::remove_file(wal_path).is_err() && isolate_corrupt_wal(wal_path).is_err() {
                self.wal_poisoned = true;
            }
            self.wal_records = 0;
            self.wal_bytes = 0;
        } else if valid_end < file_len {
            let truncated = OpenOptions::new()
                .write(true)
                .open(wal_path)
                .and_then(|f| f.set_len(valid_end))
                .is_ok();
            if !truncated {
                if isolate_corrupt_wal(wal_path).is_err() {
                    self.wal_poisoned = true;
                }
                self.wal_records = 0;
                self.wal_bytes = 0;
            }
        }
        applied_count
    }

    /// Appends one framed upsert record to `wal_path`.
    pub fn append_wal(
        &mut self,
        wal_path: &Path,
        file: &IndexedFile,
        chunks: &[(String, String)],
        vectors: &[f32],
    ) -> Result<u64, String> {
        if self.wal_poisoned {
            return Err("corrupt WAL could not be cleared or isolated; refusing to append".into());
        }
        let expected_floats = chunks.len().checked_mul(self.dim).ok_or("vector count overflow")?;
        if vectors.len() != expected_floats {
            return Err(format!(
                "vector length mismatch: got {} floats, expected {}",
                vectors.len(),
                expected_floats
            ));
        }
        let vec_bytes_len = expected_floats.checked_mul(4).ok_or("vector byte length overflow")?;
        let vec_bytes_u32 = u32::try_from(vec_bytes_len).map_err(|_| "WAL vector slab too large")?;
        let dim_u32 = u32::try_from(self.dim).map_err(|_| "bad vector dimension")?;
        let next_seq = self.wal_seq.saturating_add(1);

        let record = WalRecord {
            model_revision: MODEL_REVISION.to_string(),
            seq: next_seq,
            file: file.clone(),
            chunks: chunks
                .iter()
                .map(|(snippet, location)| WalChunk {
                    snippet: snippet.clone(),
                    location: location.clone(),
                })
                .collect(),
        };
        let meta_bytes = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        if meta_bytes.len() > MAX_WAL_RECORD_META {
            return Err("WAL metadata too large".into());
        }
        let meta_u32 = u32::try_from(meta_bytes.len()).map_err(|_| "WAL metadata too large")?;

        let total_len = WAL_RECORD_HEADER_BYTES
            .checked_add(meta_bytes.len())
            .and_then(|n| n.checked_add(vec_bytes_len))
            .ok_or("WAL record size overflow")?;
        let mut buf = Vec::with_capacity(total_len);
        buf.extend_from_slice(WAL_MAGIC);
        buf.extend_from_slice(&0u32.to_le_bytes()); // CRC32 placeholder at [8..12]
        buf.extend_from_slice(&dim_u32.to_le_bytes());
        buf.extend_from_slice(&meta_u32.to_le_bytes());
        buf.extend_from_slice(&vec_bytes_u32.to_le_bytes());
        buf.extend_from_slice(&meta_bytes);
        for &v in vectors {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        let checksum = crc32(&buf[12..]);
        buf[8..12].copy_from_slice(&checksum.to_le_bytes());

        if let Some(parent) = wal_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(wal_path)
            .map_err(|e| e.to_string())?;
        out.write_all(&buf).map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;

        let written = buf.len() as u64;
        self.wal_seq = next_seq;
        self.wal_records += 1;
        self.wal_bytes = self.wal_bytes.saturating_add(written);
        Ok(written)
    }

    pub fn has_wal(&self) -> bool {
        self.wal_records > 0 || self.wal_bytes > 0
    }

    pub fn needs_compaction(&self) -> bool {
        self.wal_records >= WAL_COMPACT_RECORDS || self.wal_bytes >= WAL_COMPACT_BYTES
    }

    #[cfg(test)]
    pub fn wal_record_count(&self) -> usize {
        self.wal_records
    }

    #[cfg(test)]
    pub fn wal_byte_len(&self) -> u64 {
        self.wal_bytes
    }

    /// Writes a full snapshot to `path` and removes any superseded `.wal` file.
    pub fn compact(&mut self, path: &Path) -> Result<(), String> {
        // Advance watermark before snapshotting so even if `.wal` removal fails
        // or crashes after `replace_file`, stale WAL records are never replayed.
        self.wal_seq = self.wal_seq.saturating_add(1);
        self.save(path)?;
        self.wal_records = 0;
        self.wal_bytes = 0;
        self.wal_poisoned = false;
        Ok(())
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
                wal_seq: self.wal_seq,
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
            let inner = w.into_inner().map_err(|e| e.error().to_string())?;
            inner.sync_data().map_err(|e| e.to_string())?;
            drop(inner);
            replace_file(&tmp, path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
            return result;
        }
        let wal = wal_path(path);
        match wal.try_exists() {
            Ok(false) => {}
            Ok(true) => {
                if fs::remove_file(&wal).is_err() {
                    isolate_corrupt_wal(&wal)?;
                }
            }
            Err(e) => return Err(format!("failed to verify WAL removal: {e}")),
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.path_to_idx.clear();
        self.chunks.clear();
        self.vectors.clear();
        self.wal_seq = 0;
        self.wal_records = 0;
        self.wal_bytes = 0;
        // Preserve `wal_poisoned`: clearing in-memory state does not remove an
        // unreadable `.wal` file on disk; use `clear_disk` to remove files.
    }

    /// Clears in-memory state and removes the on-disk snapshot and `.wal` file.
    /// Clears `wal_poisoned` only if `try_exists()` confirms the `.wal` file is
    /// actually absent or was removed/quarantined.
    pub fn clear_disk(&mut self, index_path: &Path) -> Result<(), String> {
        self.clear();
        let wal = wal_path(index_path);
        let wal_res = match wal.try_exists() {
            Ok(false) => Ok(()),
            Ok(true) => {
                if fs::remove_file(&wal).is_ok() {
                    Ok(())
                } else {
                    isolate_corrupt_wal(&wal)
                }
            }
            Err(e) => Err(format!("failed to verify WAL absence: {e}")),
        };
        if index_path.try_exists().unwrap_or(false) {
            let _ = fs::remove_file(index_path);
        }
        match wal_res {
            Ok(()) => {
                self.wal_poisoned = false;
                Ok(())
            }
            Err(e) => {
                self.wal_poisoned = true;
                Err(e)
            }
        }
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

    /// Upserts `file` in memory, appends a delta record to `<index_path>.wal`,
    /// and compacts automatically once the WAL reaches [`WAL_COMPACT_RECORDS`]
    /// or [`WAL_COMPACT_BYTES`]. Returns `Ok(true)` if compaction ran.
    pub fn upsert_file_wal(
        &mut self,
        index_path: &Path,
        file: IndexedFile,
        new_chunks: Vec<(String, String, Vec<f32>)>,
    ) -> Result<bool, String> {
        let mut wal_chunks = Vec::with_capacity(new_chunks.len());
        let mut wal_vectors = Vec::with_capacity(new_chunks.len() * self.dim);
        let mut valid_chunks = Vec::with_capacity(new_chunks.len());
        for (snippet, location, vec) in new_chunks {
            if vec.len() != self.dim {
                continue;
            }
            wal_chunks.push((snippet.clone(), location.clone()));
            wal_vectors.extend_from_slice(&vec);
            valid_chunks.push((snippet, location, vec));
        }
        self.upsert_file(file.clone(), valid_chunks);
        let wal = wal_path(index_path);
        self.append_wal(&wal, &file, &wal_chunks, &wal_vectors)?;
        if self.needs_compaction() {
            self.compact(index_path)?;
            return Ok(true);
        }
        Ok(false)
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
    /// Returns `true` if at least one file was removed.
    pub fn prune_missing_under(&mut self, root: &Path) -> bool {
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
            return false;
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
        true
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

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn crc32(bytes: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, bytes)
}

fn isolate_corrupt_wal(wal_path: &Path) -> Result<(), String> {
    let name = wal_path.file_name().and_then(|n| n.to_str()).unwrap_or("index.bin.wal");
    let quarantine = wal_path.with_file_name(format!(
        "{name}.corrupt-{}-{}",
        std::process::id(),
        SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::rename(wal_path, &quarantine).is_ok() {
        return Ok(());
    }
    fs::remove_file(wal_path).map_err(|e| format!("failed to isolate corrupt WAL: {e}"))
}

/// Validates the ENTIRE first WAL record (header, CRC32, JSON payload, model
/// revision, and vector length) before trusting its dimension.
fn peek_wal_dim(wal_path: &Path) -> Result<usize, String> {
    let file = File::open(wal_path).map_err(|e| e.to_string())?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    if file_len < WAL_RECORD_HEADER_BYTES as u64 {
        return Err("truncated WAL header".into());
    }
    let mut r = BufReader::new(file);
    let mut hdr = [0u8; WAL_RECORD_HEADER_BYTES];
    r.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    if &hdr[0..8] != WAL_MAGIC {
        return Err("bad WAL magic".into());
    }
    let expected_crc = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
    let dim = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let meta_len = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
    let vec_bytes_len = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]) as usize;
    if dim == 0 || dim > 4096 {
        return Err("bad WAL vector dimension".into());
    }
    if meta_len > MAX_WAL_RECORD_META {
        return Err("WAL metadata too large".into());
    }
    let payload_len = meta_len.checked_add(vec_bytes_len).ok_or("WAL length overflow")?;
    let record_len = WAL_RECORD_HEADER_BYTES
        .checked_add(payload_len)
        .ok_or("WAL record length overflow")?;
    if (record_len as u64) > file_len {
        return Err("truncated first WAL record".into());
    }
    let mut meta_bytes = vec![0u8; meta_len];
    r.read_exact(&mut meta_bytes).map_err(|e| e.to_string())?;
    let mut raw_vecs = vec![0u8; vec_bytes_len];
    r.read_exact(&mut raw_vecs).map_err(|e| e.to_string())?;
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, &hdr[12..24]);
    crc = crc32_update(crc, &meta_bytes);
    crc = crc32_update(crc, &raw_vecs);
    if !crc != expected_crc {
        return Err("first WAL record CRC mismatch".into());
    }
    let record: WalRecord = serde_json::from_slice(&meta_bytes).map_err(|e| e.to_string())?;
    if record.model_revision != MODEL_REVISION {
        return Err("WAL model revision mismatch".into());
    }
    let expected_bytes = record
        .chunks
        .len()
        .checked_mul(dim)
        .and_then(|n| n.checked_mul(4))
        .ok_or("WAL vector length overflow")?;
    if expected_bytes != vec_bytes_len {
        return Err("WAL vector byte length mismatch".into());
    }
    Ok(dim)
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
            wal_seq: 0,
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
            wal_seq: 0,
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

    #[test]
    fn crc32_matches_ieee_check_value() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn wal_append_and_replay_across_reload() {
        let dir = scratch("wal-replay");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);

        let mut store = VectorStore::new(4);
        store.upsert_file(
            IndexedFile {
                path: PathBuf::from("/docs/a.txt"),
                size: 10,
                mtime_secs: 1,
                kind: "text".into(),
            },
            vec![("old a".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
        );
        store.save(&index_path).unwrap();
        assert!(!wal.exists());

        // Append a new file and update the existing file via WAL without rewriting index.bin.
        assert!(!store
            .upsert_file_wal(
                &index_path,
                IndexedFile {
                    path: PathBuf::from("/docs/b.txt"),
                    size: 20,
                    mtime_secs: 2,
                    kind: "text".into(),
                },
                vec![("hello b".into(), "L1".into(), vec![0.0, 1.0, 0.0, 0.0])],
            )
            .unwrap());
        assert!(!store
            .upsert_file_wal(
                &index_path,
                IndexedFile {
                    path: PathBuf::from("/docs/a.txt"),
                    size: 15,
                    mtime_secs: 3,
                    kind: "text".into(),
                },
                vec![("updated a".into(), "L2".into(), vec![0.0, 0.0, 1.0, 0.0])],
            )
            .unwrap());
        assert!(wal.exists());
        assert_eq!(store.wal_record_count(), 2);
        assert!(store.wal_byte_len() > 0);

        let loaded = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(loaded.file_count(), 2);
        assert_eq!(loaded.chunk_count(), 2);
        assert_eq!(loaded.wal_record_count(), 2);
        assert!(!loaded.needs_index(Path::new("/docs/a.txt"), 15, 3));
        let hits = loaded.search(&[0.0, 0.0, 1.0, 0.0], None, 5);
        assert_eq!(hits[0].path, PathBuf::from("/docs/a.txt"));
        assert_eq!(hits[0].snippet, "updated a");

        // WAL-only recovery when no base index.bin has been written yet.
        let wal_only_index = dir.join("fresh.bin");
        let mut fresh = VectorStore::new(4);
        fresh
            .upsert_file_wal(
                &wal_only_index,
                IndexedFile {
                    path: PathBuf::from("/docs/only.txt"),
                    size: 5,
                    mtime_secs: 1,
                    kind: "text".into(),
                },
                vec![("only".into(), "L1".into(), vec![0.0, 0.0, 0.0, 1.0])],
            )
            .unwrap();
        assert!(!wal_only_index.exists());
        assert!(wal_path(&wal_only_index).exists());
        let recovered = VectorStore::try_load(&wal_only_index).unwrap();
        assert_eq!(recovered.file_count(), 1);
        assert_eq!(recovered.chunk_count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_recovers_from_crash_truncated_tail_record() {
        let dir = scratch("wal-truncated");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);

        let mut store = VectorStore::new(4);
        store.upsert_file(
            IndexedFile {
                path: PathBuf::from("/docs/base.txt"),
                size: 1,
                mtime_secs: 1,
                kind: "text".into(),
            },
            vec![("base".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
        );
        store.save(&index_path).unwrap();

        for (name, vec) in [("one.txt", vec![0.0, 1.0, 0.0, 0.0]), ("two.txt", vec![0.0, 0.0, 1.0, 0.0])] {
            store
                .upsert_file_wal(
                    &index_path,
                    IndexedFile {
                        path: PathBuf::from(format!("/docs/{name}")),
                        size: 2,
                        mtime_secs: 2,
                        kind: "text".into(),
                    },
                    vec![(name.into(), "L1".into(), vec)],
                )
                .unwrap();
        }
        let clean_len = fs::metadata(&wal).unwrap().len();

        // Append a torn trailing record (valid magic + bogus partial payload).
        let mut f = OpenOptions::new().append(true).open(&wal).unwrap();
        f.write_all(WAL_MAGIC).unwrap();
        f.write_all(&0xDEAD_BEEFu32.to_le_bytes()).unwrap();
        f.write_all(&4u32.to_le_bytes()).unwrap();
        f.write_all(&500u32.to_le_bytes()).unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(b"{\"partial\":").unwrap();
        drop(f);

        let mut recovered = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(recovered.file_count(), 3);
        assert_eq!(recovered.chunk_count(), 3);
        assert_eq!(recovered.wal_record_count(), 2);
        // Recovery truncates the torn tail so subsequent appends stay readable.
        assert_eq!(fs::metadata(&wal).unwrap().len(), clean_len);

        recovered
            .upsert_file_wal(
                &index_path,
                IndexedFile {
                    path: PathBuf::from("/docs/three.txt"),
                    size: 3,
                    mtime_secs: 3,
                    kind: "text".into(),
                },
                vec![("three".into(), "L1".into(), vec![0.0, 0.0, 0.0, 1.0])],
            )
            .unwrap();
        let reloaded = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(reloaded.file_count(), 4);
        assert_eq!(reloaded.chunk_count(), 4);
        assert_eq!(reloaded.wal_record_count(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_compaction_clears_wal_cleanly() {
        let dir = scratch("wal-compact");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);

        let mut store = VectorStore::new(4);
        store
            .upsert_file_wal(
                &index_path,
                IndexedFile {
                    path: PathBuf::from("/docs/first.txt"),
                    size: 10,
                    mtime_secs: 1,
                    kind: "text".into(),
                },
                vec![("first".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
            )
            .unwrap();
        assert!(wal.exists());
        assert!(store.has_wal());

        store.compact(&index_path).unwrap();
        assert!(index_path.exists());
        assert!(!wal.exists());
        assert!(!store.has_wal());
        assert_eq!(store.wal_record_count(), 0);
        assert_eq!(store.wal_byte_len(), 0);

        let reloaded = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(reloaded.file_count(), 1);
        assert_eq!(reloaded.wal_record_count(), 0);

        // Verify automatic compaction triggers at WAL_COMPACT_RECORDS.
        let mut auto = VectorStore::new(4);
        let mut compacted_at = None;
        for i in 0..WAL_COMPACT_RECORDS {
            let compacted = auto
                .upsert_file_wal(
                    &index_path,
                    IndexedFile {
                        path: PathBuf::from(format!("/docs/f{i}.txt")),
                        size: i as u64,
                        mtime_secs: 1,
                        kind: "text".into(),
                    },
                    vec![(format!("s{i}"), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
                )
                .unwrap();
            if compacted {
                compacted_at = Some(i + 1);
            }
        }
        assert_eq!(compacted_at, Some(WAL_COMPACT_RECORDS));
        assert!(!wal.exists());
        assert!(!auto.has_wal());
        let final_store = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(final_store.file_count(), WAL_COMPACT_RECORDS);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_wal_after_compaction_does_not_resurrect_pruned_files() {
        let dir = scratch("wal-watermark");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);
        let gone_file = dir.join("deleted.txt");
        let kept_file = dir.join("kept.txt");
        fs::write(&gone_file, "bye").unwrap();
        fs::write(&kept_file, "hi").unwrap();

        let mut store = VectorStore::new(4);
        store
            .upsert_file_wal(
                &index_path,
                IndexedFile { path: gone_file.clone(), size: 3, mtime_secs: 1, kind: "text".into() },
                vec![("bye".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
            )
            .unwrap();
        store
            .upsert_file_wal(
                &index_path,
                IndexedFile { path: kept_file.clone(), size: 2, mtime_secs: 1, kind: "text".into() },
                vec![("hi".into(), "L1".into(), vec![0.0, 1.0, 0.0, 0.0])],
            )
            .unwrap();
        // Save a copy of the pre-compaction WAL to simulate a crash between snapshot
        // rename and WAL deletion (or a Windows unlink failure).
        let stale_wal_bytes = fs::read(&wal).unwrap();

        fs::remove_file(&gone_file).unwrap();
        assert!(store.prune_missing_under(&dir));
        store.compact(&index_path).unwrap();
        // Put the stale pre-compaction WAL back beside the newer snapshot.
        fs::write(&wal, &stale_wal_bytes).unwrap();

        let reloaded = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(reloaded.file_count(), 1, "stale WAL must not resurrect pruned file");
        assert!(!reloaded.needs_index(&kept_file, 2, 1));
        assert!(reloaded.needs_index(&gone_file, 3, 1));
        assert!(!wal.exists(), "stale WAL covered by snapshot watermark must be cleaned up");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_first_wal_header_is_isolated_so_subsequent_appends_recover() {
        let dir = scratch("wal-corrupt-first");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);
        // Simulate a crash mid-first-record (truncated 8 bytes, no index.bin yet).
        fs::write(&wal, b"FFWAL01\0").unwrap();

        let mut store = VectorStore::load(&index_path);
        assert_eq!(store.file_count(), 0);
        assert!(!wal.exists(), "corrupt first WAL must be quarantined before future appends");

        // Subsequent append creates a fresh valid WAL that survives the next restart.
        store
            .upsert_file_wal(
                &index_path,
                IndexedFile { path: PathBuf::from("/docs/fresh.txt"), size: 5, mtime_secs: 9, kind: "text".into() },
                vec![("fresh".into(), "L1".into(), vec![1.0; store.dim])],
            )
            .unwrap();
        let reloaded = VectorStore::try_load(&index_path).unwrap();
        assert_eq!(reloaded.file_count(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_wal_dimension_does_not_poison_store_dimension() {
        let dir = scratch("wal-corrupt-dim");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);
        // Write a full-length record header with a plausible but corrupted dim = 769 and bad CRC.
        let mut bad = Vec::new();
        bad.extend_from_slice(WAL_MAGIC);
        bad.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes()); // bad CRC
        bad.extend_from_slice(&769u32.to_le_bytes()); // corrupted dim
        bad.extend_from_slice(&2u32.to_le_bytes()); // meta_len
        bad.extend_from_slice(&0u32.to_le_bytes()); // vec_bytes_len
        bad.extend_from_slice(b"{}");
        fs::write(&wal, &bad).unwrap();

        assert!(VectorStore::try_load(&index_path).is_err());
        let mut store = VectorStore::load(&index_path);
        assert_eq!(store.dim, VECTOR_DIM, "store must fall back to VECTOR_DIM, never corrupted 769");
        store
            .upsert_file_wal(
                &index_path,
                IndexedFile { path: PathBuf::from("/docs/ok.txt"), size: 3, mtime_secs: 1, kind: "text".into() },
                vec![("ok".into(), "L1".into(), vec![1.0; VECTOR_DIM])],
            )
            .unwrap();
        assert_eq!(store.chunk_count(), 1, "chunks with VECTOR_DIM must not be dropped");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_append_refuses_when_corrupt_wal_could_not_be_isolated() {
        let dir = scratch("wal-poisoned");
        let index_path = dir.join("index.bin");
        let wal = wal_path(&index_path);
        // Save a valid snapshot first, then place an unreadable/unremovable corrupt
        // WAL beside it so the real `try_load`/`replay_wal` path hits isolation failure.
        let mut base = VectorStore::new(4);
        base.upsert_file(
            IndexedFile { path: PathBuf::from("/docs/base.txt"), size: 4, mtime_secs: 1, kind: "text".into() },
            vec![("base".into(), "L1".into(), vec![1.0, 0.0, 0.0, 0.0])],
        );
        base.save(&index_path).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Corrupt read-only WAL inside a read-only directory: `File::open`
            // succeeds, CRC fails, `set_len` fails, and `rename`/`remove_file` fail.
            fs::write(&wal, b"FFWAL01\0corrupt-tail").unwrap();
            let ro_file = fs::Permissions::from_mode(0o444);
            let rw_file = fs::Permissions::from_mode(0o644);
            let ro_dir = fs::Permissions::from_mode(0o555);
            let rw_dir = fs::Permissions::from_mode(0o755);
            fs::set_permissions(&wal, ro_file).unwrap();
            fs::set_permissions(&dir, ro_dir.clone()).unwrap();
            // Skip permission-enforcement assertions if tests ever run as root.
            let write_blocked = OpenOptions::new().write(true).open(&wal).is_err()
                && fs::remove_file(&wal).is_err();
            if write_blocked {
                let mut reloaded = VectorStore::try_load(&index_path).unwrap();
                assert!(reloaded.wal_poisoned, "replay_wal must poison store when corrupt WAL cannot be isolated");
                // In-memory `clear()` must NOT wipe `wal_poisoned` while corrupt WAL remains on disk.
                reloaded.clear();
                assert!(reloaded.wal_poisoned, "clear() must keep wal_poisoned while corrupt WAL exists");
                let err = reloaded
                    .append_wal(
                        &wal,
                        &IndexedFile { path: PathBuf::from("/docs/x.txt"), size: 1, mtime_secs: 1, kind: "text".into() },
                        &[("x".into(), "L1".into())],
                        &[1.0, 0.0, 0.0, 0.0],
                    )
                    .unwrap_err();
                assert!(err.contains("corrupt WAL"), "expected refusal when WAL is poisoned, got: {err}");
                // `clear_disk()` also fails and keeps `wal_poisoned` while dir is read-only.
                assert!(reloaded.clear_disk(&index_path).is_err());
                assert!(reloaded.wal_poisoned);

                // Also verify unreadable WAL (`File::open` fails) poisons store beside valid snapshot.
                fs::set_permissions(&dir, rw_dir.clone()).unwrap();
                fs::set_permissions(&wal, fs::Permissions::from_mode(0o000)).unwrap();
                fs::set_permissions(&dir, ro_dir).unwrap();
                let reloaded_unreadable = VectorStore::try_load(&index_path).unwrap();
                assert!(
                    reloaded_unreadable.wal_poisoned,
                    "replay_wal must poison store when WAL cannot be opened or isolated"
                );

                // Restoring permissions lets `clear_disk()` remove the WAL and unpoison the store.
                fs::set_permissions(&dir, rw_dir).unwrap();
                fs::set_permissions(&wal, rw_file).unwrap();
                assert!(reloaded.clear_disk(&index_path).is_ok());
                assert!(!reloaded.wal_poisoned);
            } else {
                fs::set_permissions(&dir, rw_dir).unwrap();
                fs::set_permissions(&wal, rw_file).unwrap();
            }
        }
        #[cfg(not(unix))]
        {
            // Non-Unix fallback: non-empty directory at `wal` makes open/remove_file fail.
            fs::create_dir(&wal).unwrap();
            fs::write(wal.join("blocker"), b"x").unwrap();
            let mut reloaded = VectorStore::try_load(&index_path).unwrap();
            let _ = reloaded.clear_disk(&index_path);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
