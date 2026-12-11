//! Reads ~/.ssh/config: concrete `Host` aliases with their HostName, User
//! and Port, for the connect form, address completion and `sftp://alias`.

#![cfg_attr(windows, allow(dead_code))]

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_DEPTH: usize = 5;
const MAX_FILES: usize = 64;
const MAX_HOSTS: usize = 2000;
const MAX_FILE_SIZE: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// Informational only.
    pub identity_file: Option<String>,
    /// The block sets options we do not model (ProxyJump, IdentityFile, ...):
    /// ssh must resolve the alias itself, so URIs are not rewritten.
    pub has_extra: bool,
    /// The block sets ProxyJump or ProxyCommand: the host cannot be reached
    /// directly.
    pub needs_proxy: bool,
    /// Value of ProxyJump: `[user@]host[:port]`, several with commas. None
    /// with `needs_proxy` = a ProxyCommand, which only ssh itself can run.
    pub jump: Option<String>,
}

type Stamp = Vec<(PathBuf, Option<SystemTime>)>;
static CACHE: Mutex<Option<(Stamp, Vec<SshHost>)>> = Mutex::new(None);

fn ssh_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh"))
}

fn stamp_current(stamp: &Stamp) -> bool {
    stamp.iter().all(|(p, t)| std::fs::metadata(p).and_then(|m| m.modified()).ok() == *t)
}

/// Concrete hosts of ~/.ssh/config (cached; re-read when a file changes).
pub fn hosts() -> Vec<SshHost> {
    let Ok(mut cache) = CACHE.lock() else { return Vec::new() };
    if let Some((stamp, hosts)) = cache.as_ref()
        && stamp_current(stamp) {
            return hosts.clone();
        }
    let Some(dir) = ssh_dir() else { return Vec::new() };
    let main = dir.join("config");
    let mut files = Vec::new();
    let mut out = Vec::new();
    load_file(&main, &dir, 0, &mut out, &mut files);
    if files.is_empty() {
        files.push((main, None));
    }
    *cache = Some((files, out.clone()));
    out
}

fn load_file(path: &Path, base: &Path, depth: usize, out: &mut Vec<SshHost>, files: &mut Stamp) {
    if files.len() >= MAX_FILES {
        return;
    }
    let meta = std::fs::metadata(path).ok();
    files.push((path.to_path_buf(), meta.as_ref().and_then(|m| m.modified().ok())));
    let Some(meta) = meta else { return };
    if !meta.is_file() || meta.len() > MAX_FILE_SIZE {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let mut include = |pattern: &str, out: &mut Vec<SshHost>, files: &mut Stamp| {
        if depth + 1 > MAX_DEPTH {
            return;
        }
        for p in expand_include(pattern, base) {
            load_file(&p, base, depth + 1, out, files);
        }
    };
    parse(&text, out, files, &mut include);
}

/// Parses config text; `include` is called for every Include argument.
fn parse(
    text: &str,
    out: &mut Vec<SshHost>,
    files: &mut Stamp,
    include: &mut dyn FnMut(&str, &mut Vec<SshHost>, &mut Stamp),
) {
    // Indexes into `out` of the current Host block; empty in Match blocks.
    let mut cur: Vec<usize> = Vec::new();
    let mut seen: Vec<(usize, u8)> = Vec::new(); // (host index, key bit): first value wins
    for line in text.lines() {
        let Some((key, value)) = split_line(line) else { continue };
        match key.as_str() {
            "include" => {
                for arg in tokens(&value) {
                    include(&arg, out, files);
                }
            }
            "host" => {
                cur.clear();
                for pat in tokens(&value) {
                    if pat.contains(['*', '?', '!']) {
                        continue;
                    }
                    if let Some(existing) = out.iter().position(|h| h.alias == pat) {
                        cur.push(existing);
                        continue;
                    }
                    if out.len() >= MAX_HOSTS {
                        continue;
                    }
                    out.push(SshHost {
                        alias: pat.clone(),
                        hostname: pat,
                        user: None,
                        port: None,
                        identity_file: None,
                        has_extra: false,
                        needs_proxy: false,
                        jump: None,
                    });
                    cur.push(out.len() - 1);
                }
            }
            "match" => cur.clear(),
            "hostname" | "user" | "port" | "identityfile" => {
                if key == "identityfile" {
                    for &i in &cur {
                        out[i].has_extra = true;
                    }
                }
                let Some(v) = tokens(&value).into_iter().next() else { continue };
                let bit = match key.as_str() {
                    "hostname" => 1,
                    "user" => 2,
                    "port" => 4,
                    _ => 8,
                };
                for &i in &cur {
                    if seen.contains(&(i, bit)) {
                        continue;
                    }
                    seen.push((i, bit));
                    let h = &mut out[i];
                    match bit {
                        1 => h.hostname = v.replace("%h", &h.alias),
                        2 => h.user = Some(v.clone()),
                        4 => h.port = v.parse().ok(),
                        _ => h.identity_file = Some(v.clone()),
                    }
                }
            }
            _ => {
                let proxy = matches!(key.as_str(), "proxyjump" | "proxycommand");
                for &i in &cur {
                    out[i].has_extra = true;
                    // The first of the two wins, "none" included.
                    if proxy && !seen.contains(&(i, 16)) {
                        seen.push((i, 16));
                        out[i].needs_proxy = !value.trim().eq_ignore_ascii_case("none");
                        out[i].jump = (out[i].needs_proxy && key == "proxyjump").then(|| value.trim().to_string());
                    }
                }
            }
        }
    }
}

/// "Key value", "Key=value", "Key = value" → (lowercase key, value).
fn split_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..idx].to_ascii_lowercase();
    let mut rest = line[idx..].trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        rest = r.trim_start();
    }
    Some((key, rest.trim().to_string()))
}

/// Whitespace-separated words with "double quotes" and a trailing comment cut.
fn tokens(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            '#' if !quoted && !has => break,
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// `*` and `?` wildcard match (iterative, no exponential backtracking).
#[cfg(test)]
fn wild(pat: &[char], text: &[char]) -> bool {
    let p: String = pat.iter().collect();
    let t: String = text.iter().collect();
    crate::util::glob_match(&p, &t)
}

/// Files an Include argument names: relative to ~/.ssh, `~` allowed, `*`/`?`
/// in any path component.
fn expand_include(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let full = if let Some(rest) = pattern.strip_prefix("~/") {
        dirs::home_dir().map(|h| h.join(rest)).unwrap_or_default()
    } else if Path::new(pattern).is_absolute() {
        PathBuf::from(pattern)
    } else {
        base.join(pattern)
    };
    let mut results = vec![PathBuf::new()];
    for comp in full.components() {
        let name = comp.as_os_str().to_string_lossy().to_string();
        let mut next = Vec::new();
        for r in &results {
            if name.contains(['*', '?']) {
                let Ok(rd) = std::fs::read_dir(if r.as_os_str().is_empty() { Path::new(".") } else { r }) else {
                    continue;
                };
                let mut found: Vec<PathBuf> = rd
                    .flatten()
                    .filter(|e| crate::util::glob_match(&name, &e.file_name().to_string_lossy()))
                    .map(|e| e.path())
                    .collect();
                found.sort();
                next.extend(found.into_iter().take(MAX_FILES));
            } else {
                next.push(r.join(comp.as_os_str()));
            }
        }
        results = next;
        results.truncate(MAX_FILES);
    }
    results.retain(|p| p.is_file());
    results
}

/// Aliases starting with `prefix` (then containing it), case-insensitive.
pub fn complete(prefix: &str) -> Vec<SshHost> {
    let p = prefix.to_lowercase();
    let (mut starts, mut contains) = (Vec::new(), Vec::new());
    for h in hosts() {
        let a = h.alias.to_lowercase();
        if a.starts_with(&p) {
            starts.push(h);
        } else if a.contains(&p) {
            contains.push(h);
        }
    }
    starts.extend(contains);
    starts
}

/// `sftp://alias/path` → `sftp://user@hostname:port/path` when the host is
/// an alias of `hosts`; None when nothing changes.
pub fn rewrite_uri(uri: &str, hosts: &[SshHost]) -> Option<String> {
    let (scheme, rest) = uri.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("sftp") && !scheme.eq_ignore_ascii_case("ssh") {
        return None;
    }
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let (user_part, hostport) = match auth.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, auth),
    };
    // Aliases are plain names: skip IPv6 literals; keep an explicit port.
    if hostport.starts_with('[') {
        return None;
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p.to_string())),
        _ => (hostport, None),
    };
    let entry = hosts.iter().find(|h| h.alias == host)?;
    if entry.has_extra || !valid_hostname(&entry.hostname) {
        return None;
    }
    let user = user_part.map(str::to_string).or_else(|| entry.user.as_deref().map(encode_userinfo));
    let port = port.or_else(|| entry.port.map(|p| p.to_string()));
    let mut out = format!("{scheme}://");
    if let Some(u) = user {
        out.push_str(&u);
        out.push('@');
    }
    if entry.hostname.contains(':') {
        out.push_str(&format!("[{}]", entry.hostname));
    } else {
        out.push_str(&entry.hostname);
    }
    if let Some(p) = port {
        out.push(':');
        out.push_str(&p);
    }
    out.push_str(path);
    (out != uri).then_some(out)
}

/// A host name or IP literal safe to put into a URI authority.
fn valid_hostname(h: &str) -> bool {
    if h.is_empty() || h.len() > 255 || h.starts_with('-') {
        return false;
    }
    if h.contains(':') {
        // IPv6 literal (no brackets, no zone id).
        return h.parse::<std::net::Ipv6Addr>().is_ok();
    }
    h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Percent-encodes everything but unreserved characters.
pub fn encode_userinfo(s: &str) -> String {
    encode(s, false)
}

/// Percent-encodes a path, keeping `/`.
pub fn encode_path(s: &str) -> String {
    encode(s, true)
}

fn encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(text: &str) -> Vec<SshHost> {
        let mut out = Vec::new();
        let mut files = Vec::new();
        parse(text, &mut out, &mut files, &mut |_, _, _| {});
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("folderfox-ssh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_blocks_and_forms() {
        let hosts = parse_text(
            "# comment\nHost web db\n  HostName=10.0.0.5\n  user = deploy\n  Port 2222\n  IdentityFile ~/.ssh/id\n\
             Host *\n  User nobody\nHost *.corp !bad ok?\nHost nas\n  HOSTNAME nas.local\n",
        );
        let names: Vec<_> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, ["web", "db", "nas"]);
        assert_eq!(hosts[0].hostname, "10.0.0.5");
        assert_eq!(hosts[1].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[1].port, Some(2222));
        assert_eq!(hosts[2].hostname, "nas.local");
        assert_eq!(hosts[2].user, None);
    }

    #[test]
    fn first_value_wins_and_match_ends_block() {
        let hosts = parse_text("Host a\n User one\n User two\nMatch host a\n User three\n");
        assert_eq!(hosts[0].user.as_deref(), Some("one"));
    }

    #[test]
    fn includes_relative_with_glob() {
        let dir = scratch("inc");
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(dir.join("conf.d/a.conf"), "Host inc1\n HostName 1.1.1.1\n").unwrap();
        std::fs::write(dir.join("conf.d/b.conf"), "Host inc2\n Port 22\n").unwrap();
        std::fs::write(dir.join("config"), "Include conf.d/*.conf\nHost top\n").unwrap();
        let mut out = Vec::new();
        let mut files = Vec::new();
        load_file(&dir.join("config"), &dir, 0, &mut out, &mut files);
        let _ = std::fs::remove_dir_all(&dir);
        let names: Vec<_> = out.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, ["inc1", "inc2", "top"]);
        assert_eq!(out[0].hostname, "1.1.1.1");
    }

    #[test]
    fn include_depth_is_limited() {
        let dir = scratch("loop");
        std::fs::write(dir.join("config"), "Host x\nInclude config\n").unwrap();
        let mut out = Vec::new();
        let mut files = Vec::new();
        load_file(&dir.join("config"), &dir, 0, &mut out, &mut files);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.len() <= MAX_DEPTH + 1);
    }

    #[test]
    fn rewrites_alias_uri() {
        let hosts = parse_text("Host web\n HostName 10.0.0.5\n User deploy\n Port 2222\n");
        assert_eq!(
            rewrite_uri("sftp://web/home/me", &hosts).as_deref(),
            Some("sftp://deploy@10.0.0.5:2222/home/me")
        );
        assert_eq!(rewrite_uri("sftp://root@web:22/", &hosts).as_deref(), Some("sftp://root@10.0.0.5:22/"));
        assert_eq!(rewrite_uri("sftp://other/x", &hosts), None);
        assert_eq!(rewrite_uri("smb://web/x", &hosts), None);
    }

    #[test]
    fn no_rewrite_with_extra_options_or_bad_host() {
        let hosts = parse_text("Host a\n ProxyJump u@b:2, c\nHost d\n ProxyJump none\n ProxyJump b\nHost e\n ProxyCommand nc\n ProxyJump b\n");
        let way: Vec<(bool, Option<&str>)> = hosts.iter().map(|h| (h.needs_proxy, h.jump.as_deref())).collect();
        assert_eq!(way, [(true, Some("u@b:2, c")), (false, None), (true, None)]);
        let hosts = parse_text("Host j\n HostName 10.0.0.5\n ProxyJump bastion\nHost k\n HostName 1.1.1.1\n IdentityFile ~/k\nHost b\n HostName evil/x@y\nHost v\n HostName ::1\n");
        assert_eq!(rewrite_uri("sftp://j/x", &hosts), None);
        assert_eq!(rewrite_uri("sftp://k/x", &hosts), None);
        assert_eq!(rewrite_uri("sftp://b/x", &hosts), None);
        assert_eq!(rewrite_uri("sftp://v/x", &hosts).as_deref(), Some("sftp://[::1]/x"));
    }

    #[test]
    fn wild_is_linear() {
        let pat: Vec<char> = "*a".repeat(40).chars().chain(['b']).collect();
        let text: Vec<char> = "a".repeat(5000).chars().collect();
        assert!(!wild(&pat, &text));
        assert!(wild(&['a', '*', '?'], &['a', 'x', 'y']));
    }

    #[test]
    fn encodes() {
        assert_eq!(encode_userinfo("a b@c"), "a%20b%40c");
        assert_eq!(encode_path("/my dir/ф"), "/my%20dir/%D1%84");
    }
}
