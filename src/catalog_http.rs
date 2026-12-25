//! Shared strict HTTP helpers for the community theme, icon and language catalogs.
//!
//! Every catalog URL must be HTTPS with a valid hostname, except plain HTTP
//! loopback (`127.0.0.1` / `[::1]`) for local testing. Redirects are disabled.

use std::io::Read as _;
use std::time::Duration;

use sha2::{Digest as _, Sha256};

use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u32 = s.parse().ok()?;
    (1..=65535).contains(&port).then_some(port as u16)
}

fn valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Parses `scheme://host[:port]<path>` structurally. HTTP is accepted only for
/// exact loopback hosts (`127.0.0.1` or `[::1]`); HTTPS requires a valid host.
pub fn parse_origin(url: &str) -> Option<(Scheme, String, Option<u16>, &str)> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, after) = if let Some(rest) = url.strip_prefix("https://") {
        (Scheme::Https, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (Scheme::Http, rest)
    } else {
        return None;
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..end];
    let path_and_rest = &after[end..];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(bracket) = authority.strip_prefix('[') {
        let close = bracket.find(']')?;
        let inner = &bracket[..close];
        let parsed: std::net::Ipv6Addr = inner.parse().ok()?;
        let after_bracket = &bracket[close + 1..];
        let port = if after_bracket.is_empty() {
            None
        } else {
            let digits = after_bracket.strip_prefix(':')?;
            Some(parse_port(digits)?)
        };
        (format!("[{parsed}]"), port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return None;
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, digits)) => {
                if digits.contains(':') {
                    return None;
                }
                (host, Some(parse_port(digits)?))
            }
            None => (authority, None),
        };
        if !valid_hostname(host) {
            return None;
        }
        (host.to_ascii_lowercase(), port)
    };
    if scheme == Scheme::Http && host != "127.0.0.1" && host != "[::1]" {
        return None;
    }
    Some((scheme, host, port, path_and_rest))
}

/// A custom catalog URL may be HTTPS with any valid host, or HTTP only on loopback.
pub fn is_allowed_custom_url(url: &str) -> bool {
    parse_origin(url).is_some()
}

/// True when both URLs are structurally valid and share scheme, host and port.
pub fn same_origin(a: &str, b: &str) -> bool {
    let (Some((sa, ha, pa, _)), Some((sb, hb, pb, _))) = (parse_origin(a), parse_origin(b)) else {
        return false;
    };
    sa == sb && ha == hb && pa == pb
}

/// Validates a catalog item URL served from a custom catalog origin: the item
/// must share the catalog origin and name a safe single-component file with
/// `extension` (e.g. `.zip` or `.json`).
pub fn custom_catalog_file_url_allowed(url: &str, custom_catalog: &str, extension: &str) -> bool {
    if !same_origin(url, custom_catalog) {
        return false;
    }
    let Some((_, _, _, rest)) = parse_origin(url) else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    if !rest.starts_with('/')
        || !rest.ends_with(extension)
        || rest.contains("..")
        || rest.contains('\\')
        || rest.contains('?')
        || rest.contains('#')
        || lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || rest.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    rest.rsplit('/').next().is_some_and(|name| name.len() > extension.len())
}

/// Builds a no-redirect HTTPS/HTTP agent with a global timeout and ring TLS provider.
pub fn agent(timeout: Duration) -> ureq::Agent {
    crate::util::ensure_tls_provider();
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .build()
        .into()
}

pub fn download_bytes(url: &str, max_bytes: u64, timeout: Duration) -> Result<Vec<u8>, String> {
    let mut resp = agent(timeout)
        .get(url)
        .header("User-Agent", &format!("FolderFox/{}", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err(tr("ответ превышает допустимый размер").into());
    }
    Ok(out)
}

pub fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_origins_and_rejects_spoofed_or_malformed_urls() {
        assert_eq!(
            parse_origin("https://Example.COM:443/x.json"),
            Some((Scheme::Https, "example.com".to_string(), Some(443), "/x.json"))
        );
        assert_eq!(
            parse_origin("http://127.0.0.1:8080/x.json").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "127.0.0.1".to_string(), Some(8080)))
        );
        assert_eq!(
            parse_origin("http://[::1]:8080/x.json").map(|(s, h, p, _)| (s, h, p)),
            Some((Scheme::Http, "[::1]".to_string(), Some(8080)))
        );
        for bad in [
            "http://127.0.0.1.evil.com/x.json",
            "http://127.0.0.1@evil.com/x.json",
            "http://127.0.0.1:99999/x.json",
            "http://127.0.0.1:0/x.json",
            "http://127.0.0.1:/x.json",
            "http://127.0.0.2/x.json",
            "http://localhost/x.json",
            "http://[::2]/x.json",
            "https://user@example.com/x.json",
            "https://example.com:abc/x.json",
            "ftp://example.com/x.json",
            "https:///x.json",
            "https://example.com/a b.json",
        ] {
            assert!(!is_allowed_custom_url(bad), "{bad} should be rejected");
        }
    }

    #[test]
    fn same_origin_and_custom_catalog_files_are_strict() {
        let custom = "http://127.0.0.1:8080/index.json";
        assert!(same_origin("http://127.0.0.1:8080/themes/a.json", custom));
        assert!(!same_origin("http://127.0.0.1.evil.com/themes/a.json", custom));
        assert!(!same_origin("http://127.0.0.1:9090/themes/a.json", custom));
        assert!(custom_catalog_file_url_allowed("http://127.0.0.1:8080/themes/a.json", custom, ".json"));
        assert!(!custom_catalog_file_url_allowed("http://127.0.0.1:8080/../a.json", custom, ".json"));
        assert!(!custom_catalog_file_url_allowed("http://127.0.0.1:8080/.json", custom, ".json"));
    }
}
