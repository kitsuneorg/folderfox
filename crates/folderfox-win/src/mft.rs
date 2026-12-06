//! Direct NTFS Master File Table (MFT) enumerator + live USN Change Journal updater.
//!
//! Reads `FSCTL_ENUM_USN_DATA` on local fixed NTFS volumes (`\\.\C:`, `\\.\D:`, ...)
//! to index hundreds of thousands of files in ~1–3 seconds, then stays 100% live via
//! incremental `FSCTL_READ_USN_JOURNAL` polling (the exact mechanism used by Everything).
//!
//! Opening `\\.\X:` requires Administrator privileges (satisfied either by running the
//! one-shot `folderfox --mft-build` run through UAC).

use std::collections::HashMap;
use std::path::PathBuf;

use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0, USN_RECORD_V2,
};
use windows::core::PCWSTR;

const USN_REASON_FILE_CREATE: u32 = 0x0000_0100;
const USN_REASON_FILE_DELETE: u32 = 0x0000_0200;
const USN_REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
const USN_REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;

const DRIVE_FIXED: u32 = 3;
/// Standard NTFS root directory File Reference Number (record 5, lower 48 bits).
const NTFS_ROOT_MFT_INDEX: u64 = 5;
const FRN_INDEX_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_volume(drive: char) -> Result<OwnedHandle, String> {
    let path = format!("\\\\.\\{}:", drive.to_ascii_uppercase());
    let w = wide_str(&path);
    unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map(OwnedHandle)
    .map_err(|e| format!("{path}: {e}"))
}

/// Returns uppercase drive letters of all local fixed NTFS volumes (e.g. `['C', 'D', 'F']`).
pub fn ntfs_drive_letters() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root = wide_str(&format!("{letter}:\\"));
        let dtype = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        if dtype != DRIVE_FIXED {
            continue;
        }
        let mut fs_name = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root.as_ptr()),
                None,
                None,
                None,
                None,
                Some(&mut fs_name),
            )
        };
        if ok.is_ok() {
            let len = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
            let fs = String::from_utf16_lossy(&fs_name[..len]);
            if fs.eq_ignore_ascii_case("NTFS") {
                out.push(letter);
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
struct MftNode {
    parent_frn: u64,
    name: String,
    name_lower: String,
    is_dir: bool,
}

/// In-memory FRN table for a single NTFS volume, kept live via its USN Change Journal.
pub struct MftVolume {
    pub drive: char,
    journal_id: u64,
    next_usn: i64,
    nodes: HashMap<u64, MftNode>,
}

fn parse_usn_v2_name(buf: &[u8], rec_off: usize, rec: &USN_RECORD_V2) -> Option<String> {
    let name_off = rec_off.checked_add(rec.FileNameOffset as usize)?;
    let name_len = rec.FileNameLength as usize;
    let name_end = name_off.checked_add(name_len)?;
    let slice = buf.get(name_off..name_end)?;
    if !slice.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = slice
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn query_journal(h: HANDLE) -> Result<USN_JOURNAL_DATA_V0, String> {
    let mut jd = USN_JOURNAL_DATA_V0::default();
    let mut got = 0u32;
    unsafe {
        DeviceIoControl(
            h,
            FSCTL_QUERY_USN_JOURNAL,
            None,
            0,
            Some(&mut jd as *mut _ as *mut _),
            std::mem::size_of_val(&jd) as u32,
            Some(&mut got),
            None,
        )
    }
    .map_err(|e| format!("FSCTL_QUERY_USN_JOURNAL: {e}"))?;
    Ok(jd)
}

impl MftVolume {
    /// Enumerates the entire NTFS MFT of `drive` via `FSCTL_ENUM_USN_DATA`.
    pub fn build(drive: char) -> Result<Self, String> {
        let h = open_volume(drive)?;
        let jd = query_journal(h.0)?;

        let mut med = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: 0,
            LowUsn: 0,
            HighUsn: jd.NextUsn,
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut nodes: HashMap<u64, MftNode> = HashMap::with_capacity(65_536);

        loop {
            let mut got = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    h.0,
                    FSCTL_ENUM_USN_DATA,
                    Some(&med as *const _ as *const _),
                    std::mem::size_of_val(&med) as u32,
                    Some(buf.as_mut_ptr() as *mut _),
                    buf.len() as u32,
                    Some(&mut got),
                    None,
                )
            };
            if ok.is_err() || got <= 8 {
                break;
            }
            let next_frn = u64::from_le_bytes(buf[..8].try_into().unwrap());
            let mut off = 8usize;
            while off + std::mem::size_of::<USN_RECORD_V2>() <= got as usize {
                let rec: USN_RECORD_V2 =
                    unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const USN_RECORD_V2) };
                if rec.RecordLength == 0 {
                    break;
                }
                if rec.MajorVersion == 2
                    && let Some(name) = parse_usn_v2_name(&buf, off, &rec)
                    && !name.is_empty()
                {
                    let frn = rec.FileReferenceNumber & FRN_INDEX_MASK;
                    let parent_frn = rec.ParentFileReferenceNumber & FRN_INDEX_MASK;
                    let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    let name_lower = name.to_lowercase();
                    nodes.insert(
                        frn,
                        MftNode {
                            parent_frn,
                            name,
                            name_lower,
                            is_dir,
                        },
                    );
                }
                off = match off.checked_add(rec.RecordLength as usize) {
                    Some(n) => n,
                    None => break,
                };
            }
            if next_frn <= med.StartFileReferenceNumber {
                break;
            }
            med.StartFileReferenceNumber = next_frn;
        }

        nodes.shrink_to_fit();
        Ok(Self {
            drive: drive.to_ascii_uppercase(),
            journal_id: jd.UsnJournalID,
            next_usn: jd.NextUsn,
            nodes,
        })
    }

    /// Reads incremental NTFS USN Journal records since `self.next_usn` and updates `self.nodes`.
    /// Returns the number of applied events, or `Err` if the journal wrapped/reset (requiring rebuild).
    pub fn poll_usn(&mut self) -> Result<usize, String> {
        let h = open_volume(self.drive)?;
        let jd = query_journal(h.0)?;
        if jd.UsnJournalID != self.journal_id || self.next_usn < jd.FirstUsn || self.next_usn > jd.NextUsn {
            return Err("USN journal reset or wrapped".into());
        }
        if self.next_usn == jd.NextUsn {
            return Ok(0);
        }
        let reason_mask = USN_REASON_FILE_CREATE
            | USN_REASON_FILE_DELETE
            | USN_REASON_RENAME_NEW_NAME
            | USN_REASON_RENAME_OLD_NAME;
        let mut req = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: self.next_usn,
            ReasonMask: reason_mask,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: self.journal_id,
        };
        let mut buf = vec![0u8; 64 * 1024];
        let mut applied = 0usize;

        while req.StartUsn < jd.NextUsn {
            let mut got = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    h.0,
                    FSCTL_READ_USN_JOURNAL,
                    Some(&req as *const _ as *const _),
                    std::mem::size_of_val(&req) as u32,
                    Some(buf.as_mut_ptr() as *mut _),
                    buf.len() as u32,
                    Some(&mut got),
                    None,
                )
            };
            if ok.is_err() || got <= 8 {
                break;
            }
            let next_usn = i64::from_le_bytes(buf[..8].try_into().unwrap());
            let mut off = 8usize;
            while off + std::mem::size_of::<USN_RECORD_V2>() <= got as usize {
                let rec: USN_RECORD_V2 =
                    unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off) as *const USN_RECORD_V2) };
                if rec.RecordLength == 0 {
                    break;
                }
                if rec.MajorVersion == 2 {
                    let frn = rec.FileReferenceNumber & FRN_INDEX_MASK;
                    let parent_frn = rec.ParentFileReferenceNumber & FRN_INDEX_MASK;
                    let is_dir = (rec.FileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                    if (rec.Reason & USN_REASON_FILE_DELETE) != 0 {
                        self.apply_delete(frn);
                        applied += 1;
                    } else if (rec.Reason & (USN_REASON_FILE_CREATE | USN_REASON_RENAME_NEW_NAME)) != 0
                        && let Some(name) = parse_usn_v2_name(&buf, off, &rec)
                        && !name.is_empty()
                    {
                        self.apply_upsert(frn, parent_frn, name, is_dir);
                        applied += 1;
                    }
                }
                off = match off.checked_add(rec.RecordLength as usize) {
                    Some(n) => n,
                    None => break,
                };
            }
            if next_usn <= req.StartUsn {
                break;
            }
            req.StartUsn = next_usn;
        }
        self.next_usn = req.StartUsn;
        Ok(applied)
    }

    fn apply_upsert(&mut self, frn: u64, parent_frn: u64, name: String, is_dir: bool) {
        let name_lower = name.to_lowercase();
        self.nodes.insert(
            frn,
            MftNode {
                parent_frn,
                name,
                name_lower,
                is_dir,
            },
        );
    }

    fn apply_delete(&mut self, frn: u64) {
        self.nodes.remove(&frn);
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Drive letter (upper case) of this volume.
    pub fn drive(&self) -> char {
        self.drive
    }

    /// USN journal id and next USN as of the enumeration.
    pub fn journal(&self) -> (u64, i64) {
        (self.journal_id, self.next_usn)
    }

    /// Calls `f(path, is_dir)` for every record with a full path (`X:\a\b`),
    /// skipping NTFS metadata and orphans. Folder paths are resolved once and
    /// cached, so this stays linear in the number of records.
    pub fn for_each_path(&self, mut f: impl FnMut(&str, bool)) {
        let root = format!("{}:\\", self.drive);
        // FRN -> full path of a folder (None: orphan or metadata).
        let mut dirs: HashMap<u64, Option<String>> = HashMap::new();
        dirs.insert(NTFS_ROOT_MFT_INDEX, Some(root.trim_end_matches('\\').to_string()));
        let mut chain: Vec<u64> = Vec::new();
        for (&frn, node) in &self.nodes {
            if frn == NTFS_ROOT_MFT_INDEX {
                continue;
            }
            // Resolve the parent folder path, walking up until a cached one.
            let mut cur = node.parent_frn;
            chain.clear();
            let base = loop {
                if let Some(known) = dirs.get(&cur) {
                    break known.clone();
                }
                if chain.len() > 256 || chain.contains(&cur) {
                    break None;
                }
                match self.nodes.get(&cur) {
                    Some(n) => {
                        chain.push(cur);
                        cur = n.parent_frn;
                    }
                    None => break None,
                }
            };
            // Fill the cache for the folders walked through, top down.
            let mut acc = base;
            for &d in chain.iter().rev() {
                acc = match (acc, self.nodes.get(&d)) {
                    (Some(p), Some(n)) if !(n.name.starts_with('$') && n.parent_frn == NTFS_ROOT_MFT_INDEX) => {
                        Some(format!("{p}\\{}", n.name))
                    }
                    _ => None,
                };
                dirs.insert(d, acc.clone());
            }
            let Some(parent) = acc else { continue };
            if node.name.starts_with('$') && node.parent_frn == NTFS_ROOT_MFT_INDEX {
                continue;
            }
            let path = format!("{parent}\\{}", node.name);
            f(&path, node.is_dir);
        }
    }

    /// Reconstructs `X:\dir\sub\file.ext` by walking `parent_frn` up to the NTFS root.
    /// Returns `None` for orphaned records (whose ancestor directory was deleted or system meta `$...`).
    pub fn reconstruct_path(&self, frn: u64) -> Option<PathBuf> {
        let mut parts: Vec<&str> = Vec::with_capacity(8);
        let mut cur = frn;
        for _ in 0..128 {
            let node = self.nodes.get(&cur)?;
            if node.name.starts_with('$') && node.parent_frn == NTFS_ROOT_MFT_INDEX {
                return None;
            }
            parts.push(node.name.as_str());
            if node.parent_frn == NTFS_ROOT_MFT_INDEX {
                let mut out = PathBuf::from(format!("{}:\\", self.drive));
                for seg in parts.into_iter().rev() {
                    out.push(seg);
                }
                return Some(out);
            }
            if node.parent_frn == cur {
                return None;
            }
            cur = node.parent_frn;
        }
        None
    }

    fn search_into(
        &self,
        q_norm: &str,
        whole_path: bool,
        wild: bool,
        limit: usize,
        out: &mut Vec<(PathBuf, bool)>,
    ) {
        for (&frn, node) in &self.nodes {
            if out.len() >= limit {
                break;
            }
            if !whole_path {
                let hit = if wild {
                    glob_match(q_norm, &node.name_lower)
                } else {
                    node.name_lower.contains(q_norm)
                };
                if hit && let Some(path) = self.reconstruct_path(frn) {
                    out.push((path, node.is_dir));
                }
            } else if let Some(path) = self.reconstruct_path(frn) {
                let full_lower = path.to_string_lossy().to_lowercase().replace('\\', "/");
                let hit = if wild {
                    glob_match(q_norm, &full_lower)
                } else {
                    full_lower.contains(q_norm)
                };
                if hit {
                    out.push((path, node.is_dir));
                }
            }
        }
    }
}

/// Multi-volume NTFS MFT + USN search engine.
#[derive(Default)]
pub struct MftEngine {
    volumes: Vec<MftVolume>,
}

impl MftEngine {
    /// Indexes all local fixed NTFS drives via `FSCTL_ENUM_USN_DATA`.
    pub fn build_all() -> Result<Self, String> {
        let letters = ntfs_drive_letters();
        if letters.is_empty() {
            return Err("No NTFS drives found".into());
        }
        let mut volumes = Vec::new();
        let mut last_err = None;
        for letter in letters {
            match MftVolume::build(letter) {
                Ok(v) => volumes.push(v),
                Err(e) => last_err = Some(e),
            }
        }
        if volumes.is_empty() {
            return Err(last_err.unwrap_or_else(|| "Access denied opening NTFS volumes (requires Administrator)".into()));
        }
        Ok(Self { volumes })
    }

    /// Polls incremental USN journals across all indexed volumes, rebuilding any volume
    /// whose journal wrapped or reset.
    pub fn poll_all(&mut self) -> usize {
        let mut total = 0usize;
        for vol in &mut self.volumes {
            match vol.poll_usn() {
                Ok(n) => total += n,
                Err(_) => {
                    if let Ok(rebuilt) = MftVolume::build(vol.drive) {
                        *vol = rebuilt;
                        total += 1;
                    }
                }
            }
        }
        total
    }

    pub fn volume_count(&self) -> usize {
        self.volumes.len()
    }

    pub fn total_records(&self) -> u64 {
        self.volumes.iter().map(|v| v.len() as u64).sum()
    }

    /// Instant case-insensitive search (substring, `*`/`?` wildcards, or whole-path with `/` / `\`).
    pub fn search(&self, query: &str, limit: usize) -> Vec<(PathBuf, bool)> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let whole_path = q.contains(['/', '\\']);
        let wild = q.contains(['*', '?']);
        let q_norm = if whole_path {
            let norm = q.replace('\\', "/");
            if wild && !norm.starts_with('*') {
                format!("*{norm}")
            } else {
                norm
            }
        } else {
            q
        };
        let mut out = Vec::new();
        for vol in &self.volumes {
            if out.len() >= limit {
                break;
            }
            vol.search_into(&q_norm, whole_path, wild, limit, &mut out);
        }
        out
    }
}

/// Linear-time glob match (`*` = any sequence, `?` = any single char).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut back) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            back = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            back += 1;
            ti = back;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_volume() -> MftVolume {
        let mut vol = MftVolume {
            drive: 'F',
            journal_id: 1,
            next_usn: 0,
            nodes: HashMap::new(),
        };
        vol.apply_upsert(10, NTFS_ROOT_MFT_INDEX, "SteamLibrary".into(), true);
        vol.apply_upsert(11, 10, "dota2".into(), true);
        vol.apply_upsert(12, 11, "9114928543.dem".into(), false);
        vol.apply_upsert(13, 11, "readme.txt".into(), false);
        vol.apply_upsert(14, NTFS_ROOT_MFT_INDEX, "$MFT".into(), false);
        vol
    }

    #[test]
    fn reconstructs_paths_and_skips_system_meta() {
        let vol = sample_volume();
        assert_eq!(
            vol.reconstruct_path(12),
            Some(PathBuf::from("F:\\SteamLibrary\\dota2\\9114928543.dem"))
        );
        assert_eq!(vol.reconstruct_path(14), None);
    }

    #[test]
    fn usn_updates_add_rename_and_delete() {
        let mut vol = sample_volume();
        vol.apply_upsert(15, 11, "9114847452.dem".into(), false);
        vol.apply_delete(13);
        let eng = MftEngine { volumes: vec![vol] };
        let hits = eng.search(".dem", 50);
        assert_eq!(hits.len(), 2);
        assert!(eng.search("readme.txt", 50).is_empty());
        assert_eq!(eng.search("dota2/*.dem", 50).len(), 2);
    }
}
