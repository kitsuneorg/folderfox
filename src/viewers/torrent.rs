//! Native `.torrent` reader: a tiny bounded Bencode parser with no external
//! dependencies. It extracts the BitTorrent v1 metadata, computes the SHA-1
//! info-hash over the exact raw `info` dictionary bytes and builds a magnet
//! link. It is bounded by [`MAX_TORRENT_BYTES`] and must never panic on
//! malformed, truncated or hostile input.

use crate::i18n::tr;
use std::collections::HashSet;
use std::path::Path;

/// Largest `.torrent` file accepted by [`load`].
pub const MAX_TORRENT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum Bencode nesting depth.
const MAX_DEPTH: usize = 64;
/// Maximum parsed Bencode values, to keep hostile inputs from exhausting memory.
const MAX_NODES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFile {
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentInfo {
    pub name: String,
    pub total_size: u64,
    pub files: Vec<TorrentFile>,
    pub trackers: Vec<String>,
    pub comment: String,
    pub created_by: String,
    pub creation_date: Option<i64>,
    pub piece_length: u64,
    pub piece_count: usize,
    pub private: bool,
    pub info_hash: String,
    pub magnet: String,
}

/// Reads and parses a `.torrent` file, refusing files larger than
/// [`MAX_TORRENT_BYTES`].
pub fn load(path: &Path) -> Result<TorrentInfo, String> {
    let bytes = crate::util::read_limited(path, MAX_TORRENT_BYTES as u64)?;
    parse(&bytes)
}

/// Parses raw `.torrent` bytes. Never panics; malformed input becomes `Err`.
pub fn parse(bytes: &[u8]) -> Result<TorrentInfo, String> {
    if bytes.len() > MAX_TORRENT_BYTES {
        return Err(damaged());
    }
    let mut parser = Parser { bytes, pos: 0, nodes: 0 };
    let root = parser.parse_value(0)?;
    if parser.pos != bytes.len() {
        return Err(damaged());
    }
    let root = root.as_dict().ok_or_else(damaged)?;
    let info_value = root.get(b"info").ok_or_else(damaged)?;
    let info = info_value.as_dict().ok_or_else(damaged)?;
    let raw_info = bytes.get(info.start..info.end).ok_or_else(damaged)?;
    let info_hash = sha1_hex(raw_info);

    let name = text_of(info, b"name.utf-8")
        .filter(|s| !s.is_empty())
        .or_else(|| text_of(info, b"name"))
        .filter(|s| !s.is_empty())
        .ok_or_else(damaged)?;

    let (files, total_size) = if let Some(files_value) = info.get(b"files") {
        let list = files_value.as_list().ok_or_else(damaged)?;
        if list.is_empty() {
            return Err(damaged());
        }
        let mut files = Vec::with_capacity(list.len());
        let mut total = 0u64;
        for item in list {
            let file = parse_file(item)?;
            total = total.saturating_add(file.size);
            files.push(file);
        }
        (files, total)
    } else {
        let length = info.get(b"length").and_then(|v| v.as_int()).ok_or_else(damaged)?;
        let size = u64::try_from(length).map_err(|_| damaged())?;
        (vec![TorrentFile { path: name.clone(), size }], size)
    };

    let mut trackers = Vec::new();
    let mut seen = HashSet::new();
    let mut push_tracker = |raw: &[u8]| {
        let tracker = text_of_bytes(raw).trim().to_string();
        if !tracker.is_empty() && seen.insert(tracker.clone()) {
            trackers.push(tracker);
        }
    };
    if let Some(announce) = root.get(b"announce").and_then(|v| v.as_bytes()) {
        push_tracker(announce);
    }
    if let Some(list) = root.get(b"announce-list").and_then(|v| v.as_list()) {
        for tier in list {
            if let Some(raw) = tier.as_bytes() {
                push_tracker(raw);
            } else if let Some(tier) = tier.as_list() {
                for item in tier {
                    if let Some(raw) = item.as_bytes() {
                        push_tracker(raw);
                    }
                }
            }
        }
    }
    drop(push_tracker);

    let comment = text_of(root, b"comment.utf-8")
        .or_else(|| text_of(root, b"comment"))
        .unwrap_or_default();
    let created_by = text_of(root, b"created by").unwrap_or_default();
    let creation_date = root.get(b"creation date").and_then(|v| v.as_int());
    let piece_length = info
        .get(b"piece length")
        .and_then(|v| v.as_int())
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0);
    let piece_count = info
        .get(b"pieces")
        .and_then(|v| v.as_bytes())
        .map(|b| b.len() / 20)
        .unwrap_or(0);
    let private = info.get(b"private").and_then(|v| v.as_int()) == Some(1);
    let magnet = format!("magnet:?xt=urn:btih:{info_hash}&dn={}", percent_encode(&name));

    Ok(TorrentInfo {
        name,
        total_size,
        files,
        trackers,
        comment,
        created_by,
        creation_date,
        piece_length,
        piece_count,
        private,
        info_hash,
        magnet,
    })
}

fn damaged() -> String {
    tr("Файл .torrent повреждён").to_string()
}

fn parse_file(value: &Value<'_>) -> Result<TorrentFile, String> {
    let dict = value.as_dict().ok_or_else(damaged)?;
    let length = dict.get(b"length").and_then(|v| v.as_int()).ok_or_else(damaged)?;
    let size = u64::try_from(length).map_err(|_| damaged())?;
    let parts = path_list(dict, b"path.utf-8")
        .or_else(|| path_list(dict, b"path"))
        .ok_or_else(damaged)?;
    let path = parts.join("/");
    if path.is_empty() {
        return Err(damaged());
    }
    Ok(TorrentFile { path, size })
}

fn path_list(dict: &Dict<'_>, key: &[u8]) -> Option<Vec<String>> {
    let list = dict.get(key)?.as_list()?;
    if list.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(list.len());
    for item in list {
        parts.push(text_of_bytes(item.as_bytes()?));
    }
    Some(parts)
}

fn text_of(dict: &Dict<'_>, key: &[u8]) -> Option<String> {
    dict.get(key).and_then(|v| v.as_bytes()).map(text_of_bytes)
}

fn text_of_bytes(raw: &[u8]) -> String {
    crate::fs::archive::single_line_name(&String::from_utf8_lossy(raw))
}

fn percent_encode(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

enum Value<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Dict<'a>),
}

struct Dict<'a> {
    entries: Vec<(&'a [u8], Value<'a>)>,
    start: usize,
    end: usize,
}

impl<'a> Dict<'a> {
    fn get(&self, key: &[u8]) -> Option<&Value<'a>> {
        self.entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
}

impl<'a> Value<'a> {
    fn as_dict(&self) -> Option<&Dict<'a>> {
        match self {
            Value::Dict(d) => Some(d),
            _ => None,
        }
    }

    fn as_list(&self) -> Option<&[Value<'a>]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&'a [u8]> {
        match self {
            Value::Bytes(b) => Some(*b),
            _ => None,
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    nodes: usize,
}

impl<'a> Parser<'a> {
    fn parse_value(&mut self, depth: usize) -> Result<Value<'a>, String> {
        if depth > MAX_DEPTH {
            return Err(damaged());
        }
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_NODES {
            return Err(damaged());
        }
        let b = *self.bytes.get(self.pos).ok_or_else(damaged)?;
        match b {
            b'i' => self.parse_int(),
            b'l' => self.parse_list(depth),
            b'd' => self.parse_dict(depth),
            b'0'..=b'9' => Ok(Value::Bytes(self.parse_bytes_token()?)),
            _ => Err(damaged()),
        }
    }

    fn parse_int(&mut self) -> Result<Value<'a>, String> {
        let bytes = self.bytes;
        self.pos += 1;
        let start = self.pos;
        if bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(damaged());
        }
        if self.pos - digits_start > 1 && bytes[digits_start] == b'0' {
            return Err(damaged());
        }
        if bytes.get(self.pos) != Some(&b'e') {
            return Err(damaged());
        }
        let negative = start != digits_start;
        if negative && &bytes[digits_start..self.pos] == b"0" {
            return Err(damaged());
        }
        let text = std::str::from_utf8(&bytes[start..self.pos]).map_err(|_| damaged())?;
        let value: i64 = text.parse().map_err(|_| damaged())?;
        self.pos += 1;
        Ok(Value::Int(value))
    }

    fn parse_bytes_token(&mut self) -> Result<&'a [u8], String> {
        let bytes = self.bytes;
        let len_start = self.pos;
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
            if self.pos - len_start > 20 {
                return Err(damaged());
            }
        }
        if self.pos == len_start {
            return Err(damaged());
        }
        if self.pos - len_start > 1 && bytes[len_start] == b'0' {
            return Err(damaged());
        }
        if bytes.get(self.pos) != Some(&b':') {
            return Err(damaged());
        }
        let len: usize = std::str::from_utf8(&bytes[len_start..self.pos])
            .map_err(|_| damaged())?
            .parse()
            .map_err(|_| damaged())?;
        self.pos += 1;
        let end = self.pos.checked_add(len).ok_or_else(damaged)?;
        if end > bytes.len() {
            return Err(damaged());
        }
        let out: &'a [u8] = &bytes[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn parse_list(&mut self, depth: usize) -> Result<Value<'a>, String> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            match self.bytes.get(self.pos).copied() {
                Some(b'e') => {
                    self.pos += 1;
                    break;
                }
                Some(_) => items.push(self.parse_value(depth + 1)?),
                None => return Err(damaged()),
            }
        }
        Ok(Value::List(items))
    }

    fn parse_dict(&mut self, depth: usize) -> Result<Value<'a>, String> {
        let start = self.pos;
        self.pos += 1;
        let mut entries = Vec::new();
        loop {
            match self.bytes.get(self.pos).copied() {
                Some(b'e') => {
                    self.pos += 1;
                    break;
                }
                Some(b'0'..=b'9') => {
                    let key = self.parse_bytes_token()?;
                    let value = self.parse_value(depth + 1)?;
                    entries.push((key, value));
                }
                _ => return Err(damaged()),
            }
        }
        Ok(Value::Dict(Dict { entries, start, end: self.pos }))
    }
}

/// SHA-1 as specified by RFC 3174.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476, 0xc3d2_e1f0];
    let mut chunks = data.chunks_exact(64);
    for block in &mut chunks {
        let mut arr = [0u8; 64];
        arr.copy_from_slice(block);
        sha1_block(&mut h, &arr);
    }
    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let blocks = if rem.len() < 56 { 1 } else { 2 };
    let len = blocks * 64;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[len - 8..len].copy_from_slice(&bit_len.to_be_bytes());
    for block in tail[..len].chunks_exact(64) {
        let mut arr = [0u8; 64];
        arr.copy_from_slice(block);
        sha1_block(&mut h, &arr);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha1_block(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (i, word) in w.iter_mut().take(16).enumerate() {
        let j = i * 4;
        *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
    for (i, &wi) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
            20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
            _ => (b ^ c ^ d, 0xca62_c1d6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(wi);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }
    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
}

fn sha1_hex(data: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = sha1(data);
    let mut out = String::with_capacity(40);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bencode_bytes(bytes: &[u8]) -> Vec<u8> {
        let mut out = format!("{}:", bytes.len()).into_bytes();
        out.extend_from_slice(bytes);
        out
    }

    fn bencode_str(text: &str) -> Vec<u8> {
        bencode_bytes(text.as_bytes())
    }

    fn concat(parts: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for part in parts {
            out.extend_from_slice(part);
        }
        out
    }

    #[test]
    fn sha1_matches_nist_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn parses_single_file_torrent() {
        let mut info = Vec::new();
        info.extend_from_slice(b"d");
        info.extend_from_slice(&bencode_str("length"));
        info.extend_from_slice(b"i1048576e");
        info.extend_from_slice(&bencode_str("name"));
        info.extend_from_slice(&bencode_str("file.bin"));
        info.extend_from_slice(&bencode_str("name.utf-8"));
        info.extend_from_slice(&bencode_str("file-utf8.bin"));
        info.extend_from_slice(&bencode_str("piece length"));
        info.extend_from_slice(b"i262144e");
        info.extend_from_slice(&bencode_str("pieces"));
        info.extend_from_slice(&bencode_bytes(&[7u8; 40]));
        info.extend_from_slice(&bencode_str("private"));
        info.extend_from_slice(b"i1e");
        info.extend_from_slice(b"e");

        let mut root = Vec::new();
        root.extend_from_slice(b"d");
        root.extend_from_slice(&bencode_str("announce"));
        root.extend_from_slice(&bencode_str("http://tracker.example/announce"));
        root.extend_from_slice(&bencode_str("announce-list"));
        root.extend_from_slice(b"ll");
        root.extend_from_slice(&bencode_str("http://tracker.example/announce"));
        root.extend_from_slice(&bencode_str("http://tracker2.example/announce"));
        root.extend_from_slice(b"ee");
        root.extend_from_slice(&bencode_str("comment"));
        root.extend_from_slice(&bencode_str("hello"));
        root.extend_from_slice(&bencode_str("created by"));
        root.extend_from_slice(&bencode_str("test suite"));
        root.extend_from_slice(&bencode_str("creation date"));
        root.extend_from_slice(b"i1700000000e");
        root.extend_from_slice(&bencode_str("info"));
        root.extend_from_slice(&info);
        root.extend_from_slice(b"e");

        let parsed = parse(&root).unwrap();
        assert_eq!(parsed.name, "file-utf8.bin");
        assert_eq!(parsed.total_size, 1_048_576);
        assert_eq!(parsed.files, vec![TorrentFile { path: "file-utf8.bin".into(), size: 1_048_576 }]);
        assert_eq!(parsed.trackers, vec![
            "http://tracker.example/announce".to_string(),
            "http://tracker2.example/announce".to_string(),
        ]);
        assert_eq!(parsed.comment, "hello");
        assert_eq!(parsed.created_by, "test suite");
        assert_eq!(parsed.creation_date, Some(1_700_000_000));
        assert_eq!(parsed.piece_length, 262_144);
        assert_eq!(parsed.piece_count, 2);
        assert!(parsed.private);
        assert_eq!(parsed.info_hash, sha1_hex(&info));
        assert_eq!(
            parsed.magnet,
            format!("magnet:?xt=urn:btih:{}&dn=file-utf8.bin", parsed.info_hash)
        );
    }

    #[test]
    fn parses_multi_file_torrent() {
        let mut first = Vec::new();
        first.extend_from_slice(b"d");
        first.extend_from_slice(&bencode_str("length"));
        first.extend_from_slice(b"i100e");
        first.extend_from_slice(&bencode_str("path"));
        first.extend_from_slice(b"l");
        first.extend_from_slice(&bencode_str("fallback"));
        first.extend_from_slice(b"e");
        first.extend_from_slice(&bencode_str("path.utf-8"));
        first.extend_from_slice(b"l");
        first.extend_from_slice(&bencode_str("dir"));
        first.extend_from_slice(&bencode_str("файл.txt"));
        first.extend_from_slice(b"e");
        first.extend_from_slice(b"e");

        let mut second = Vec::new();
        second.extend_from_slice(b"d");
        second.extend_from_slice(&bencode_str("length"));
        second.extend_from_slice(b"i250e");
        second.extend_from_slice(&bencode_str("path"));
        second.extend_from_slice(b"l");
        second.extend_from_slice(&bencode_str("a"));
        second.extend_from_slice(&bencode_str("b.bin"));
        second.extend_from_slice(b"e");
        second.extend_from_slice(b"e");

        let mut info = Vec::new();
        info.extend_from_slice(b"d");
        info.extend_from_slice(&bencode_str("files"));
        info.extend_from_slice(b"l");
        info.extend_from_slice(&first);
        info.extend_from_slice(&second);
        info.extend_from_slice(b"e");
        info.extend_from_slice(&bencode_str("name"));
        info.extend_from_slice(&bencode_str("Fallback"));
        info.extend_from_slice(&bencode_str("name.utf-8"));
        info.extend_from_slice(&bencode_str("Фильм"));
        info.extend_from_slice(&bencode_str("piece length"));
        info.extend_from_slice(b"i16384e");
        info.extend_from_slice(&bencode_str("pieces"));
        info.extend_from_slice(&bencode_bytes(&[3u8; 40]));
        info.extend_from_slice(b"e");

        let root = concat(&[
            b"d",
            &bencode_str("announce"),
            &bencode_str("udp://tracker.example:1337/announce"),
            &bencode_str("info"),
            &info,
            b"e",
        ]);

        let parsed = parse(&root).unwrap();
        assert_eq!(parsed.name, "Фильм");
        assert_eq!(parsed.total_size, 350);
        assert_eq!(parsed.files, vec![
            TorrentFile { path: "dir/файл.txt".into(), size: 100 },
            TorrentFile { path: "a/b.bin".into(), size: 250 },
        ]);
        assert_eq!(parsed.trackers, vec!["udp://tracker.example:1337/announce".to_string()]);
        assert_eq!(parsed.piece_length, 16_384);
        assert_eq!(parsed.piece_count, 2);
        assert!(!parsed.private);
        assert_eq!(parsed.info_hash, sha1_hex(&info));
        assert_eq!(
            parsed.magnet,
            format!(
                "magnet:?xt=urn:btih:{}&dn=%D0%A4%D0%B8%D0%BB%D1%8C%D0%BC",
                parsed.info_hash
            )
        );
    }

    #[test]
    fn sanitizes_control_characters_in_display_names() {
        let mut info = Vec::new();
        info.extend_from_slice(b"d");
        info.extend_from_slice(&bencode_str("length"));
        info.extend_from_slice(b"i1e");
        info.extend_from_slice(&bencode_str("name"));
        info.extend_from_slice(&bencode_str("bad\nname\r\tx"));
        info.extend_from_slice(b"e");
        let root = concat(&[b"d", &bencode_str("info"), &info, b"e"]);
        let parsed = parse(&root).unwrap();
        assert_eq!(parsed.name, "bad name x");
        assert_eq!(parsed.files[0].path, "bad name x");
        assert!(!parsed.magnet.contains('\n'));
    }

    #[test]
    fn rejects_malformed_and_hostile_bencode() {
        assert!(parse(b"").is_err());
        assert!(parse(b"d").is_err());
        assert!(parse(b"d4:info").is_err());
        assert!(parse(b"d4:infod6:lengthi1eee").is_err()); // missing name
        assert!(parse(b"d4:infod6:lengthi1e4:name1:ae5:extra").is_err());
        assert!(parse(b"d8:announce").is_err());
        assert!(parse(b"i99999999999999999999999999e").is_err());
        assert!(parse(b"i-0e").is_err());
        assert!(parse(b"d4:info4:spam").is_err());
        assert!(parse(b"l4:spame").is_err());

        let deep = format!("{}{}", "l".repeat(200), "e".repeat(200));
        assert!(parse(deep.as_bytes()).is_err());

        let mut truncated = Vec::from(&b"d4:infod6:lengthi1e"[..]);
        truncated.extend_from_slice(&bencode_str("name"));
        truncated.extend_from_slice(&bencode_str("a"));
        truncated.extend_from_slice(b"e");
        assert!(parse(&truncated).is_err());

        let mut bad_length = Vec::from(&b"d4:info10:abc"[..]);
        assert!(parse(&bad_length).is_err());
        bad_length.extend_from_slice(b"e");
        assert!(parse(&bad_length).is_err());

        let too_large = vec![b'x'; MAX_TORRENT_BYTES + 1];
        assert!(parse(&too_large).is_err());
    }
}
