//! Crash-safe append-only CRC32 journal for copy/move transfers.
//!
//! Format per line: `<crc32_hex>\t<kind>\t<fields...>\n`
//! Truncated or corrupted tail lines (from a power loss or crash) are ignored
//! safely on replay.

use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};

pub struct JournalWriter {
    path: PathBuf,
    file: File,
}

impl JournalWriter {
    pub fn create(path: PathBuf) -> std::io::Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        // A leftover journal is the only record of an interrupted transfer:
        // keep it as `<name>.prev` instead of truncating it.
        if path.exists() {
            let mut prev = path.clone().into_os_string();
            prev.push(".prev");
            std::fs::rename(&path, PathBuf::from(prev))?;
        }
        let file = OpenOptions::new().create_new(true).write(true).open(&path)?;
        Ok(Self { path, file })
    }

    pub fn append(&mut self, fields: &[&str]) -> std::io::Result<()> {
        let payload = fields.join("\t");
        let crc = crc32fast::hash(payload.as_bytes());
        writeln!(self.file, "{crc:08x}\t{payload}")?;
        Ok(())
    }

    pub fn sync(&mut self) -> std::io::Result<()> {
        self.file.flush()?;
        self.file.sync_data()
    }

    pub fn remove_on_finish(self) {
        let path = self.path;
        drop(self.file);
        let _ = std::fs::remove_file(path);
    }
}

/// Reads all CRC-verified records from a journal file, ignoring any torn tail line.
pub fn read_records(path: &Path) -> std::io::Result<Vec<Vec<String>>> {
    let f = File::open(path)?;
    let mut out = Vec::new();
    for line in BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        let Some((crc_hex, payload)) = line.split_once('\t') else {
            continue;
        };
        let Ok(expected) = u32::from_str_radix(crc_hex, 16) else {
            continue;
        };
        if crc32fast::hash(payload.as_bytes()) == expected {
            out.push(payload.split('\t').map(str::to_string).collect());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_rotates_existing_journal_to_prev() {
        let path = std::env::temp_dir().join(format!("folderfox-jnl-rot-{}.log", std::process::id()));
        let prev = PathBuf::from(format!("{}.prev", path.display()));
        let _ = std::fs::remove_file(&prev);
        let mut w = JournalWriter::create(path.clone()).unwrap();
        w.append(&["JOB", "0", "a", "b"]).unwrap();
        w.sync().unwrap();
        drop(w);
        let w2 = JournalWriter::create(path.clone()).unwrap();
        drop(w2);
        assert_eq!(read_records(&prev).unwrap().len(), 1, "old journal must survive");
        assert!(read_records(&path).unwrap().is_empty());
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&prev);
    }

    #[test]
    fn journal_verifies_crc_and_ignores_torn_tail() {
        let path = std::env::temp_dir().join(format!("folderfox-jnl-{}.log", std::process::id()));
        let mut w = JournalWriter::create(path.clone()).unwrap();
        w.append(&["JOB", "0", "C:\\a.txt", "D:\\a.txt"]).unwrap();
        w.append(&["DONE", "0"]).unwrap();
        w.sync().unwrap();
        drop(w);
        // Simulate a half-written tail line from a crash.
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        write!(f, "deadbeef\tCORRUPT_TAIL").unwrap();
        drop(f);

        let recs = read_records(&path).unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0][0], "JOB");
        assert_eq!(recs[1], vec!["DONE", "0"]);
        let _ = std::fs::remove_file(&path);
    }
}
