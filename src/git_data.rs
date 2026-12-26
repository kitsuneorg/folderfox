//! What the Git window reads and writes, without any UI: history with its
//! graph, single hunks, line authors, stashes, tags, worktrees, and the state
//! of an unfinished merge, rebase, cherry-pick or revert.

use crate::i18n::{tr, trf};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

/// Commits read at a time; the next ones come when the list is scrolled.
pub const PAGE: usize = 500;
/// Longest patch shown.
const MAX_PATCH: usize = 6 << 20;
/// Largest file whose line authors or conflicts are shown.
const MAX_FILE: u64 = 4 << 20;
/// Most lines of a file whose authors are shown.
const MAX_LINES: usize = 100_000;
/// Longest page of the history and longest message read.
const MAX_LOG: usize = 16 << 20;
const MAX_MESSAGE: usize = 64 << 10;
/// Lanes of the graph that are kept.
const MAX_LANES: usize = 64;

// ---------------------------------------------------------------- running

/// A git command for `dir`, refused while the repository's own settings could
/// run programs and the user has not trusted it.
fn command(dir: &Path) -> Result<Command, String> {
    if !crate::gitcmd::auto_query_allowed(dir) {
        return Err(tr("Репозиторий не доверенный: его настройки могут запускать программы. Нажмите «Доверять этому репозиторию».").to_string());
    }
    let mut cmd = crate::gitcmd::git(dir);
    cmd.args(["-c", "core.quotepath=false"]);
    Ok(cmd)
}

fn failure(stdout: &[u8], stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    if err.trim().is_empty() { String::from_utf8_lossy(stdout).into_owned() } else { err.into_owned() }
}

/// Runs git and returns what it printed, as bytes.
pub fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = command(dir)?.args(args).output().map_err(|e| trf("git не найден: {}", &[&crate::i18n::say(&e)]))?;
    if out.status.success() { Ok(out.stdout) } else { Err(failure(&out.stdout, &out.stderr)) }
}

pub fn text(dir: &Path, args: &[&str]) -> Result<String, String> {
    bytes(dir, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A search that runs, so a newer one can stop it.
#[derive(Clone, Default)]
pub struct Running(Arc<Mutex<Option<Child>>>);

impl Running {
    pub fn stop(&self) {
        if let Some(child) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = child.kill();
        }
    }
}

/// Like `bytes`, but stops after `limit`; the flag says more was there.
fn limited(dir: &Path, args: &[&str], limit: usize) -> Result<(Vec<u8>, bool), String> {
    stoppable(dir, args, limit, &Running::default())
}

fn stoppable(dir: &Path, args: &[&str], limit: usize, running: &Running) -> Result<(Vec<u8>, bool), String> {
    let mut child = command(dir)?
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| trf("git не найден: {}", &[&crate::i18n::say(&e)]))?;
    let mut err = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(err) = &mut err {
            let _ = err.take(64 * 1024).read_to_end(&mut text);
            // The rest is read too, or git would wait for it.
            let _ = std::io::copy(err, &mut std::io::sink());
        }
        text
    });
    let mut data = Vec::new();
    let out = child.stdout.take();
    *running.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    let read = out.map(|out| out.take(limit as u64 + 1).read_to_end(&mut data));
    let more = data.len() > limit;
    if more {
        data.truncate(limit);
        running.stop();
    }
    let Some(mut child) = running.0.lock().unwrap_or_else(|e| e.into_inner()).take() else { return Err(String::new()) };
    let status = child.wait().map_err(|e| e.to_string())?;
    let errors = errors.join().unwrap_or_default();
    if let Some(Err(e)) = read {
        return Err(e.to_string());
    }
    if more || status.success() { Ok((data, more)) } else { Err(failure(&data, &errors)) }
}

/// Runs git with `input` on its standard input.
fn feed(dir: &Path, args: &[&str], input: &[u8]) -> Result<(), String> {
    let mut child = command(dir)?
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| trf("git не найден: {}", &[&crate::i18n::say(&e)]))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A git that gave up says why in its errors.
        let _ = stdin.write_all(input);
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(failure(&out.stdout, &out.stderr)) }
}

// ---------------------------------------------------------------- history

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: i64,
    /// Branches and tags on this commit; `HEAD` is the one checked out.
    pub refs: Vec<String>,
    pub subject: String,
}

impl Commit {
    pub fn short(&self) -> &str {
        self.hash.get(..8).unwrap_or(&self.hash)
    }
}

/// Where the words of a search are looked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Field {
    #[default]
    Message,
    Author,
    File,
    /// Lines that were added or removed.
    Change,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub field: Field,
    /// Every branch, not only the current one.
    pub all: bool,
    /// The history of this one file (relative to the root), renames included.
    pub file: Option<String>,
}

impl Query {
    /// Commits are left out, so lines between the rest would be wrong.
    pub fn partial(&self) -> bool {
        self.file.is_some() || !self.text.trim().is_empty()
    }

    fn args(&self, skip: usize) -> Vec<String> {
        let mut args: Vec<String> = ["log", "--no-color", "--no-ext-diff", "--no-textconv", "--no-show-signature", "--topo-order", "-z"]
            .map(String::from)
            .to_vec();
        args.push("--format=%H%x1f%P%x1f%an%x1f%ct%x1f%D%x1f%s".into());
        args.push("--decorate=short".into());
        args.push(format!("--max-count={PAGE}"));
        args.push(format!("--skip={skip}"));
        let words = self.text.trim();
        let mut path = None;
        if let Some(file) = &self.file {
            args.push("--follow".into());
            path = Some(literal(file));
        } else if self.all {
            args.extend(["--branches", "--remotes", "--tags", "HEAD"].map(String::from));
        }
        if !words.is_empty() {
            args.extend(["--regexp-ignore-case", "--fixed-strings"].map(String::from));
            match self.field {
                Field::Message => args.push(format!("--grep={words}")),
                Field::Author => args.push(format!("--author={words}")),
                // `-G` is a regular expression whatever the other options say.
                Field::Change => args.push(format!("-G{}", escape(words, r"\.[*^$+?(){|"))),
                Field::File if path.is_none() => path = Some(format!(":(top,icase)*{}*", escape(words, r"\*?["))),
                Field::File => {}
            }
        }
        args.push("--".into());
        args.extend(path);
        args
    }
}

fn escape(s: &str, special: &str) -> String {
    s.chars().flat_map(|c| special.contains(c).then_some('\\').into_iter().chain([c])).collect()
}

fn parse_log(data: &[u8]) -> Vec<Commit> {
    data.split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.trim_start_matches('\n').splitn(6, '\x1f');
            let hash = fields.next()?.trim().to_string();
            if hash.is_empty() {
                return None;
            }
            let parents = fields.next()?.split_whitespace().map(String::from).collect();
            let author = fields.next()?.to_string();
            let time = fields.next()?.parse().unwrap_or(0);
            let refs = fields.next()?.split(", ").map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect();
            let subject = fields.next()?.to_string();
            Some(Commit { hash, parents, author, time, refs, subject })
        })
        .collect()
}

/// The next page of the history. An empty repository has none.
pub fn history(dir: &Path, query: &Query, skip: usize, running: &Running) -> Result<Vec<Commit>, String> {
    let args = query.args(skip);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match stoppable(dir, &args, MAX_LOG, running) {
        Ok((mut data, cut)) => {
            if cut {
                // The last commit is not whole.
                data.truncate(data.iter().rposition(|b| *b == 0).unwrap_or(0));
            }
            Ok(parse_log(&data))
        }
        Err(_) if bytes(dir, &["rev-parse", "--verify", "-q", "HEAD"]).is_err() => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- time machine

/// One entry of a historical folder tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_submodule: bool,
    pub size: Option<u64>,
}

/// A commit-like revision that cannot be taken for an option or path traversal.
fn valid_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 128
        && rev != "."
        && !rev.starts_with('-')
        && !rev.contains("..")
        && !rev.contains("@{")
        && rev.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.'))
}

/// Normalizes a repository-relative path; rejects anything that could escape it.
fn normalize_tree_rel(rel: &str) -> Result<String, String> {
    if rel.len() > 4096 {
        return Err(tr("Слишком длинный путь в репозитории").into());
    }
    if rel.is_empty() {
        return Ok(String::new());
    }
    if rel.contains('\0') || rel.contains('\\') || rel.contains(':') || rel.chars().any(char::is_control) {
        return Err(tr("Недопустимый путь в репозитории").into());
    }
    let trimmed = rel.trim_end_matches('/');
    let mut parts = Vec::new();
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(tr("Недопустимый путь в репозитории").into());
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

/// Newest `limit` commits, read-only and without optional locks.
pub fn log(dir: &Path, limit: usize) -> Result<Vec<Commit>, String> {
    let limit = limit.clamp(1, PAGE);
    let args: Vec<String> = vec![
        "--no-optional-locks".into(),
        "log".into(),
        "--no-color".into(),
        "--no-ext-diff".into(),
        "--no-textconv".into(),
        "--no-show-signature".into(),
        "--topo-order".into(),
        "-z".into(),
        "--format=%H%x1f%P%x1f%an%x1f%ct%x1f%D%x1f%s".into(),
        "--decorate=short".into(),
        format!("--max-count={limit}"),
        "--".into(),
    ];
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match limited(dir, &refs, MAX_LOG) {
        Ok((mut data, cut)) => {
            if cut {
                data.truncate(data.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1));
            }
            Ok(parse_log(&data))
        }
        Err(e) => {
            if crate::gitcmd::auto_query_allowed(dir)
                && bytes(dir, &["--no-optional-locks", "rev-parse", "--verify", "-q", "HEAD"]).is_err()
            {
                Ok(Vec::new())
            } else {
                Err(e)
            }
        }
    }
}

fn parse_tree(data: &[u8], rel_dir: &str) -> Vec<TreeEntry> {
    let mut entries = Vec::new();
    for record in data.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let Some(tab) = record.iter().position(|b| *b == b'\t') else { continue };
        let (head, path) = (&record[..tab], &record[tab + 1..]);
        let head = String::from_utf8_lossy(head);
        let mut fields = head.split_whitespace();
        let (Some(_mode), Some(kind), Some(_hash), Some(size)) = (fields.next(), fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let path = String::from_utf8_lossy(path).into_owned();
        if path.is_empty() {
            continue;
        }
        let is_dir = kind == "tree";
        let is_submodule = kind == "commit";
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let full_path = if rel_dir.is_empty() { path.clone() } else { format!("{rel_dir}/{path}") };
        let size = if is_dir || is_submodule { None } else { size.parse::<u64>().ok() };
        entries.push(TreeEntry { name, path: full_path, is_dir, is_submodule, size });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

/// The direct children of `rel_dir` at `commit`; strictly read-only.
/// The boolean reports whether the listing was truncated at `MAX_LOG`.
pub fn list_tree(root: &Path, commit: &str, rel_dir: &str) -> Result<(Vec<TreeEntry>, bool), String> {
    if !valid_rev(commit) {
        return Err(tr("Недопустимый идентификатор коммита").into());
    }
    let rel = normalize_tree_rel(rel_dir)?;
    let target = (!rel.is_empty()).then(|| format!("{commit}:{rel}"));
    let args: Vec<&str> = match &target {
        Some(target) => vec!["--no-optional-locks", "ls-tree", "-z", "-l", target.as_str()],
        None => vec!["--no-optional-locks", "ls-tree", "-z", "-l", commit],
    };
    let (mut data, cut) = limited(root, &args, MAX_LOG)?;
    if cut {
        // Keep only whole NUL-separated records.
        data.truncate(data.iter().rposition(|b| *b == 0).map_or(0, |i| i + 1));
    }
    Ok((parse_tree(&data, &rel), cut))
}

/// The bytes of a file as it was in `commit` (never the working tree).
pub fn show_file_at(root: &Path, commit: &str, rel_path: &str, max_bytes: usize) -> Result<(Vec<u8>, bool), String> {
    if !valid_rev(commit) {
        return Err(tr("Недопустимый идентификатор коммита").into());
    }
    let rel = normalize_tree_rel(rel_path)?;
    if rel.is_empty() {
        return Err(tr("Нужно указать путь к файлу").into());
    }
    let spec = format!("{commit}:{rel}");
    limited(root, &["--no-optional-locks", "show", spec.as_str()], max_bytes)
}

/// The diff between `commit`'s copy of a file and the current working tree.
/// The boolean reports whether the diff was truncated at `MAX_PATCH`.
pub fn diff_file_with_working_tree(root: &Path, commit: &str, rel_path: &str) -> Result<(String, bool), String> {
    if !valid_rev(commit) {
        return Err(tr("Недопустимый идентификатор коммита").into());
    }
    let rel = normalize_tree_rel(rel_path)?;
    if rel.is_empty() {
        return Err(tr("Нужно указать путь к файлу").into());
    }
    let spec = literal(&rel);
    limited(
        root,
        &[
            "--no-optional-locks",
            "diff",
            crate::gitcmd::IGNORE_SUBMODULES,
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            commit,
            "--",
            spec.as_str(),
        ],
        MAX_PATCH,
    )
    .map(|(data, cut)| (String::from_utf8_lossy(&data).into_owned(), cut))
}

/// A line of the graph inside one row: from one lane to another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: usize,
    pub to: usize,
    /// The lane whose colour the line has.
    pub color: usize,
}

/// The graph of one row: the dot of its commit, the lines above it and below.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub lane: usize,
    pub above: Vec<Link>,
    pub below: Vec<Link>,
}

/// Lays commits out in lanes, children before parents. It remembers its place,
/// so pages are added as they come.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// The commit each lane waits for.
    lanes: Vec<Option<String>>,
    /// The most lanes used so far.
    pub width: usize,
}

impl Graph {
    fn free(&mut self) -> usize {
        match self.lanes.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.lanes.push(None);
                self.lanes.len() - 1
            }
        }
    }

    pub fn add(&mut self, commit: &Commit) -> Row {
        let waiting = |lanes: &[Option<String>], hash: &str| lanes.iter().position(|l| l.as_deref() == Some(hash));
        let found = waiting(&self.lanes, &commit.hash);
        let mut row = Row { lane: found.unwrap_or_else(|| self.free()), ..Default::default() };
        for (i, lane) in self.lanes.iter_mut().enumerate() {
            if lane.is_none() {
                continue;
            }
            let here = lane.as_deref() == Some(commit.hash.as_str());
            row.above.push(Link { from: i, to: if here { row.lane } else { i }, color: i });
            if here {
                *lane = None;
            }
        }
        let passing: Vec<usize> = (0..self.lanes.len()).filter(|i| self.lanes[*i].is_some()).collect();
        row.below.extend(passing.into_iter().map(|i| Link { from: i, to: i, color: i }));
        for (n, parent) in commit.parents.iter().take(MAX_LANES).enumerate() {
            let lane = waiting(&self.lanes, parent).unwrap_or_else(|| if n == 0 { row.lane } else { self.free() });
            self.lanes[lane] = Some(parent.clone());
            row.below.push(Link { from: row.lane, to: lane, color: lane.max(row.lane) });
        }
        self.width = self.width.max(self.lanes.len());
        for links in [&mut row.above, &mut row.below] {
            links.retain(|l| l.from.max(l.to) < MAX_LANES);
        }
        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
        row
    }
}

// ---------------------------------------------------------------- patches

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    pub data: Vec<u8>,
    /// The end is missing: the patch was too long.
    pub cut: bool,
}

// Hunks without lines around them could not be put into the index.
const PATCH_ARGS: &[&str] = &["-U3", "--no-color", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/", "--submodule=short"];

fn patch(dir: &Path, head: &[&str], tail: &[&str]) -> Result<Patch, String> {
    let args: Vec<&str> = head.iter().chain(PATCH_ARGS).chain(tail).copied().collect();
    let (mut data, cut) = limited(dir, &args, MAX_PATCH)?;
    if cut {
        // Whole files only, or at least whole lines.
        let end = find_last(&data, b"\ndiff --git ").filter(|i| *i > 0).or_else(|| data.iter().rposition(|b| *b == b'\n'));
        data.truncate(end.map_or(0, |i| i + 1));
    }
    Ok(Patch { data, cut })
}

fn find_last(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).rposition(|w| w == what)
}

/// A path of the repository as git takes it: exactly this one, whatever signs
/// are in its name.
pub fn literal(path: &str) -> String {
    format!(":(top,literal){path}")
}

/// What a commit changed, against its first parent; only in `file` when given.
pub fn commit_patch(dir: &Path, hash: &str, file: Option<&str>) -> Result<Patch, String> {
    let file = file.map(|f| literal(f));
    let mut tail = vec!["--format=", "-m", "--first-parent", "--find-renames", "--patch", hash, "--"];
    tail.extend(file.as_deref());
    let found = patch(dir, &["show"], &tail)?;
    if found.data.is_empty() && file.is_some() {
        // The file had another name then.
        return patch(dir, &["show"], &["--format=", "-m", "--first-parent", "--find-renames", "--patch", hash, "--"]);
    }
    Ok(found)
}

/// The whole message of a commit.
pub fn message(dir: &Path, hash: &str) -> Result<String, String> {
    limited(dir, &["show", "-s", "--no-color", "--no-show-signature", "--format=%B", hash, "--"], MAX_MESSAGE)
        .map(|(data, _)| String::from_utf8_lossy(&data).trim().to_string())
}

/// The commits a commit was made from.
pub fn parents(dir: &Path, hash: &str) -> Vec<String> {
    let line = text(dir, &["rev-list", "--parents", "--max-count=1", hash, "--"]).unwrap_or_default();
    line.split_whitespace().skip(1).map(String::from).collect()
}

/// The changes of a file: in the index, or not in it yet.
pub fn file_patch(dir: &Path, path: &str, staged: bool) -> Result<Patch, String> {
    let path = literal(path);
    // With --cached git compares commits only and never looks into a submodule.
    let head: &[&str] = if staged { &["diff", "--cached"] } else { &["diff", crate::gitcmd::IGNORE_SUBMODULES] };
    patch(dir, head, &["--", &path])
}

pub fn stash_patch(dir: &Path, stash: &Stash) -> Result<Patch, String> {
    patch(dir, &["stash", "show", "-p", "--include-untracked"], &[&stash.hash])
        // Git before 2.32 does not know the option.
        .or_else(|_| patch(dir, &["stash", "show", "-p"], &[&stash.hash]))
}

/// The hunks of a patch of one file, each as a patch of its own.
pub fn hunks(patch: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut at = 0;
    // Lines of a hunk begin with ' ', '+', '-' or '\', never with '@'.
    for line in patch.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"@@ ") {
            starts.push(at);
        }
        at += line.len();
    }
    let Some(first) = starts.first().copied() else { return Vec::new() };
    let head = &patch[..first];
    starts
        .iter()
        .enumerate()
        .map(|(i, start)| {
            let end = starts.get(i + 1).copied().unwrap_or(patch.len());
            [head, &patch[*start..end]].concat()
        })
        .collect()
}

/// Puts one hunk into the index, or takes it out again.
pub fn apply_hunk(dir: &Path, hunk: &[u8], unstage: bool) -> Result<(), String> {
    let mut args = vec!["apply", "--cached", "--whitespace=nowarn"];
    if unstage {
        args.push("--reverse");
    }
    args.push("-");
    feed(dir, &args, hunk)
}

// ---------------------------------------------------------------- line authors

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlameLine {
    pub hash: String,
    pub author: String,
    pub time: i64,
    pub subject: String,
    pub text: String,
    /// Written, but in no commit yet.
    pub fresh: bool,
}

pub fn blame(dir: &Path, path: &str) -> Result<Vec<BlameLine>, String> {
    let data = crate::util::read_limited(&own_file(dir, path)?, MAX_FILE)?;
    if data[..data.len().min(8192)].contains(&0) {
        return Err(tr("(бинарный файл)").into());
    }
    if data.iter().filter(|b| **b == b'\n').count() > MAX_LINES {
        return Err(tr("Файл слишком большой для предпросмотра").into());
    }
    bytes(dir, &["blame", "--porcelain", "--no-textconv", "--", path]).map(|b| parse_blame(&b))
}

/// A regular file of the repository: neither a link nor below one that leads
/// out of it.
fn own_file(dir: &Path, path: &str) -> Result<PathBuf, String> {
    let full = dir.join(path);
    let plain = std::fs::symlink_metadata(&full).map_err(|e| crate::i18n::say(&e))?.is_file();
    let inside = |p: &Path| Some(std::fs::canonicalize(p).ok()?.starts_with(std::fs::canonicalize(dir).ok()?));
    if plain && inside(&full) == Some(true) { Ok(full) } else { Err(tr("Это не обычный файл репозитория").into()) }
}

fn parse_blame(data: &[u8]) -> Vec<BlameLine> {
    let mut known: std::collections::HashMap<String, BlameLine> = Default::default();
    let (mut lines, mut hash) = (Vec::new(), String::new());
    for raw in data.split(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(raw);
        if let Some(text) = line.strip_prefix('\t') {
            let info = known.entry(hash.clone()).or_default();
            lines.push(BlameLine { text: text.trim_end_matches('\r').to_string(), ..info.clone() });
            continue;
        }
        let (key, value) = line.split_once(' ').unwrap_or((&line, ""));
        if key.len() >= 40 && key.bytes().all(|b| b.is_ascii_hexdigit()) {
            hash = key.to_string();
            let fresh = key.bytes().all(|b| b == b'0');
            known.entry(hash.clone()).or_insert_with(|| BlameLine { hash: key.to_string(), fresh, ..Default::default() });
            continue;
        }
        let Some(info) = known.get_mut(&hash) else { continue };
        match key {
            "author" => info.author = value.to_string(),
            "author-time" => info.time = value.parse().unwrap_or(0),
            "summary" => info.subject = value.to_string(),
            _ => {}
        }
    }
    lines
}

// ---------------------------------------------------------------- stashes, tags, worktrees

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stash {
    /// `stash@{0}`; moves when another stash is added or removed.
    pub name: String,
    pub hash: String,
    pub time: i64,
    pub subject: String,
}

pub fn stashes(dir: &Path) -> Vec<Stash> {
    let Ok(list) = text(dir, &["stash", "list", "--no-color", "--format=%gd%x1f%H%x1f%ct%x1f%gs"]) else { return Vec::new() };
    list.lines()
        .filter_map(|l| {
            let mut f = l.splitn(4, '\x1f');
            Some(Stash {
                name: f.next()?.to_string(),
                hash: f.next()?.to_string(),
                time: f.next()?.parse().unwrap_or(0),
                subject: f.next()?.to_string(),
            })
        })
        .collect()
}

/// `apply`, `pop` or `drop` of a stash, checked to be still the one shown.
pub fn stash_do(dir: &Path, what: &str, stash: &Stash) -> Result<String, String> {
    let now = text(dir, &["rev-parse", "--verify", "-q", &stash.name]).unwrap_or_default();
    if now.trim() != stash.hash {
        return Err(tr("Список отложенного изменился, повторите").into());
    }
    text(dir, &["stash", what, &stash.name])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// The commit it stands on.
    pub hash: String,
    pub time: i64,
}

pub fn tags(dir: &Path) -> Vec<Tag> {
    let format = "--format=%(refname:strip=2)%09%(objectname)%09%(*objectname)%09%(creatordate:unix)";
    let Ok(list) = text(dir, &["for-each-ref", "--sort=-creatordate", "--count=1000", format, "refs/tags"]) else { return Vec::new() };
    list.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, own, target) = (f.next()?.to_string(), f.next()?, f.next()?);
            let hash = if target.is_empty() { own } else { target }.to_string();
            Some(Tag { name, hash, time: f.next()?.parse().unwrap_or(0) })
        })
        // Made by hand: git would take such a name for an option.
        .filter(|t| !t.name.starts_with('-'))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// Empty when no branch is checked out there.
    pub branch: String,
    pub locked: bool,
    /// The main working copy cannot be removed.
    pub main: bool,
}

pub fn worktrees(dir: &Path) -> Vec<Worktree> {
    text(dir, &["worktree", "list", "--porcelain"]).map(|s| parse_worktrees(&s)).unwrap_or_default()
}

fn parse_worktrees(list: &str) -> Vec<Worktree> {
    let mut found: Vec<Worktree> = Vec::new();
    for line in list.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        if key == "worktree" {
            found.push(Worktree { path: PathBuf::from(value), main: found.is_empty(), ..Default::default() });
        }
        let Some(last) = found.last_mut() else { continue };
        match key {
            "branch" => last.branch = value.strip_prefix("refs/heads/").unwrap_or(value).to_string(),
            "locked" => last.locked = true,
            _ => {}
        }
    }
    found
}

// ---------------------------------------------------------------- unfinished work

/// What git stopped in the middle of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl Pending {
    fn command(self) -> &'static str {
        match self {
            Pending::Merge => "merge",
            Pending::Rebase => "rebase",
            Pending::CherryPick => "cherry-pick",
            Pending::Revert => "revert",
        }
    }

    pub fn go_on(self, dir: &Path) -> Result<String, String> {
        match self {
            Pending::Merge => text(dir, &["commit", "--no-edit"]),
            other => text(dir, &[other.command(), "--continue"]),
        }
    }

    pub fn abort(self, dir: &Path) -> Result<String, String> {
        text(dir, &[self.command(), "--abort"])
    }
}

pub fn pending(dir: &Path) -> Option<Pending> {
    let git_dir = text(dir, &["rev-parse", "--absolute-git-dir"]).ok()?;
    let has = |name: &str| Path::new(git_dir.trim_end_matches(['\r', '\n'])).join(name).exists();
    if has("rebase-merge") || has("rebase-apply") {
        Some(Pending::Rebase)
    } else if has("CHERRY_PICK_HEAD") {
        Some(Pending::CherryPick)
    } else if has("REVERT_HEAD") {
        Some(Pending::Revert)
    } else {
        has("MERGE_HEAD").then_some(Pending::Merge)
    }
}

/// The files left in conflict.
pub fn conflicts(dir: &Path) -> Vec<String> {
    // A submodule in conflict itself is still listed.
    let args = ["diff", "--name-only", "--diff-filter=U", "-z", crate::gitcmd::IGNORE_SUBMODULES];
    let list = bytes(dir, &args).unwrap_or_default();
    list.split(|b| *b == 0).filter(|p| !p.is_empty()).map(|p| String::from_utf8_lossy(p).into_owned()).collect()
}

/// Whose version of a file in conflict is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The branch checked out (in a rebase: the one commits are moved onto).
    Ours,
    Theirs,
}

/// Takes one side's whole file and marks the conflict as resolved. When that
/// side has no such file, it is removed.
pub fn take_side(dir: &Path, path: &str, side: Side) -> Result<(), String> {
    let (flag, stage) = match side {
        Side::Ours => ("--ours", b'2'),
        Side::Theirs => ("--theirs", b'3'),
    };
    let spec = literal(path);
    let stages = bytes(dir, &["ls-files", "-u", "-z", "--", &spec])?;
    if stages.is_empty() {
        return Err(tr("Конфликта в этом файле уже нет").into());
    }
    // `<mode> <hash> <stage>\t<path>`
    let has = stages.split(|b| *b == 0).any(|r| r.split(|b| *b == b'\t').next().and_then(|head| head.last()) == Some(&stage));
    if has {
        bytes(dir, &["checkout", flag, "--", &spec])?;
        bytes(dir, &["add", "--", &spec])?;
    } else {
        bytes(dir, &["rm", "-q", "--", &spec])?;
    }
    Ok(())
}

/// The text of a file with conflict marks in it.
pub fn conflict_text(dir: &Path, path: &str) -> Result<String, String> {
    let data = crate::util::read_limited(&own_file(dir, path)?, MAX_FILE)?;
    // The text is written back, so nothing may be lost on the way.
    String::from_utf8(data).map_err(|_| tr("Файл не в UTF-8: выберите одну из версий целиком").into())
}

/// Writes the resolved text, unless the file changed since `before` was read.
pub fn save_resolved(dir: &Path, path: &str, before: &str, resolved: &str) -> Result<(), String> {
    if conflict_text(dir, path)? != before {
        return Err(tr("Файл изменился, откройте его заново").into());
    }
    // Written in place: the file keeps its permissions.
    std::fs::write(own_file(dir, path)?, resolved).map_err(|e| e.to_string())?;
    bytes(dir, &["add", "--", &literal(path)]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(hash: &str, parents: &[&str]) -> Commit {
        Commit { hash: hash.into(), parents: parents.iter().map(|p| p.to_string()).collect(), ..Default::default() }
    }

    fn link(from: usize, to: usize, color: usize) -> Link {
        Link { from, to, color }
    }

    #[test]
    fn a_merge_opens_a_lane_and_closes_it() {
        let mut g = Graph::default();
        // m merges b into a; both come from r.
        let m = g.add(&commit("m", &["a", "b"]));
        assert_eq!((m.lane, m.above.len()), (0, 0));
        assert_eq!(m.below, [link(0, 0, 0), link(0, 1, 1)]);
        let a = g.add(&commit("a", &["r"]));
        assert_eq!((a.lane, &a.above[..]), (0, &[link(0, 0, 0), link(1, 1, 1)][..]));
        let b = g.add(&commit("b", &["r"]));
        assert_eq!(b.lane, 1);
        // b joins the lane that already waits for r.
        assert_eq!(b.below, [link(0, 0, 0), link(1, 0, 1)]);
        let r = g.add(&commit("r", &[]));
        assert_eq!((r.lane, r.below.len(), g.width), (0, 0, 2));
        assert!(g.lanes.is_empty());
    }

    #[test]
    fn a_second_branch_tip_takes_a_free_lane() {
        let mut g = Graph::default();
        g.add(&commit("a", &["r"]));
        let b = g.add(&commit("b", &["r"]));
        assert_eq!((b.lane, &b.above[..]), (1, &[link(0, 0, 0)][..]));
    }

    #[test]
    fn hunks_are_whole_patches() {
        let patch = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@ fn\n-c\n+@@ d\n\\ No newline at end of file\n";
        let h = hunks(patch);
        assert_eq!(h.len(), 2);
        assert!(h.iter().all(|h| h.starts_with(b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ ")));
        assert!(h[0].ends_with(b"-a\n+b\n") && h[1].ends_with(b"end of file\n"));
        assert!(hunks(b"").is_empty());
    }

    #[test]
    fn search_words_are_taken_literally() {
        let q = Query { text: " a.b*(c) ".into(), field: Field::Change, ..Default::default() };
        assert!(q.args(0).contains(&r"-Ga\.b\*\(c\)".to_string()));
        let q = Query { text: "--all".into(), ..Default::default() };
        assert!(q.args(0).contains(&"--grep=--all".to_string()));
        let q = Query { text: "x[1]".into(), field: Field::File, ..Default::default() };
        assert_eq!(q.args(0).last().unwrap(), r":(top,icase)*x\[1]*");
        assert!(q.partial() && !Query::default().partial());
    }

    #[test]
    fn reads_worktrees() {
        let list = "worktree /r\nHEAD aa\nbranch refs/heads/main\n\nworktree /r two\nHEAD bb\ndetached\nlocked why\n";
        let w = parse_worktrees(list);
        assert_eq!((w[0].branch.as_str(), w[0].main, w[0].locked), ("main", true, false));
        assert_eq!((w[1].path.to_str().unwrap(), w[1].branch.as_str(), w[1].main, w[1].locked), ("/r two", "", false, true));
    }

    #[test]
    fn changes_and_conflicts_run_nothing_from_a_submodule() {
        let trap = crate::gitcmd::submodule_trap::Trap::new();
        assert!(conflicts(&trap.repo).is_empty());
        assert!(String::from_utf8_lossy(&file_patch(&trap.repo, "top", false).unwrap().data).contains("+two"));
        assert!(file_patch(&trap.repo, "sub", false).unwrap().data.is_empty());
        assert!(file_patch(&trap.repo, "sub", true).unwrap().data.is_empty());
        let (tree, _) = list_tree(&trap.repo, "HEAD", "").unwrap();
        let sub_entry = tree.iter().find(|e| e.name == "sub").expect("submodule gitlink present");
        assert!(sub_entry.is_submodule && !sub_entry.is_dir && sub_entry.size.is_none());
        let (sub_diff, _) = diff_file_with_working_tree(&trap.repo, "HEAD", "sub").unwrap();
        assert!(sub_diff.is_empty());
        assert!(!trap.sprung());
    }

    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("folderfox-gitdata-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Self(dir);
            repo.git(&["init", "-q", "-b", "main"]);
            for (k, v) in [("user.name", "Ann"), ("user.email", "ann@example.org"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
                repo.git(&["config", k, v]);
            }
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            text(&self.0, args).unwrap_or_else(|e| panic!("git {args:?}: {e}"))
        }

        fn commit(&self, file: &str, content: &str, message: &str) {
            std::fs::write(self.0.join(file), content).unwrap();
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", message]);
        }

        fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.0.join(file)).unwrap()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn history_search_and_authors() {
        let r = Repo::new("history");
        assert_eq!(history(&r.0, &Query::default(), 0, &Running::default()).unwrap(), []);
        r.commit("a b.txt", "one\n", "first, with a comma");
        r.commit("a b.txt", "one\ntwo.x\n", "Second");
        r.git(&["mv", "a b.txt", "c.txt"]);
        r.git(&["commit", "-q", "-m", "moved"]);
        let all = history(&r.0, &Query::default(), 0, &Running::default()).unwrap();
        assert_eq!(all.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>(), ["moved", "Second", "first, with a comma"]);
        assert_eq!((all[0].refs.as_slice(), all[1].parents.as_slice()), (&["HEAD -> main".to_string()][..], &[all[2].hash.clone()][..]));
        let find = |text: &str, field| history(&r.0, &Query { text: text.into(), field, ..Default::default() }, 0, &Running::default()).unwrap().len();
        assert_eq!((find("SECOND", Field::Message), find("ann", Field::Author), find("TWO.x", Field::Change)), (1, 3, 1));
        assert_eq!((find("twozx", Field::Change), find("A B", Field::File)), (0, 3));
        // Renames are followed, and the patch under the old name is found.
        let of_file = history(&r.0, &Query { file: Some("c.txt".into()), ..Default::default() }, 0, &Running::default()).unwrap();
        assert_eq!(of_file.len(), 3);
        assert!(String::from_utf8_lossy(&commit_patch(&r.0, &of_file[1].hash, Some("c.txt")).unwrap().data).contains("+two.x"));
        assert_eq!(message(&r.0, &all[2].hash).unwrap(), "first, with a comma");
        std::fs::write(r.0.join("c.txt"), "one\ntwo.x\nnew\n").unwrap();
        let lines = blame(&r.0, "c.txt").unwrap();
        let shown: Vec<_> = lines.iter().map(|l| (l.text.as_str(), l.subject.as_str(), l.fresh)).collect();
        assert_eq!(shown[..2], [("one", "first, with a comma", false), ("two.x", "Second", false)]);
        assert!(lines[2].fresh && lines[0].author == "Ann");
    }

    #[test]
    fn one_hunk_goes_to_the_index_and_back() {
        let r = Repo::new("hunk");
        let base: String = (0..30).map(|i| format!("{i}\n")).collect();
        r.commit("f", &base, "base");
        std::fs::write(r.0.join("f"), base.replace("\n2\n", "\ntwo\n").replace("\n27\n", "\nlate\n")).unwrap();
        let h = hunks(&file_patch(&r.0, "f", false).unwrap().data);
        assert_eq!(h.len(), 2);
        apply_hunk(&r.0, &h[1], false).unwrap();
        let staged = file_patch(&r.0, "f", true).unwrap().data;
        let shown = String::from_utf8_lossy(&staged);
        assert!(shown.contains("+late") && !shown.contains("+two"));
        apply_hunk(&r.0, &hunks(&staged)[0], true).unwrap();
        assert!(file_patch(&r.0, "f", true).unwrap().data.is_empty());
        assert!(r.read("f").contains("late"));
    }

    #[test]
    fn stashes_and_tags() {
        let r = Repo::new("stash");
        r.commit("f", "1\n", "base");
        std::fs::write(r.0.join("f"), "2\n").unwrap();
        std::fs::write(r.0.join("new"), "n\n").unwrap();
        r.git(&["stash", "push", "-q", "-u", "-m", "later"]);
        let s = stashes(&r.0);
        assert!(s.len() == 1 && s[0].subject.contains("later"));
        assert!(String::from_utf8_lossy(&stash_patch(&r.0, &s[0]).unwrap().data).contains("+2"));
        let stale = Stash { hash: "0".repeat(40), ..s[0].clone() };
        assert!(stash_do(&r.0, "drop", &stale).is_err());
        stash_do(&r.0, "pop", &s[0]).unwrap();
        assert_eq!((r.read("f"), r.read("new"), stashes(&r.0).len()), ("2\n".into(), "n\n".into(), 0));
        r.git(&["tag", "-a", "v1", "-m", "one"]);
        let head = r.git(&["rev-parse", "HEAD"]);
        let t = tags(&r.0);
        assert_eq!((t.len(), t[0].name.as_str(), t[0].hash.as_str()), (1, "v1", head.trim()));
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_repository_are_left_alone() {
        let r = Repo::new("link");
        let out = r.0.with_extension("outside");
        std::fs::write(&out, "mine\n").unwrap();
        std::os::unix::fs::symlink(&out, r.0.join("f")).unwrap();
        assert!(conflict_text(&r.0, "f").is_err() && save_resolved(&r.0, "f", "mine\n", "x").is_err() && blame(&r.0, "f").is_err());
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "mine\n");
        std::fs::remove_file(out).unwrap();
    }

    #[test]
    fn a_conflict_is_seen_and_resolved() {
        let r = Repo::new("conflict");
        r.commit("f", "base\n", "base");
        r.commit("gone", "x\n", "more");
        r.git(&["checkout", "-q", "-b", "other"]);
        r.git(&["rm", "-q", "gone"]);
        r.commit("f", "theirs\n", "other");
        r.git(&["checkout", "-q", "main"]);
        std::fs::write(r.0.join("gone"), "changed\n").unwrap();
        r.commit("f", "ours\n", "main");
        assert_eq!(pending(&r.0), None);
        assert!(text(&r.0, &["merge", "other"]).is_err());
        assert_eq!(pending(&r.0), Some(Pending::Merge));
        assert_eq!(conflicts(&r.0), ["f", "gone"]);
        let before = conflict_text(&r.0, "f").unwrap();
        assert!(before.contains("<<<<<<<"));
        assert!(save_resolved(&r.0, "f", "old text", "both\n").is_err());
        save_resolved(&r.0, "f", &before, "both\n").unwrap();
        // The other branch deleted this one: its side means no file.
        take_side(&r.0, "gone", Side::Theirs).unwrap();
        assert!(!r.0.join("gone").exists());
        assert!(take_side(&r.0, "gone", Side::Ours).is_err());
        assert!(conflicts(&r.0).is_empty());
        Pending::Merge.go_on(&r.0).unwrap();
        assert_eq!((pending(&r.0), r.read("f")), (None, "both\n".into()));
        assert_eq!((parents(&r.0, "HEAD").len(), parents(&r.0, "HEAD~3").len()), (2, 0));
        // A cherry-pick that stops can be given up.
        assert!(text(&r.0, &["cherry-pick", "other"]).is_err());
        assert_eq!(pending(&r.0), Some(Pending::CherryPick));
        Pending::CherryPick.abort(&r.0).unwrap();
        assert_eq!(pending(&r.0), None);
    }

    #[test]
    fn read_only_time_machine_browses_history_and_diff() {
        let r = Repo::new("timemachine");
        assert!(log(&r.0, 50).unwrap().is_empty());
        r.commit("top.txt", "v1\n", "first");
        std::fs::create_dir_all(r.0.join("sub")).unwrap();
        r.commit("sub/inner.txt", "inner\n", "second");
        let head = r.git(&["rev-parse", "HEAD"]).trim().to_string();

        let (root, root_cut) = list_tree(&r.0, &head, "").unwrap();
        assert!(!root_cut);
        assert_eq!(root.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["sub", "top.txt"]);
        assert!(root[0].is_dir && !root[0].is_submodule && root[0].size.is_none());
        assert_eq!((root[1].name.as_str(), root[1].size), ("top.txt", Some(3)));

        let (sub, _) = list_tree(&r.0, &head, "sub/").unwrap();
        assert_eq!(sub.len(), 1);
        assert_eq!((sub[0].name.as_str(), sub[0].path.as_str(), sub[0].is_dir), ("inner.txt", "sub/inner.txt", false));

        let commits = log(&r.0, 1).unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "second");

        std::fs::write(r.0.join("top.txt"), "changed in worktree\n").unwrap();
        let (bytes, cut) = show_file_at(&r.0, &head, "top.txt", 1024).unwrap();
        assert_eq!((String::from_utf8(bytes).unwrap().as_str(), cut), ("v1\n", false));
        let (bytes, cut) = show_file_at(&r.0, &head, "top.txt", 1).unwrap();
        assert!(cut && bytes.as_slice() == b"v");
        let (diff, diff_cut) = diff_file_with_working_tree(&r.0, &head, "top.txt").unwrap();
        assert!(!diff_cut && diff.contains("changed in worktree"));

        assert!(list_tree(&r.0, "--help", "").is_err());
        assert!(list_tree(&r.0, "HEAD", "../x").is_err());
        assert!(list_tree(&r.0, "HEAD", "a//b").is_err());
        assert!(show_file_at(&r.0, &head, "", 10).is_err());
        assert!(show_file_at(&r.0, &head, "a\\b", 10).is_err());
        assert!(diff_file_with_working_tree(&r.0, "--no-pager", "top.txt").is_err());
        assert!(valid_rev("HEAD") && valid_rev(&head));
        assert!(!valid_rev("HEAD~1") && !valid_rev("HEAD@{1}") && !valid_rev("a..b"));
        assert_eq!(normalize_tree_rel("sub/").unwrap(), "sub");
        assert_eq!(normalize_tree_rel("").unwrap(), "");
    }
}
