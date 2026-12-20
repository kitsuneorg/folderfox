//! Hex + ASCII dump formatter for the preview pane. Pure and UI-free.

#![allow(dead_code)]

use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Default number of bytes shown by a hex preview.
pub const DEFAULT_LIMIT: usize = 64 * 1024;

/// Formats `bytes` as classic 16-byte rows starting at `base_offset`.
pub fn format_hex(bytes: &[u8], base_offset: u64) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(16) * 78);
    for (row, chunk) in bytes.chunks(16).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        let address = base_offset.wrapping_add((row as u64).saturating_mul(16));
        let _ = write!(&mut out, "{address:08x}  ");
        for col in 0..16 {
            if col == 8 {
                out.push(' ');
            }
            if let Some(&byte) = chunk.get(col) {
                let _ = write!(&mut out, "{byte:02x} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push(' ');
        out.push('|');
        for &byte in chunk {
            if (0x20..=0x7e).contains(&byte) {
                out.push(byte as char);
            } else {
                out.push('.');
            }
        }
        out.push('|');
    }
    out
}

/// Reads up to `limit` bytes starting at `offset` and formats them.
/// Returns `(formatted, total_file_size, truncated)`.
pub fn load_slice(path: &Path, offset: u64, limit: usize) -> Result<(String, u64, bool), String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let total = file.metadata().map_err(|e| e.to_string())?.len();
    file.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(limit.min(DEFAULT_LIMIT));
    file.take(limit as u64).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let truncated = offset.saturating_add(bytes.len() as u64) < total;
    let formatted = format_hex(&bytes, offset);
    Ok((formatted, total, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_empty() {
        assert_eq!(format_hex(&[], 0), "");
    }

    #[test]
    fn partial_row_matches_classic_layout() {
        let text = format_hex(b"Hello", 0);
        let addr_and_hex = "00000000  48 65 6c 6c 6f";
        let expected = format!("{addr_and_hex:<60}|Hello|");
        assert_eq!(text, expected);
    }

    #[test]
    fn groups_eight_bytes_and_offsets_rows() {
        let bytes: Vec<u8> = (0u8..17).collect();
        let text = format_hex(&bytes, 0x100);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00000100  00 01 02 03 04 05 06 07  08 09 0a 0b 0c 0d 0e 0f  |"));
        assert!(lines[0].ends_with("|................|"));
        assert!(lines[1].starts_with("00000110  10 "));
        assert!(lines[1].ends_with("|.|"));
    }

    #[test]
    fn non_printable_bytes_are_dotted() {
        let bytes = [0x00, 0x1f, 0x20, 0x7e, 0x7f, 0x80, 0xff];
        let text = format_hex(&bytes, 0);
        assert!(text.ends_with("|.. ~...|"), "got {text}");
    }

    #[test]
    fn file_slice_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        let data: Vec<u8> = (0u8..100).collect();
        std::fs::write(&path, &data).unwrap();

        let (formatted, total, truncated) = load_slice(&path, 10, 16).unwrap();
        assert_eq!(total, 100);
        assert!(truncated);
        assert!(formatted.starts_with("0000000a  0a "));

        let (formatted, total, truncated) = load_slice(&path, 90, 16).unwrap();
        assert_eq!(total, 100);
        assert!(!truncated);
        assert!(formatted.starts_with("0000005a  5a 5b 5c 5d 5e 5f 60 61  62 63 "));
        assert!(formatted.ends_with("|Z[\\]^_`abc|"));

        let (formatted, total, truncated) = load_slice(&path, 200, 16).unwrap();
        assert_eq!(total, 100);
        assert!(!truncated);
        assert_eq!(formatted, "");
    }
}
