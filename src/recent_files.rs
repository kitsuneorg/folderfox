//! Recently used files of the freedesktop desktop (`recently-used.xbel`, the
//! list GTK and KDE apps share): the "recent:///" folder lists it, and files
//! opened from FolderFox are added to it. Read and written directly, so it works
//! without GVfs.

use crate::fs::Entry;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The "Недавние" location.
pub const URI: &str = "recent:///";
/// Most items listed.
const MAX_ITEMS: usize = 500;
/// The file is skipped when larger: it is a few hundred KB normally.
const MAX_FILE: u64 = 16 << 20;

pub fn is_recent(path: &Path) -> bool {
    path.to_str().is_some_and(|s| s.trim_end_matches('/') == "recent:")
}

fn xbel() -> Option<PathBuf> {
    dirs::data_dir().map(|d| d.join("recently-used.xbel"))
}

/// One bookmark: the file and when it was last used.
#[derive(Debug, PartialEq)]
struct Item {
    path: PathBuf,
    used: Option<SystemTime>,
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|v| v as u8)
}

/// `file:///a%20b` → `/a b`; other schemes give None.
fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path`: the path part.
    let rest = if rest.starts_with('/') { rest } else { &rest[rest.find('/')?..] };
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
    }
    #[cfg(not(unix))]
    {
        Some(PathBuf::from(String::from_utf8_lossy(&out).into_owned()))
    }
}

/// `2026-12-03T10:20:30.123456Z` → time (fractions dropped).
fn parse_time(s: &str) -> Option<SystemTime> {
    let s = s.trim();
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec;
    u64::try_from(secs).ok().map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

fn format_time(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// The file bookmarks of an xbel document, most recently used first.
fn parse(xml: &str) -> Vec<Item> {
    use quick_xml::Reader;
    use quick_xml::events::Event;
    let mut r = Reader::from_str(xml);
    let mut items = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.local_name().as_ref() == "bookmark" => {
                let get = |name: &str| {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == name)
                        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.into_owned()))
                };
                let Some(path) = get("href").and_then(|h| uri_path(&h)) else { continue };
                // The newest of the times the entry carries.
                let used = [get("visited"), get("modified"), get("added")]
                    .into_iter()
                    .flatten()
                    .filter_map(|t| parse_time(&t))
                    .max();
                items.push(Item { path, used });
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    items.sort_by(|a, b| b.used.cmp(&a.used));
    items
}

/// The xbel text; `Ok(None)` when there is no file yet. Any other failure
/// (too large, not UTF-8, unreadable) is an error, so the file is never
/// rewritten from scratch over entries that could not be read.
fn read_xbel() -> io::Result<Option<String>> {
    let path = xbel().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    match std::fs::metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(m) if m.len() > MAX_FILE => return Err(io::ErrorKind::InvalidData.into()),
        Ok(_) => {}
    }
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

/// The "recent:///" folder: files that still exist, newest first, each with
/// its own folder (as search results carry it).
pub fn list() -> io::Result<Vec<Entry>> {
    Ok(entries(&read_xbel().ok().flatten().unwrap_or_default()))
}

fn entries(xml: &str) -> Vec<Entry> {
    let items = parse(xml);
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.path.clone()))
        .filter_map(|i| {
            let meta = std::fs::metadata(&i.path).ok()?;
            let name = i.path.file_name()?.to_string_lossy().into_owned();
            let dir = i.path.parent()?.to_path_buf();
            let used = i.used.or(meta.modified().ok());
            let mut e = Entry::new(name.clone(), meta.is_dir(), name.starts_with('.'), meta.len(), used);
            e.set_dir(dir);
            Some(e)
        })
        .take(MAX_ITEMS)
        .collect()
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// `file://` URI with everything but unreserved characters and `/` escaped.
fn path_uri(path: &Path) -> String {
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        let _ = bytes;
        path.as_os_str().as_bytes().to_vec()
    };
    let mut out = String::from("file://");
    for b in bytes {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The xbel text with `path` marked as used now: an existing bookmark gets
/// new `modified`/`visited` times, a new one is added. Other entries and
/// what other apps keep in them are left as they are. None when the text
/// is not something this can edit safely: then the file is left alone.
fn with_item(xml: Option<&str>, path: &Path, mime: &str, now: SystemTime) -> Option<String> {
    let href = path_uri(path);
    let stamp = format_time(now);
    let empty = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\"\n      xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n      xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\"\n>\n</xbel>\n";
    let mut xml = match xml {
        Some(x) if x.contains("</xbel>") => x.to_string(),
        Some(_) => return None,
        None => empty.to_string(),
    };
    let key = format!("href=\"{}\"", escape(&href));
    if let Some(at) = xml.find(&key) {
        // Update the times inside this <bookmark ...> start tag only.
        let start = xml[..at].rfind("<bookmark")?;
        let end = at + xml[at..].find('>')?;
        // A `>` inside a value or single-quoted values: not edited by hand.
        let raw = &xml[start..end];
        if raw.contains('\'') || raw.matches('"').count() % 2 != 0 {
            return None;
        }
        let mut tag = xml[start..end].trim_end_matches('/').to_string();
        let self_closing = xml[start..end].ends_with('/');
        for attr in ["modified", "visited"] {
            let needle = format!(" {attr}=\"");
            match tag.find(&needle) {
                Some(p) => {
                    let v = p + needle.len();
                    let close = v + tag[v..].find('"')?;
                    tag.replace_range(v..close, &stamp);
                }
                None => tag.push_str(&format!(" {attr}=\"{stamp}\"")),
            }
        }
        if self_closing {
            tag.push('/');
        }
        xml.replace_range(start..end, &tag);
        return Some(xml);
    }
    let entry = format!(
        "  <bookmark href=\"{href}\" added=\"{stamp}\" modified=\"{stamp}\" visited=\"{stamp}\">\n    <info>\n      <metadata owner=\"http://freedesktop.org\">\n        <mime:mime-type type=\"{mime}\"/>\n        <bookmark:applications>\n          <bookmark:application name=\"FolderFox\" exec=\"&apos;folderfox %u&apos;\" modified=\"{stamp}\" count=\"1\"/>\n        </bookmark:applications>\n      </metadata>\n    </info>\n  </bookmark>\n",
        href = escape(&href),
        mime = escape(mime),
    );
    let close = xml.rfind("</xbel>")?;
    xml.insert_str(close, &entry);
    Some(xml)
}

/// Marks `path` as recently used (Linux). Called after FolderFox opens a file;
/// failures are ignored: the list is a convenience.
pub fn add(path: &Path) {
    if !cfg!(target_os = "linux") || !path.is_absolute() || path.is_dir() {
        return;
    }
    // One read-modify-write at a time: opens in quick succession would
    // otherwise lose each other's entries.
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(file) = xbel() else { return };
        let Ok(old) = read_xbel() else { return };
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mime = crate::apps::ext_mime(&ext).map(|m| m.to_string()).unwrap_or_else(|| "application/octet-stream".into());
        let Some(new) = with_item(old.as_deref(), &path, &mime, SystemTime::now()) else { return };
        // Replace atomically: GTK apps read the file at any moment.
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = file.with_extension(format!("xbel.folderfox-{}-{seq}", std::process::id()));
        let written = std::fs::File::create(&tmp).and_then(|mut f| {
            use std::io::Write;
            f.write_all(new.as_bytes())?;
            f.sync_all()
        });
        if written.is_err() || std::fs::rename(&tmp, &file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0" xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks">
  <bookmark href="file:///tmp/a%20b.txt" added="2026-01-01T10:00:00Z" modified="2026-01-01T10:00:00Z" visited="2026-01-02T10:00:00.5Z">
    <info/>
  </bookmark>
  <bookmark href="file:///tmp/new.pdf" added="2026-03-01T10:00:00Z" modified="2026-03-01T10:00:00Z" visited="2026-03-01T10:00:00Z"/>
  <bookmark href="https://example.org/" modified="2026-04-01T10:00:00Z"/>
</xbel>
"#;

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn reads_newest_first() {
        let items = parse(DOC);
        let paths: Vec<_> = items.iter().map(|i| i.path.clone()).collect();
        assert_eq!(paths, vec![PathBuf::from("/tmp/new.pdf"), PathBuf::from("/tmp/a b.txt")]);
        assert_eq!(items[1].used, parse_time("2026-01-02T10:00:00Z"));
        assert!(is_recent(Path::new("recent:///")) && !is_recent(Path::new("/recent")));
    }

    // File URIs here are Unix paths.
    #[cfg(unix)]
    #[test]
    fn lists_existing_files_with_their_folders() {
        let dir = std::env::temp_dir().join(format!("folderfox-recent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a b.txt");
        std::fs::write(&file, "x").unwrap();
        let now = parse_time("2026-12-03T12:00:00Z").unwrap();
        let xml = with_item(Some(DOC), &file, "text/plain", now).unwrap();
        let list = entries(&xml);
        assert_eq!(list.len(), 1, "files that are gone are left out");
        assert_eq!(list[0].name, "a b.txt");
        assert_eq!(list[0].dir(), Some(&dir));
        assert_eq!(list[0].size, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn times_round_trip() {
        let t = parse_time("2026-12-03T22:06:37Z").unwrap();
        assert_eq!(format_time(t), "2026-12-03T22:06:37Z");
    }

    #[test]
    fn adds_and_updates() {
        let now = parse_time("2026-12-03T12:00:00Z").unwrap();
        let added = with_item(Some(DOC), Path::new("/tmp/x & y.txt"), "text/plain", now).unwrap();
        assert!(added.contains("href=\"file:///tmp/x%20%26%20y.txt\""));
        assert_eq!(parse(&added)[0].path, PathBuf::from("/tmp/x & y.txt"));
        assert_eq!(parse(&added).len(), 3);
        let updated = with_item(Some(DOC), Path::new("/tmp/a b.txt"), "text/plain", now).unwrap();
        assert_eq!(parse(&updated).len(), 2);
        assert_eq!(parse(&updated)[0].path, PathBuf::from("/tmp/a b.txt"));
        assert!(updated.contains("<info/>"));
        let pdf = with_item(Some(DOC), Path::new("/tmp/new.pdf"), "application/pdf", now).unwrap();
        assert!(pdf.contains("visited=\"2026-12-03T12:00:00Z\"/>"), "{pdf}");
        let fresh = with_item(None, Path::new("/tmp/z"), "text/plain", now).unwrap();
        assert_eq!(parse(&fresh).len(), 1);
    }

    #[test]
    fn leaves_what_it_cannot_edit_alone() {
        let now = parse_time("2026-12-03T12:00:00Z").unwrap();
        // Cut short: never replaced by a fresh list.
        assert_eq!(with_item(Some(&DOC[..DOC.len() - 10]), Path::new("/tmp/z"), "text/plain", now), None);
        let quoted = DOC.replace("href=\"file:///tmp/new.pdf\" added=\"2026-03-01T10:00:00Z\"", "href=\"file:///tmp/new.pdf\" added='2026-03-01T10:00:00Z'");
        assert_eq!(with_item(Some(&quoted), Path::new("/tmp/new.pdf"), "application/pdf", now), None);
        let gt = DOC.replace("visited=\"2026-03-01T10:00:00Z\"/>", "title=\"a>b\" visited=\"2026-03-01T10:00:00Z\"/>");
        assert_eq!(with_item(Some(&gt), Path::new("/tmp/new.pdf"), "application/pdf", now), None);
    }
}
