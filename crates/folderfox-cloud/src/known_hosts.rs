//! OpenSSH `known_hosts` matching and recording (pure logic, no network).
//!
//! Understands plain names, `[host]:port`, hashed names (`|1|salt|hash`),
//! comma lists, `*` / `?` wildcards, `!` negation and the `@revoked` marker.
//! `@cert-authority` lines are ignored (certificates are not trusted here).

use std::path::{Path, PathBuf};

use base64::Engine as _;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha1::Sha1;

/// What the file says about a server key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyState {
    /// The same key is recorded for this host.
    Known,
    /// Nothing is recorded for this host.
    Unknown,
    /// A key of the same type is recorded for this host, but a different one
    /// (1-based line of the first). A key of a type that is not recorded at
    /// all is `Unknown`, like OpenSSH treats it.
    Changed { line: usize },
    /// The key is marked `@revoked`.
    Revoked { line: usize },
}

/// The name a host is recorded under: `host` on port 22, else `[host]:port`.
pub fn host_pattern(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// Linear-time shell-style match of `pat` (`*`, `?`) against `text`, case-insensitive.
fn glob(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut backtrack) = (None::<usize>, 0usize);
    while ti < text.len() {
        if pi < pat.len() && (pat[pi] == b'?' || pat[pi].eq_ignore_ascii_case(&text[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            backtrack = ti;
        } else if let Some(s) = star {
            pi = s + 1;
            backtrack += 1;
            ti = backtrack;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

fn hashed_match(entry: &str, name: &str) -> bool {
    let mut parts = entry.split('|').skip(2);
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else { return false };
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(salt), Ok(hash)) = (b64.decode(salt), b64.decode(hash)) else { return false };
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else { return false };
    mac.update(name.as_bytes());
    mac.verify_slice(&hash).is_ok()
}

/// Whether the host field of a line (comma list) covers `name`.
fn hosts_match(field: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let mut hit = false;
    for entry in field.split(',') {
        if let Some(neg) = entry.strip_prefix('!') {
            if glob(neg.as_bytes(), name.as_bytes()) {
                return false;
            }
        } else if entry.starts_with("|1|") {
            hit |= hashed_match(entry, &name);
        } else {
            hit |= glob(entry.as_bytes(), name.as_bytes());
        }
    }
    hit
}

/// Looks `host:port` with key (`key_type`, base64 `key_b64`) up in the text of
/// a known_hosts file.
pub fn check(file: &str, host: &str, port: u16, key_type: &str, key_b64: &str) -> HostKeyState {
    let name = host_pattern(host, port);
    let mut changed: Option<usize> = None;
    let mut known = false;
    for (i, raw) in file.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.split_whitespace();
        let mut first = f.next().unwrap_or("");
        let marker = first.starts_with('@').then(|| first.to_string());
        if marker.is_some() {
            first = f.next().unwrap_or("");
        }
        let (Some(kt), Some(kb)) = (f.next(), f.next()) else { continue };
        if marker.as_deref() == Some("@cert-authority") {
            continue;
        }
        let same = kt == key_type && kb == key_b64;
        // A revoked key is refused whatever host pattern the line carries.
        if marker.as_deref() == Some("@revoked") {
            if same {
                return HostKeyState::Revoked { line: i + 1 };
            }
            continue;
        }
        if !hosts_match(first, &name) {
            continue;
        }
        if same {
            known = true;
        } else if kt == key_type {
            changed.get_or_insert(i + 1);
        }
    }
    if known {
        HostKeyState::Known
    } else if let Some(line) = changed {
        HostKeyState::Changed { line }
    } else {
        HostKeyState::Unknown
    }
}

/// Key types recorded (not revoked, not CA) for `host:port`, in file order.
pub fn recorded_types(file: &str, host: &str, port: u16) -> Vec<String> {
    let name = host_pattern(host, port);
    let mut out: Vec<String> = Vec::new();
    for raw in file.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.split_whitespace();
        let first = f.next().unwrap_or("");
        if first.starts_with('@') {
            continue;
        }
        let (Some(kt), Some(_)) = (f.next(), f.next()) else { continue };
        if hosts_match(first, &name) && !out.iter().any(|t| t == kt) {
            out.push(kt.to_string());
        }
    }
    out
}

/// `~/.ssh/known_hosts` (`%USERPROFILE%` on Windows).
pub fn default_path() -> Option<PathBuf> {
    if cfg!(test) {
        // Tests leave the keys of the user alone.
        return Some(std::env::temp_dir().join(format!("folderfox-known-hosts-{}", std::process::id())));
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".ssh").join("known_hosts"))
}

/// The line recorded for a newly trusted key.
pub fn record_line(host: &str, port: u16, key_type: &str, key_b64: &str) -> String {
    format!("{} {key_type} {key_b64}\n", host_pattern(host, port))
}

fn valid_host_token(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with(['@', '!'])
        && !host.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | '*' | '?' | '[' | ']' | '|'))
}

fn valid_field_token(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Appends a trusted key to `path` (created with its folder if needed).
pub fn append(path: &Path, host: &str, port: u16, key_type: &str, key_b64: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    if !valid_host_token(host) || !valid_field_token(key_type) || !valid_field_token(key_b64) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid known_hosts entry"));
    }
    if let Some(dir) = path.parent()
        && !dir.exists() {
            std::fs::create_dir_all(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
    let mut text = String::new();
    if std::fs::read_to_string(path).is_ok_and(|t| !t.is_empty() && !t.ends_with('\n')) {
        text.push('\n');
    }
    text.push_str(&record_line(host, port, key_type, key_b64));
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const K1: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const K2: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    #[test]
    fn rejects_injected_hosts_and_handles_glob_linearly() {
        let tmp = std::env::temp_dir().join(format!("ff-kh-sec-{}", std::process::id()));
        assert!(append(&tmp, "evil.com\n@cert-authority *", 22, "ssh-ed25519", K1).is_err());
        assert!(append(&tmp, "@cert-authority", 22, "ssh-ed25519", K1).is_err());
        assert!(append(&tmp, "*.evil.com", 22, "ssh-ed25519", K1).is_err());
        assert!(append(&tmp, "a,b", 22, "ssh-ed25519", K1).is_err());
        // Pathological multi-star pattern completes instantaneously in linear time.
        let pat = b"*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*a*b";
        let text = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        assert!(!glob(pat, text));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn plain_port_and_wildcards() {
        let f = format!("example.org,10.0.0.1 ssh-ed25519 {K1}\n[host.lan]:2222 ssh-ed25519 {K1}\n*.corp.example ssh-ed25519 {K1}\n");
        assert_eq!(check(&f, "example.org", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "EXAMPLE.org", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "host.lan", 2222, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "host.lan", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
        assert_eq!(check(&f, "a.corp.example", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "other.org", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
    }

    #[test]
    fn a_different_key_of_the_same_type_is_a_change() {
        let f = format!("# comment\n\nexample.org ssh-ed25519 {K1}\n");
        assert_eq!(check(&f, "example.org", 22, "ssh-ed25519", K2), HostKeyState::Changed { line: 3 });
        // A type that is not recorded for the host is a first contact, not a change.
        assert_eq!(check(&f, "example.org", 22, "ssh-rsa", K2), HostKeyState::Unknown);
        assert_eq!(recorded_types(&f, "example.org", 22), vec!["ssh-ed25519".to_string()]);
        assert!(recorded_types(&f, "other.org", 22).is_empty());
        // Any matching line is enough.
        let f2 = format!("example.org ssh-ed25519 {K2}\nexample.org ssh-ed25519 {K1}\n");
        assert_eq!(check(&f2, "example.org", 22, "ssh-ed25519", K1), HostKeyState::Known);
    }

    #[test]
    fn negation_revoked_and_garbage() {
        let f = format!("*.example,!bad.example ssh-ed25519 {K1}\n@revoked old.example ssh-ed25519 {K2}\n@cert-authority * ssh-ed25519 {K1}\nbroken\n");
        assert_eq!(check(&f, "good.example", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "bad.example", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
        assert_eq!(check(&f, "old.example", 22, "ssh-ed25519", K2), HostKeyState::Revoked { line: 2 });
        // A revoked line applies to any host name.
        let r = format!("@revoked other.example ssh-ed25519 {K2}\n");
        assert_eq!(check(&r, "unrelated.test", 22, "ssh-ed25519", K2), HostKeyState::Revoked { line: 1 });
        // A CA line never makes a host known.
        assert_eq!(check(&f, "zzz.test", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
    }

    #[test]
    fn hashed_names_match() {
        // |1|salt|hash for "example.org" computed with the same HMAC-SHA1 rule.
        let b64 = base64::engine::general_purpose::STANDARD;
        let salt = b"0123456789abcdefghij";
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(b"example.org");
        let hash = mac.finalize().into_bytes();
        let f = format!("|1|{}|{} ssh-ed25519 {K1}\n", b64.encode(salt), b64.encode(hash));
        assert_eq!(check(&f, "example.org", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f, "example.com", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
    }

    #[test]
    fn malformed_lines_and_host_pattern_edges() {
        assert_eq!(host_pattern("Host.Example", 22), "host.example");
        assert_eq!(host_pattern("", 22), "");
        assert_eq!(host_pattern("H", 0), "[h]:0");
        let f = format!(
            "@revoked\r\n@cert-authority * ssh-ed25519 {K1}\r\n|1|???|??? ssh-ed25519 {K1}\r\n\
             |222|a|b ssh-ed25519 {K1}\r\nexample.org ssh-ed25519\r\n  # comment\r\nnot-a-host-only\r\n"
        );
        assert_eq!(check(&f, "example.org", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
        assert!(recorded_types(&f, "example.org", 22).is_empty());
        let f2 = format!("h?st.lan,*.LAN ssh-ed25519 {K1}\n");
        assert_eq!(check(&f2, "host.lan", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f2, "HOST.LAN", 22, "ssh-ed25519", K1), HostKeyState::Known);
        assert_eq!(check(&f2, "host.lanx", 22, "ssh-ed25519", K1), HostKeyState::Unknown);
        let tmp = std::env::temp_dir().join(format!("ff-kh-tokens-{}", std::process::id()));
        assert!(append(&tmp, "host", 22, "ssh ed25519", K1).is_err());
        assert!(append(&tmp, "host", 22, "ssh-ed25519", "").is_err());
        assert!(append(&tmp, "host name", 22, "ssh-ed25519", K1).is_err());
        assert!(!tmp.exists());
    }

    #[test]
    fn recording_formats_and_appends() {
        assert_eq!(record_line("Host.Example", 22, "ssh-ed25519", K1), format!("host.example ssh-ed25519 {K1}\n"));
        assert_eq!(record_line("h", 2200, "ssh-rsa", "X"), "[h]:2200 ssh-rsa X\n");
        let dir = std::env::temp_dir().join(format!("folderfox-kh-{}", std::process::id()));
        let path = dir.join("known_hosts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "a ssh-rsa Y").unwrap();
        append(&path, "b", 22, "ssh-ed25519", K1).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("a ssh-rsa Y\nb ssh-ed25519 {K1}\n"));
        assert_eq!(check(&text, "b", 22, "ssh-ed25519", K1), HostKeyState::Known);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
