//! Streaming cryptographic and integrity hashes (SHA-256, SHA-384, SHA-512,
//! MD5, CRC32) for Properties checksums and the Duplicate File Finder.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use md5::Digest as _;
use sha2::{Sha384, Sha512};

/// All checksums computed in a single streaming pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHashes {
    pub md5: String,
    pub sha256: String,
    pub sha384: String,
    pub sha512: String,
    pub crc32: String,
    pub bytes: u64,
}

/// Pure-Rust FIPS 180-4 streaming SHA-256.
pub struct Sha256 {
    state: [u32; 8],
    len_bits: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    pub fn new() -> Self {
        Self { state: Self::INIT, len_bits: 0, buf: [0; 64], buf_len: 0 }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len_bits = self.len_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            Self::compress(&mut self.state, block.try_into().unwrap());
            data = rest;
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.len_bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (k, &word) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(*k).wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

/// IEEE 802.3 CRC32 (table-driven).
pub struct Crc32(u32);

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xedb88320 } else { c >> 1 };
            j += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

impl Crc32 {
    pub fn new() -> Self {
        Self(!0)
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.0;
        for &b in data {
            crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ b as u32) & 0xff) as usize];
        }
        self.0 = crc;
    }

    pub fn finalize(self) -> u32 {
        !self.0
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Computes MD5, SHA-256, SHA-384, SHA-512 and CRC32 for `path` in one streaming pass.
pub fn compute_file_hashes(path: &Path, cancel: &AtomicBool, progress: &AtomicU64) -> Result<FileHashes, String> {
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return Err(crate::i18n::tr("Файл хранится только в облаке: сначала загрузите его на диск").to_string());
    }
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut md5 = md5::Md5::new();
    let mut sha = Sha256::new();
    let mut sha384 = Sha384::new();
    let mut sha512 = Sha512::new();
    let mut crc = Crc32::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("отменено".into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        md5.update(chunk);
        sha.update(chunk);
        sha384.update(chunk);
        sha512.update(chunk);
        crc.update(chunk);
        total += n as u64;
        progress.store(total, Ordering::Relaxed);
    }
    let sha384_out = sha384.finalize();
    let sha512_out = sha512.finalize();
    Ok(FileHashes {
        md5: hex_lower(&md5.finalize()),
        sha256: hex_lower(&sha.finalize()),
        sha384: hex_lower(sha384_out.as_slice()),
        sha512: hex_lower(sha512_out.as_slice()),
        crc32: format!("{:08x}", crc.finalize()),
        bytes: total,
    })
}

/// Streaming full-file SHA-256 digest (for exact duplicate comparison).
pub fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<[u8; 32], String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("отменено".into());
        }
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(sha.finalize())
}

/// Fast partial fingerprint: length + first 4 KiB + last 4 KiB hashed with SHA-256.
pub fn head_tail_hash(path: &Path, len: u64) -> Result<[u8; 32], String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    sha.update(&len.to_le_bytes());
    let mut buf = [0u8; 4096];
    let head = (len as usize).min(4096);
    f.read_exact(&mut buf[..head]).map_err(|e| e.to_string())?;
    sha.update(&buf[..head]);
    if len > 4096 {
        let tail_start = len - 4096;
        f.seek(SeekFrom::Start(tail_start)).map_err(|e| e.to_string())?;
        f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        sha.update(&buf);
    }
    Ok(sha.finalize())
}

/// Matches a user-pasted hash string (trimmed, case-insensitive) against `hashes`.
pub fn match_hash(hashes: &FileHashes, input: &str) -> Option<&'static str> {
    let q = input.trim();
    if q.is_empty() {
        return None;
    }
    if q.eq_ignore_ascii_case(&hashes.sha512) {
        Some("SHA-512")
    } else if q.eq_ignore_ascii_case(&hashes.sha384) {
        Some("SHA-384")
    } else if q.eq_ignore_ascii_case(&hashes.sha256) {
        Some("SHA-256")
    } else if q.eq_ignore_ascii_case(&hashes.md5) {
        Some("MD5")
    } else if q.eq_ignore_ascii_case(&hashes.crc32) {
        Some("CRC32")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(data: &[u8]) -> String {
        let mut s = Sha256::new();
        s.update(data);
        hex_lower(&s.finalize())
    }

    fn sha384_hex(data: &[u8]) -> String {
        let mut s = Sha384::new();
        s.update(data);
        hex_lower(s.finalize().as_slice())
    }

    fn sha512_hex(data: &[u8]) -> String {
        let mut s = Sha512::new();
        s.update(data);
        hex_lower(s.finalize().as_slice())
    }

    #[test]
    fn sha256_and_crc32_vectors() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            sha256_hex(b"The quick brown fox jumps over the lazy dog"),
            "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592"
        );
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finalize(), 0xcbf43926);
    }

    #[test]
    fn sha384_and_sha512_vectors() {
        assert_eq!(
            sha384_hex(b""),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
        );
        assert_eq!(
            sha384_hex(b"abc"),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert_eq!(
            sha384_hex(b"The quick brown fox jumps over the lazy dog"),
            "ca737f1014a48f4c0b6dd43cb177b0afd9e5169367544c494011e3317dbf9a509cb1e5dc1e85a941bbee3d7f2afbc9b1"
        );
        assert_eq!(
            sha512_hex(b""),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            sha512_hex(b"abc"),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(
            sha512_hex(b"The quick brown fox jumps over the lazy dog"),
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6"
        );
    }

    #[test]
    fn file_hashes_and_match() {
        let dir = std::env::temp_dir().join(format!("folderfox-hash-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.bin");
        std::fs::write(&file, b"The quick brown fox jumps over the lazy dog").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        let h = compute_file_hashes(&file, &cancel, &progress).unwrap();
        assert_eq!(h.bytes, 43);
        assert_eq!(h.sha256, "d7a8fbb307d7809469ca9abcb0082e4f8d5651e46d3cdb762d02d0bf37c9e592");
        assert_eq!(h.md5, "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(
            h.sha384,
            "ca737f1014a48f4c0b6dd43cb177b0afd9e5169367544c494011e3317dbf9a509cb1e5dc1e85a941bbee3d7f2afbc9b1"
        );
        assert_eq!(
            h.sha512,
            "07e547d9586f6a73f73fbac0435ed76951218fb7d0c8d788a309d785436bbb642e93a252a954f23912547d1e8a3b5ed6e1bfd7097821233fa0538f3db854fee6"
        );
        assert_eq!(h.crc32, "414fa339");
        assert_eq!(match_hash(&h, " 9E107D9D372BB6826BD81D3542A419D6 "), Some("MD5"));
        assert_eq!(match_hash(&h, &h.sha256.to_uppercase()), Some("SHA-256"));
        assert_eq!(match_hash(&h, &h.sha384.to_uppercase()), Some("SHA-384"));
        assert_eq!(match_hash(&h, &format!("  {}  ", h.sha384.to_uppercase())), Some("SHA-384"));
        assert_eq!(match_hash(&h, &h.sha512.to_uppercase()), Some("SHA-512"));
        assert_eq!(match_hash(&h, &format!("\t{}\n", h.sha512.to_uppercase())), Some("SHA-512"));
        assert_eq!(match_hash(&h, &h.crc32), Some("CRC32"));
        assert_eq!(match_hash(&h, "deadbeef"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
