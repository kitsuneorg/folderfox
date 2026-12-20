//! Native `.eml` reader: a small, UI-free RFC 5322 + MIME parser with no
//! external dependencies. It is bounded by [`MAX_EML_BYTES`] and must never
//! panic on malformed or non-UTF-8 input.

#![allow(dead_code)]

use std::path::Path;

/// Largest `.eml` file accepted by [`load`].
pub const MAX_EML_BYTES: usize = 8 * 1024 * 1024;

/// Maximum nesting depth of `multipart/*` entities.
const MAX_MIME_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub name: String,
    pub content_type: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedEmail {
    pub subject: String,
    pub from: String,
    pub to: String,
    pub cc: String,
    pub date: String,
    pub body: String,
    pub attachments: Vec<AttachmentInfo>,
}

/// Reads and parses an `.eml` file, refusing files larger than [`MAX_EML_BYTES`].
pub fn load(path: &Path) -> Result<ParsedEmail, String> {
    let bytes = crate::util::read_limited(path, MAX_EML_BYTES as u64)?;
    Ok(parse(&bytes))
}

/// Parses raw `.eml` bytes. Never panics; invalid parts are ignored or decoded
/// lossily.
pub fn parse(bytes: &[u8]) -> ParsedEmail {
    let (head, body) = split_headers_body(bytes);
    let headers = parse_headers(head);
    let subject = header_first(&headers, "subject").map(decode_rfc2047).unwrap_or_default();
    let from = header_first(&headers, "from").map(decode_rfc2047).unwrap_or_default();
    let to = header_joined(&headers, "to");
    let cc = header_joined(&headers, "cc");
    let date = header_first(&headers, "date").map(decode_rfc2047).unwrap_or_default();

    let mut parts = BodyParts::default();
    collect_entity(&headers, body, 0, &mut parts);
    let body = match parts.plain {
        Some(text) => text,
        None => parts.html.map(|html| strip_html(&html)).unwrap_or_default(),
    };

    ParsedEmail {
        subject: subject.trim().to_string(),
        from: from.trim().to_string(),
        to: to.trim().to_string(),
        cc: cc.trim().to_string(),
        date: date.trim().to_string(),
        body,
        attachments: parts.attachments,
    }
}

#[derive(Default)]
struct BodyParts {
    plain: Option<String>,
    html: Option<String>,
    attachments: Vec<AttachmentInfo>,
}

struct MimeType {
    main: String,
    params: Vec<(String, String)>,
}

impl MimeType {
    fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

fn collect_entity(headers: &[(String, String)], body: &[u8], depth: usize, parts: &mut BodyParts) {
    let ct = parse_content_type(header_first(headers, "content-type"));
    if ct.main.starts_with("multipart/") {
        if depth >= MAX_MIME_DEPTH {
            return;
        }
        let Some(boundary) = ct.param("boundary").filter(|b| !b.is_empty()) else {
            return;
        };
        for raw in split_multipart(body, boundary) {
            if raw.is_empty() {
                continue;
            }
            let (head, part_body) = split_headers_body(raw);
            let part_headers = parse_headers(head);
            collect_entity(&part_headers, part_body, depth + 1, parts);
        }
        return;
    }

    let cte = header_first(headers, "content-transfer-encoding").unwrap_or("7bit");
    let decoded = decode_cte(body, cte);
    let disposition = parse_disposition(header_first(headers, "content-disposition"));
    let filename = part_filename(&disposition, &ct);
    let is_text = ct.main.starts_with("text/");
    let is_attachment = disposition.main == "attachment" || (filename.is_some() && !is_text);

    if is_attachment {
        parts.attachments.push(AttachmentInfo {
            name: filename.filter(|s| !s.is_empty()).unwrap_or_else(|| "attachment".to_string()),
            content_type: ct.main.clone(),
            size_bytes: decoded.len(),
        });
        return;
    }

    if ct.main == "text/plain" {
        if parts.plain.is_none() {
            parts.plain = Some(decode_charset(&decoded, ct.param("charset")));
        }
    } else if ct.main == "text/html" && parts.html.is_none() {
        parts.html = Some(decode_charset(&decoded, ct.param("charset")));
    }
}

fn part_filename(disposition: &MimeType, ct: &MimeType) -> Option<String> {
    let pick = |m: &MimeType, plain: &str, star: &str| -> Option<String> {
        if let Some(v) = m.param(star) {
            let name = decode_rfc2231(v);
            if !name.trim().is_empty() {
                return Some(name.trim().to_string());
            }
        }
        m.param(plain).map(|v| decode_rfc2047(v).trim().to_string()).filter(|s| !s.is_empty())
    };
    pick(disposition, "filename", "filename*").or_else(|| pick(ct, "name", "name*"))
}

fn split_headers_body(bytes: &[u8]) -> (&[u8], &[u8]) {
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'\n' {
            return (&bytes[..pos], &bytes[pos + 1..]);
        }
        if bytes[pos] == b'\r' && pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
            return (&bytes[..pos], &bytes[pos + 2..]);
        }
        while pos < bytes.len() && bytes[pos] != b'\n' {
            pos += 1;
        }
        if pos < bytes.len() {
            pos += 1;
        }
    }
    (bytes, &[])
}

fn parse_headers(raw: &[u8]) -> Vec<(String, String)> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let start = pos;
        while pos < raw.len() && raw[pos] != b'\n' {
            pos += 1;
        }
        let mut end = pos;
        if end > start && raw[end - 1] == b'\r' {
            end -= 1;
        }
        let line = &raw[start..end];
        if pos < raw.len() {
            pos += 1;
        }
        if line.is_empty() {
            continue;
        }
        if line[0] == b' ' || line[0] == b'\t' {
            if let Some((_, value)) = entries.last_mut() {
                value.extend_from_slice(line);
            }
            continue;
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let name = decode_lossy(&line[..colon]).trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let value = line[colon + 1..].to_vec();
        entries.push((name, value));
    }
    entries
        .into_iter()
        .map(|(name, value)| (name, decode_lossy(&value).trim().to_string()))
        .collect()
}

/// UTF-8 when the bytes are valid, otherwise ISO-8859-1.
fn decode_lossy(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => latin1(bytes),
    }
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let charset = charset.unwrap_or("").trim().trim_matches('"').to_ascii_lowercase();
    if charset == "utf-8" || charset == "utf8" || charset.starts_with("utf-8-") || charset.starts_with("utf8-") {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => latin1(bytes),
    }
}

fn header_first<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn header_joined(headers: &[(String, String)], name: &str) -> String {
    let values: Vec<&str> = headers.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect();
    decode_rfc2047(&values.join(", "))
}

fn decode_rfc2047(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    let mut prev_encoded = false;
    while let Some((start, end, decoded)) = find_next_encoded(input, pos) {
        let between = &input[pos..start];
        if !(prev_encoded && between.trim().is_empty()) {
            out.push_str(between);
        }
        out.push_str(&decoded);
        pos = end;
        prev_encoded = true;
    }
    if pos < input.len() {
        let tail = &input[pos..];
        if !(prev_encoded && tail.trim().is_empty()) {
            out.push_str(tail);
        }
    }
    out
}

fn find_next_encoded(input: &str, from: usize) -> Option<(usize, usize, String)> {
    let bytes = input.as_bytes();
    let mut i = from;
    while i + 1 < bytes.len() {
        if bytes[i] == b'=' && bytes[i + 1] == b'?' {
            if let Some((decoded, len)) = decode_encoded_word_at(&bytes[i..]) {
                return Some((i, i + len, decoded));
            }
        }
        i += 1;
    }
    None
}

fn decode_encoded_word_at(bytes: &[u8]) -> Option<(String, usize)> {
    if bytes.len() < 6 || &bytes[..2] != b"=?" {
        return None;
    }
    let q1 = find_byte(bytes, b'?', 2)?;
    if q1 == 2 {
        return None;
    }
    let q2 = find_byte(bytes, b'?', q1 + 1)?;
    if q2 == q1 + 1 {
        return None;
    }
    let payload_start = q2 + 1;
    let end_rel = find_pair(&bytes[payload_start..], b'?', b'=')?;
    let payload = &bytes[payload_start..payload_start + end_rel];
    let total = payload_start + end_rel + 2;

    let charset_raw = String::from_utf8_lossy(&bytes[2..q1]);
    let charset = charset_raw.split('*').next().unwrap_or("").trim().to_ascii_lowercase();
    if charset.is_empty() {
        return None;
    }
    let encoding = bytes[q1 + 1..q2].trim_ascii().to_ascii_lowercase();
    let decoded = match encoding.as_slice() {
        b"b" => {
            if !payload.iter().all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\r' | b'\n' | b' ' | b'\t')) {
                return None;
            }
            decode_base64(payload)
        }
        b"q" => decode_q_payload(payload),
        _ => return None,
    };
    Some((decode_charset(&decoded, Some(&charset)), total))
}

fn decode_q_payload(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' => {
                if i + 2 < bytes.len()
                    && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
                {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'=');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    out
}

fn decode_rfc2231(value: &str) -> String {
    let mut pieces = value.splitn(3, '\'');
    let charset = pieces.next().unwrap_or("");
    if let (Some(_lang), Some(encoded)) = (pieces.next(), pieces.next()) {
        let bytes = percent_decode(encoded.as_bytes());
        return decode_charset(&bytes, Some(charset)).trim().to_string();
    }
    decode_rfc2047(value)
}

fn percent_decode(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn decode_cte(body: &[u8], cte: &str) -> Vec<u8> {
    let encoding = cte.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match encoding.as_str() {
        "base64" => decode_base64(body),
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_vec(),
    }
}

fn decode_base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len().saturating_mul(3) / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input {
        let Some(value) = base64_val(b) else {
            continue;
        };
        acc = ((acc << 6) | value as u32) & 0xffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits).saturating_sub(1);
        }
    }
    out
}

fn base64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0usize;
    while i < input.len() {
        let b = input[i];
        if b == b'=' {
            if i + 1 < input.len() && input[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < input.len() && input[i + 1] == b'\r' && input[i + 2] == b'\n' {
                i += 3;
                continue;
            }
            if i + 2 < input.len()
                && let (Some(hi), Some(lo)) = (hex_val(input[i + 1]), hex_val(input[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(b);
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_content_type(value: Option<&str>) -> MimeType {
    let (main, params) = parse_header_with_params(value.unwrap_or("text/plain"));
    let main = if main.contains('/') { main } else { "text/plain".to_string() };
    MimeType { main, params }
}

fn parse_disposition(value: Option<&str>) -> MimeType {
    let (main, params) = parse_header_with_params(value.unwrap_or(""));
    MimeType { main, params }
}

fn parse_header_with_params(value: &str) -> (String, Vec<(String, String)>) {
    let parts = split_params(value);
    let main = parts.first().map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
    let mut params = Vec::new();
    for part in parts.into_iter().skip(1) {
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let val = raw.trim();
        let val = if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
            unescape_quoted(&val[1..val.len() - 1])
        } else {
            val.to_string()
        };
        params.push((key, val));
    }
    (main, params)
}

fn split_params(value: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for c in value.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if in_quotes && c == '\\' {
            cur.push(c);
            escaped = true;
            continue;
        }
        if c == '"' {
            in_quotes = !in_quotes;
            cur.push(c);
            continue;
        }
        if c == ';' && !in_quotes {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    parts
}

fn unescape_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delimiter = format!("--{boundary}").into_bytes();
    let mut delimiters: Vec<(usize, usize, bool)> = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let line_start = pos;
        while pos < body.len() && body[pos] != b'\n' {
            pos += 1;
        }
        let mut line_end = pos;
        if line_end > line_start && body[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        let next_start = if pos < body.len() { pos + 1 } else { pos };
        let line = &body[line_start..line_end];
        if let Some(rest) = line.strip_prefix(delimiter.as_slice()) {
            let rest = trim_ascii_end(rest);
            let close = rest == b"--";
            if rest.is_empty() || close {
                delimiters.push((line_start, next_start, close));
            }
        }
        pos = next_start;
    }

    let mut parts = Vec::new();
    let mut current_start: Option<usize> = None;
    for (line_start, next_start, close) in delimiters {
        if let Some(start) = current_start.take() {
            let mut end = line_start;
            if end > start && body[end - 1] == b'\n' {
                end -= 1;
                if end > start && body[end - 1] == b'\r' {
                    end -= 1;
                }
            }
            parts.push(&body[start..end.max(start)]);
        }
        if close {
            break;
        }
        current_start = Some(next_start.min(body.len()));
    }
    if let Some(start) = current_start {
        parts.push(&body[start.min(body.len())..]);
    }
    parts
}

fn trim_ascii_end(mut bytes: &[u8]) -> &[u8] {
    while let Some(&last) = bytes.last() {
        if last == b' ' || last == b'\t' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

fn find_byte(bytes: &[u8], needle: u8, from: usize) -> Option<usize> {
    bytes.iter().enumerate().skip(from).find(|&(_, b)| *b == needle).map(|(i, _)| i)
}

fn find_pair(bytes: &[u8], first: u8, second: u8) -> Option<usize> {
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == first && bytes[i + 1] == second {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn strip_html(html: &str) -> String {
    let chars: Vec<char> = html.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if c == '<' {
            if starts_with_chars(&chars, i, "<!--") {
                i += 4;
                while i < n && !starts_with_chars(&chars, i, "-->") {
                    i += 1;
                }
                if i < n {
                    i += 3;
                }
                continue;
            }
            let tag_start = i + 1;
            let mut j = tag_start;
            while j < n && chars[j] != '>' {
                j += 1;
            }
            let closing = tag_start < n && chars[tag_start] == '/';
            let mut k = if closing { tag_start + 1 } else { tag_start };
            let mut name = String::new();
            while k < j && (chars[k].is_ascii_alphanumeric() || chars[k] == '-') {
                name.push(chars[k].to_ascii_lowercase());
                k += 1;
            }
            i = if j < n { j + 1 } else { n };
            if !closing && (name == "script" || name == "style") {
                i = find_closing_tag(&chars, i, &name);
                continue;
            }
            if is_block_tag(&name) {
                if !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            } else if matches!(name.as_str(), "td" | "th") && !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        if c == '&' {
            if let Some((decoded, consumed)) = decode_html_entity(&chars, i) {
                out.push(decoded);
                i += consumed;
            } else {
                out.push('&');
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    tidy_text(&out)
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "br" | "p"
            | "div"
            | "li"
            | "tr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "table"
            | "ul"
            | "ol"
            | "hr"
    )
}

fn starts_with_chars(chars: &[char], at: usize, pattern: &str) -> bool {
    let mut i = at;
    for pc in pattern.chars() {
        if i >= chars.len() || chars[i] != pc {
            return false;
        }
        i += 1;
    }
    true
}

fn find_closing_tag(chars: &[char], mut i: usize, name: &str) -> usize {
    while i < chars.len() {
        if chars[i] == '<' {
            let mut k = i + 1;
            if k < chars.len() && chars[k] == '/' {
                k += 1;
            }
            let mut matched = true;
            for nc in name.chars() {
                if k >= chars.len() || chars[k].to_ascii_lowercase() != nc {
                    matched = false;
                    break;
                }
                k += 1;
            }
            if matched {
                while k < chars.len() && chars[k] != '>' {
                    k += 1;
                }
                return if k < chars.len() { k + 1 } else { chars.len() };
            }
        }
        i += 1;
    }
    chars.len()
}

fn decode_html_entity(chars: &[char], start: usize) -> Option<(char, usize)> {
    let limit = (start + 16).min(chars.len());
    let mut semi = start + 1;
    while semi < limit && chars[semi] != ';' && chars[semi] != '&' && chars[semi] != '<' {
        semi += 1;
    }
    if semi >= limit || chars[semi] != ';' {
        return None;
    }
    let entity: String = chars[start + 1..semi].iter().collect();
    let decoded = if let Some(num) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        let value = u32::from_str_radix(num, 16).ok()?;
        if value == 0 {
            return None;
        }
        char::from_u32(value)?
    } else if let Some(num) = entity.strip_prefix('#') {
        let value = num.parse::<u32>().ok()?;
        if value == 0 {
            return None;
        }
        char::from_u32(value)?
    } else {
        match entity.as_str() {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            "nbsp" => ' ',
            _ => return None,
        }
    };
    Some((decoded, semi - start + 1))
}

fn tidy_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    for line in normalized.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_email_with_unfolded_headers() {
        let raw = concat!(
            "From: Alice <alice@example.com>\r\n",
            "To: Bob <bob@example.com>\r\n",
            "Cc: carol@example.com\r\n",
            "Subject: Hello\r\n",
            " world\r\n",
            "Date: Mon, 1 Jan 2024 10:00:00 +0000\r\n",
            "\r\n",
            "Body line 1\r\n",
            "Body line 2"
        );
        let email = parse(raw.as_bytes());
        assert_eq!(email.subject, "Hello world");
        assert_eq!(email.from, "Alice <alice@example.com>");
        assert_eq!(email.to, "Bob <bob@example.com>");
        assert_eq!(email.cc, "carol@example.com");
        assert_eq!(email.date, "Mon, 1 Jan 2024 10:00:00 +0000");
        assert_eq!(email.body, "Body line 1\r\nBody line 2");
        assert!(email.attachments.is_empty());
    }

    #[test]
    fn decodes_rfc2047_encoded_words() {
        let raw = concat!(
            "Subject: =?UTF-8?B?SGVsbG8=?= =?UTF-8?B?V29ybGQ=?=\r\n",
            "From: =?UTF-8?Q?Alice_Smith?= <alice@example.com>\r\n",
            "To: =?ISO-8859-1?Q?Caf=E9?= <cafe@example.com>\r\n",
            "\r\n",
            "body"
        );
        let email = parse(raw.as_bytes());
        assert_eq!(email.subject, "HelloWorld");
        assert_eq!(email.from, "Alice Smith <alice@example.com>");
        assert_eq!(email.to, "Café <cafe@example.com>");
        assert_eq!(email.body, "body");
    }

    #[test]
    fn multipart_with_attachment() {
        let raw = concat!(
            "Subject: Report\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=\"XYZ\"\r\n",
            "\r\n",
            "preamble\r\n",
            "--XYZ\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "Please see attached.\r\n",
            "--XYZ\r\n",
            "Content-Type: application/pdf; name=\"report.pdf\"\r\n",
            "Content-Disposition: attachment; filename=\"report.pdf\"\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "SGVsbG8gUERG\r\n",
            "--XYZ--\r\n"
        );
        let email = parse(raw.as_bytes());
        assert_eq!(email.body, "Please see attached.");
        assert_eq!(email.attachments.len(), 1);
        assert_eq!(email.attachments[0].name, "report.pdf");
        assert_eq!(email.attachments[0].content_type, "application/pdf");
        assert_eq!(email.attachments[0].size_bytes, 9);
    }

    #[test]
    fn quoted_printable_and_base64_bodies() {
        let qp = concat!(
            "Subject: QP\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "Hello=20world=21=\r\n Bye"
        );
        let email = parse(qp.as_bytes());
        assert_eq!(email.body, "Hello world! Bye");

        let b64 = concat!(
            "Subject: B64\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "SGVsbG8gd29ybGQ="
        );
        let email = parse(b64.as_bytes());
        assert_eq!(email.body, "Hello world");
    }

    #[test]
    fn multipart_prefers_plain_and_falls_back_to_html() {
        let both = concat!(
            "Content-Type: multipart/alternative; boundary=\"alt\"\r\n",
            "\r\n",
            "--alt\r\n",
            "Content-Type: text/html\r\n",
            "\r\n",
            "<p>HTML <b>version</b></p>\r\n",
            "--alt\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "Plain version\r\n",
            "--alt--\r\n"
        );
        assert_eq!(parse(both.as_bytes()).body, "Plain version");

        let only_html = concat!(
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<html><body><p>Hello &amp; <b>world</b></p></body></html>"
        );
        assert_eq!(parse(only_html.as_bytes()).body, "Hello & world");
    }

    #[test]
    fn malformed_and_hostile_input_never_panics() {
        let garbage = [0xff, 0xfe, 0x00, b'<', b'&', b';', b'=', b'?', b'\r', b'\n'];
        let email = parse(&garbage);
        assert!(email.body.is_empty() || !email.body.is_empty());

        let bad_header = b"Subject: \xff\xfe\r\nHeader without colon\r\n\r\nbody";
        let email = parse(bad_header);
        assert_eq!(email.subject.chars().count(), 2);

        let no_boundary = concat!(
            "Content-Type: multipart/mixed; boundary=\"\"\r\n\r\n",
            "Content-Type: text/plain\r\n\r\n",
            "ignored"
        );
        assert_eq!(parse(no_boundary.as_bytes()).body, "");

        let invalid_cte = concat!(
            "Content-Type: text/plain\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "!!!not base64!!!"
        );
        let _ = parse(invalid_cte.as_bytes());

        let mut nested = b"Content-Type: text/plain\r\n\r\nDeep".to_vec();
        for i in (0..12).rev() {
            let boundary = format!("b{i}");
            let mut head = format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n").into_bytes();
            head.extend_from_slice(&nested);
            head.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            nested = head;
        }
        let email = parse(&nested);
        assert_eq!(email.body, "");
    }
}
