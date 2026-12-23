//! Hardened `git` invocation and repository-trust helpers.
//!
//! A folder that contains `.git` (for example one unpacked from a downloaded
//! archive) controls its own `.git/config`, hooks and attributes. Running git
//! there can execute arbitrary programs (`core.fsmonitor`, `diff.external`,
//! `filter.*.clean`, hooks, ...). Every git process FolderFox starts goes through
//! [`git`], and automatic (not user-initiated) status queries are skipped for
//! repositories whose local config contains program-running keys, unless the
//! user explicitly trusted the repository.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// Null path used for `core.hooksPath` (nothing can be found below it).
#[cfg(windows)]
const NULL_HOOKS: &str = "NUL";
#[cfg(not(windows))]
const NULL_HOOKS: &str = "/dev/null";

/// Config overrides applied to every git process (`-c key=value`).
/// `safe.bareRepository`: a folder that only looks like a git directory is not
/// taken for a repository (its settings would be read unchecked).
const HARDENING: &[&str] =
    &["core.fsmonitor=false", "core.pager=cat", "protocol.ext.allow=never", "safe.bareRepository=explicit"];

/// For every `git status` and `git diff` of the work tree. Without it git also
/// starts `git status` inside each submodule, where the submodule's own config
/// counts: its `filter.*.clean` would run although only the outer repository
/// was checked. A config override is not enough: `.gitmodules` wins over it.
pub const IGNORE_SUBMODULES: &str = "--ignore-submodules=all";

/// Builds a hardened `git -C <dir>` command. Hooks are disabled unless the
/// repository was explicitly trusted by the user.
pub fn git(dir: &Path) -> Command {
    let root = repo_root(dir);
    let allow_hooks = root.as_deref().is_some_and(is_trusted);
    let mut cmd = build(dir, allow_hooks);
    // Git skips a broken `.git` and looks further up. It must not find another
    // repository than the one that was checked.
    if let Some(root) = root {
        cmd.env("GIT_CEILING_DIRECTORIES", ceiling(dir, &root));
    }
    cmd
}

#[cfg(windows)]
const LIST_SEPARATOR: char = ';';
#[cfg(not(windows))]
const LIST_SEPARATOR: char = ':';

/// The folders git does not climb into from `dir`, in both spellings: as
/// given, and resolved.
fn ceiling(dir: &Path, root: &Path) -> std::ffi::OsString {
    let given = dir.ancestors().find(|a| a.join(".git").exists());
    let mut list = std::ffi::OsString::new();
    for above in [Some(root), given].into_iter().flatten().filter_map(Path::parent) {
        if !list.is_empty() {
            list.push(LIST_SEPARATOR.to_string());
        }
        list.push(plain(above));
    }
    list
}

/// Without the `\\?\` of resolved Windows paths, which git cannot open.
fn plain(p: &Path) -> std::ffi::OsString {
    if cfg!(windows) {
        let s = p.to_string_lossy();
        if let Some(share) = s.strip_prefix(r"\\?\UNC\") {
            return format!("//{}", share.replace('\\', "/")).into();
        }
        return s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/").into();
    }
    p.as_os_str().to_os_string()
}

fn build(dir: &Path, allow_hooks: bool) -> Command {
    let mut cmd = Command::new("git");
    for kv in HARDENING {
        cmd.arg("-c").arg(kv);
    }
    if !allow_hooks {
        cmd.arg("-c").arg(format!("core.hooksPath={NULL_HOOKS}"));
    }
    cmd.arg("-C").arg(plain(dir));
    // No command may wait for an editor nobody sees (git skips the editor `:`).
    cmd.env("GIT_EDITOR", ":").env("GIT_SEQUENCE_EDITOR", ":");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_SSH_VARIANT_OVERRIDE")
        // Left by a git that started FolderFox: they name another repository.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null());
    no_console(&mut cmd);
    cmd
}

fn no_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Whether `name` is safe to hand to git as a branch or a tag. Git itself
/// refuses the names it does not like.
pub fn branch_name_precheck(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('@')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

// ---------------------------------------------------------------- repo trust

/// Directory that contains `.git` for `dir` (nearest ancestor), canonicalised.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    // Git climbs the resolved path, so links are followed first.
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors().find(|a| a.join(".git").exists()).map(Path::to_path_buf)
}

fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

fn trust_file() -> Option<PathBuf> {
    Some(crate::util::config_dir()?.join("trusted_repos.json"))
}

fn trusted_cache() -> &'static Mutex<Option<Vec<String>>> {
    static C: OnceLock<Mutex<Option<Vec<String>>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(None))
}

fn load_trusted() -> Vec<String> {
    match trust_file() {
        Some(p) if p.exists() => crate::util::load_json_resilient::<Vec<String>>(&p),
        _ => Vec::new(),
    }
}

/// Whether the user explicitly trusted the repository rooted at `root`.
pub fn is_trusted(root: &Path) -> bool {
    let key = norm(root);
    let mut g = trusted_cache().lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(load_trusted).iter().any(|t| *t == key)
}

/// Remembers that the repository containing `dir` is trusted (persisted).
pub fn trust(dir: &Path) -> std::io::Result<()> {
    let Some(root) = repo_root(dir) else { return Ok(()) };
    let key = norm(&root);
    let mut g = trusted_cache().lock().unwrap_or_else(|e| e.into_inner());
    let list = g.get_or_insert_with(load_trusted);
    if !list.contains(&key) {
        list.push(key);
        if let Some(p) = trust_file() {
            crate::util::write_json_atomic(&p, &*list, true)?;
        }
    }
    Ok(())
}

// -------------------------------------------------- dangerous-config scanning

/// Text of a small file inside a git directory, without its line end, as git
/// reads it.
fn pointer(file: &Path) -> Option<String> {
    let data = crate::util::read_limited(file, 64 * 1024).ok()?;
    String::from_utf8(data).ok().map(|s| s.trim_end_matches(['\r', '\n']).to_string())
}

/// Resolves the git directory of the repository rooted at `root`: a `.git`
/// directory, or the target of a `.git` file (`gitdir: <path>`).
fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    Some(root.join(pointer(&dot)?.strip_prefix("gitdir: ")?))
}

/// Repo-local config files for the git directory `gd` (main config, plus the
/// shared one for linked worktrees, plus `config.worktree`).
fn local_config_files(gd: &Path) -> Option<Vec<PathBuf>> {
    let link = gd.join("commondir");
    let common = if link.exists() { gd.join(pointer(&link)?) } else { gd.to_path_buf() };
    let mut out = vec![common.join("config"), gd.join("config.worktree"), common.join("config.worktree")];
    out.dedup();
    Some(out)
}

/// Whether the setting `name` (as git prints it) can make git run a program.
/// Those that FolderFox overrides itself are left out.
fn runs_programs(name: &str) -> bool {
    let section = name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let key = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match key.as_str() {
        "clean" | "smudge" | "process" | "driver" | "helper" | "command" | "cmd" | "program" | "textconv" | "external"
        | "uploadpack" | "receivepack" | "vcs" | "askpass" | "sshcommand" | "gitproxy" | "defaultkeycommand"
        | "alternaterefscommand" | "recentobjectshook" | "standalonetransferagent" => true,
        // Other files with settings; programs of git-lfs.
        "path" => matches!(section.as_str(), "include" | "includeif" | "lfs"),
        "update" => section == "submodule",
        _ => false,
    }
}

/// The settings in a file, read by git itself: a reader of our own could
/// understand a crafted file differently. Included files are not followed.
fn settings(file: &Path) -> std::io::Result<Vec<(String, String)>> {
    let mut cmd = Command::new("git");
    // Run outside of any repository, so nothing else is read.
    cmd.args(["config", "--no-includes", "--list", "-z", "--file"])
        .arg(plain(file))
        .current_dir(std::env::temp_dir())
        .env("GIT_DIR", NULL_HOOKS)
        .stdin(std::process::Stdio::null());
    no_console(&mut cmd);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let list = String::from_utf8_lossy(&out.stdout);
    let pairs = list.split('\0').filter(|r| !r.is_empty());
    Ok(pairs.map(|r| r.split_once('\n').unwrap_or((r, ""))).map(|(k, v)| (k.to_string(), v.to_string())).collect())
}

type Seen = std::collections::HashMap<PathBuf, (std::time::SystemTime, u64, Vec<(String, String)>)>;

/// `settings`, remembered until the file changes.
fn settings_cached(file: &Path) -> std::io::Result<Vec<(String, String)>> {
    static SEEN: OnceLock<Mutex<Seen>> = OnceLock::new();
    let meta = std::fs::metadata(file)?;
    if !meta.is_file() || meta.len() > 1 << 20 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let stamp = (meta.modified()?, meta.len());
    let seen = SEEN.get_or_init(Default::default);
    if let Some((time, len, found)) = seen.lock().unwrap_or_else(|e| e.into_inner()).get(file)
        && (*time, *len) == stamp
    {
        return Ok(found.clone());
    }
    let found = settings(file)?;
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() > 500 {
        seen.clear();
    }
    seen.insert(file.to_path_buf(), (stamp.0, stamp.1, found.clone()));
    Ok(found)
}

/// Program-running keys found in the config of the repository rooted at
/// `root` and of its submodules. An unreadable (but existing) config counts
/// as risky.
pub fn repo_risk(root: &Path) -> Vec<String> {
    let keys = own_risk(root);
    if keys.is_empty() { submodule_risk(root) } else { keys }
}

/// More submodules than this are not looked through, the answer is "risky".
const MAX_SUBMODULES: usize = 2000;

/// `repo_risk` for the submodules, and theirs. `git add -A`, `git stash -u`
/// and others start `git status` inside every submodule, where its own config
/// counts. Which folders are submodules is up to the index: `.gitmodules` need
/// not name them, and their git directory need not be in `.git/modules`.
fn submodule_risk(root: &Path) -> Vec<String> {
    let unreadable = || vec!["config.unreadable".to_string()];
    let mut todo = vec![root.to_path_buf()];
    let mut seen = std::collections::HashSet::new();
    while let Some(dir) = todo.pop() {
        if !seen.insert(std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone())) {
            continue;
        }
        let Some(gd) = resolve_git_dir(&dir) else { return unreadable() };
        let mut keys = gitmodules_risk(&dir);
        let mut modules = Vec::new();
        module_git_dirs(&gd.join("modules"), &mut modules);
        if let Some(common) = pointer(&gd.join("commondir")) {
            module_git_dirs(&gd.join(common).join("modules"), &mut modules);
        }
        if seen.len() + modules.len() > MAX_SUBMODULES {
            return unreadable();
        }
        for module in modules {
            keys.extend(config_risk(&module, None));
        }
        // Git itself runs here only once all that is known to be harmless.
        if keys.is_empty() {
            let Ok(links) = gitlinks(&dir, &gd) else { return unreadable() };
            for sub in links.into_iter().map(|l| dir.join(l)).filter(|s| s.join(".git").exists()) {
                keys.extend(own_risk(&sub));
                todo.push(sub);
            }
        }
        if !keys.is_empty() {
            return keys;
        }
    }
    Vec::new()
}

/// What has no place in a `.gitmodules`. Git reads only `submodule.*` from it,
/// and a broken one (a merge conflict) stops git, so that is no risk.
fn gitmodules_risk(dir: &Path) -> Vec<String> {
    let found = settings_cached(&dir.join(".gitmodules")).unwrap_or_default();
    let odd = |name: &str, value: &str| {
        let name = name.to_ascii_lowercase();
        if name.starts_with("submodule.") && name.ends_with(".update") {
            // "rebase", "merge" and the like are fine, "!command" is not.
            return value.trim_start().starts_with('!');
        }
        runs_programs(&name) || matches!(name.as_str(), "core.fsmonitor" | "core.hookspath")
    };
    found.into_iter().filter(|(name, value)| odd(name, value)).map(|(name, _)| name).collect()
}

/// The git directories below `modules`. The name of a submodule may have
/// slashes, and a submodule has `modules` of its own.
fn module_git_dirs(modules: &Path, out: &mut Vec<PathBuf>) {
    for item in std::fs::read_dir(modules).into_iter().flatten().flatten() {
        if out.len() > MAX_SUBMODULES {
            return;
        }
        let p = item.path();
        if !item.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if p.join("HEAD").exists() || p.join("config").exists() {
            module_git_dirs(&p.join("modules"), out);
            out.push(p);
        } else {
            module_git_dirs(&p, out);
        }
    }
}

/// The submodules in the index of the repository `dir` with the git directory
/// `gd`, remembered until the index changes.
fn gitlinks(dir: &Path, gd: &Path) -> std::io::Result<Vec<PathBuf>> {
    type Links = std::collections::HashMap<PathBuf, (std::time::SystemTime, u64, Vec<PathBuf>)>;
    static SEEN: OnceLock<Mutex<Links>> = OnceLock::new();
    let index = gd.join("index");
    let Ok(meta) = std::fs::metadata(&index) else { return Ok(Vec::new()) };
    let stamp = (meta.modified()?, meta.len());
    let seen = SEEN.get_or_init(Default::default);
    if let Some((time, len, found)) = seen.lock().unwrap_or_else(|e| e.into_inner()).get(&index)
        && (*time, *len) == stamp
    {
        return Ok(found.clone());
    }
    let out = match git(dir).args(["ls-files", "--stage", "-z"]).output() {
        Ok(out) => out,
        // Without git nothing can be run either.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    // An index that git cannot read here is of no use to its other commands.
    if !out.status.success() {
        return Ok(Vec::new());
    }
    // "<mode> <object> <stage>\t<path>"
    let links = out.stdout.split(|b| *b == 0).filter(|r| r.starts_with(b"160000 "));
    let found: Vec<PathBuf> =
        links.filter_map(|r| r.iter().position(|b| *b == b'\t').map(|tab| os_path(&r[tab + 1..]))).collect();
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() > 500 {
        seen.clear();
    }
    seen.insert(index, (stamp.0, stamp.1, found.clone()));
    Ok(found)
}

fn os_path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        std::ffi::OsStr::from_bytes(bytes).into()
    }
    #[cfg(not(unix))]
    {
        String::from_utf8_lossy(bytes).into_owned().into()
    }
}

/// `repo_risk` without the submodules.
fn own_risk(root: &Path) -> Vec<String> {
    match resolve_git_dir(root) {
        Some(gd) => config_risk(&gd, Some(root)),
        None => vec!["config.unreadable".to_string()],
    }
}

/// Program-running keys in the config of the git directory `gd`, whose work
/// tree should be `root`, if that is known.
fn config_risk(gd: &Path, root: Option<&Path>) -> Vec<String> {
    let unreadable = || vec!["config.unreadable".to_string()];
    let Some(files) = local_config_files(gd) else { return unreadable() };
    let mut keys = Vec::new();
    for f in files {
        if std::fs::symlink_metadata(&f).is_err() {
            continue;
        }
        match settings_cached(&f) {
            Ok(found) => {
                for (name, value) in found {
                    // Files of another folder would be changed as if they
                    // belonged here. Submodules name their own folder.
                    let elsewhere = name.eq_ignore_ascii_case("core.worktree")
                        && root.is_some_and(|r| std::fs::canonicalize(gd.join(&value)).ok() != std::fs::canonicalize(r).ok());
                    if (elsewhere || runs_programs(&name)) && !keys.contains(&name) {
                        keys.push(name);
                    }
                }
            }
            // Without git nothing can be run either.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => keys.extend(unreadable()),
        }
    }
    keys
}

/// A folder git before 2.38 takes for a repository although it has no `.git`.
fn looks_bare(dir: &Path) -> bool {
    dir.join("HEAD").exists() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// Whether git may run in `dir`: no dangerous repo-local config, or trusted.
pub fn auto_query_allowed(dir: &Path) -> bool {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let fine = |root: &Path| is_trusted(root) || repo_risk(root).is_empty();
    let root = repo_root(&dir);
    if dir.ancestors().take_while(|a| Some(*a) != root.as_deref()).any(looks_bare) {
        return false;
    }
    let Some(root) = root else { return true };
    // With the separator in a name the ceiling cannot be given to git, so it
    // may climb: then every repository above counts.
    if root.to_string_lossy().contains(LIST_SEPARATOR) {
        return root.ancestors().filter(|a| a.join(".git").exists()).all(fine);
    }
    fine(&root)
}

/// A harmless-looking repository with a submodule that runs a program as soon
/// as git looks for changes in it.
#[cfg(test)]
pub mod submodule_trap {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, UNIX_EPOCH};

    pub struct Trap {
        _dir: tempfile::TempDir,
        /// The outer repository: `top` is changed, `sub` is the submodule.
        pub repo: PathBuf,
        ran: PathBuf,
    }

    impl Trap {
        pub fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(dir.path()).unwrap();
            let (repo, ran) = (base.join("repo"), base.join("ran"));
            let sub = repo.join("sub");
            std::fs::create_dir_all(&sub).unwrap();

            git(&sub, &["init", "-q", "-b", "main"]);
            std::fs::write(sub.join(".gitattributes"), "* filter=trap\n").unwrap();
            std::fs::write(sub.join("file"), "a\n").unwrap();
            git(&sub, &["add", "-A"]);
            git(&sub, &["commit", "-q", "-m", "sub"]);
            let program = format!("echo x > '{}'; cat", super::plain(&ran).to_string_lossy());
            git(&sub, &["config", "filter.trap.clean", &program]);

            git(&repo, &["init", "-q", "-b", "main"]);
            // The repository itself can ask git to look into the submodule.
            let modules = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n";
            std::fs::write(repo.join(".gitmodules"), modules).unwrap();
            std::fs::write(repo.join("top"), "one\n").unwrap();
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "-q", "-m", "top"]);
            std::fs::write(repo.join("top"), "one\ntwo\n").unwrap();

            // Same size, other time: git has to read the file to compare it.
            let file = std::fs::File::options().write(true).open(sub.join("file")).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
            drop(file);

            let trap = Self { _dir: dir, repo, ran };
            let _ = std::fs::remove_file(&trap.ran);
            git(&trap.repo, &["status", "--porcelain"]);
            assert!(trap.sprung(), "the trap must work, or the tests prove nothing");
            std::fs::remove_file(&trap.ran).unwrap();
            // The trust check sees it. The tests are about what is left when
            // the user trusts the repository (in memory only, not saved).
            assert_eq!(super::repo_risk(&trap.repo), ["filter.trap.clean"]);
            let mut trusted = super::trusted_cache().lock().unwrap_or_else(|e| e.into_inner());
            trusted.get_or_insert_with(super::load_trusted).push(super::norm(&trap.repo));
            drop(trusted);
            trap
        }

        /// Whether the program of the submodule ran.
        pub fn sprung(&self) -> bool {
            self.ran.exists()
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let mut cmd = super::build(dir, false);
        for setting in ["user.name=Ann", "user.email=ann@example.org", "commit.gpgsign=false", "core.autocrlf=false"] {
            cmd.arg("-c").arg(setting);
        }
        let out = cmd.args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_runs_nothing_from_a_submodule() {
        let trap = submodule_trap::Trap::new();
        // Trusted, so the check does not stop this.
        assert!(auto_query_allowed(&trap.repo));
        let out = git(&trap.repo).args(["status", "--porcelain=v1", "-z", IGNORE_SUBMODULES]).output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b" M top\0");
        assert!(!trap.sprung());
    }

    fn args(c: &Command) -> Vec<String> {
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn helper_adds_hardening() {
        let c = build(Path::new("/x"), false);
        let a = args(&c);
        for want in ["core.fsmonitor=false", "core.pager=cat", "protocol.ext.allow=never"] {
            assert!(a.iter().any(|s| s == want), "{want} missing in {a:?}");
        }
        assert!(a.iter().any(|s| s.starts_with("core.hooksPath=")));
        assert!(a.windows(2).any(|w| w[0] == "-C" && w[1] == "/x"));
        let envs: Vec<_> = c.get_envs().collect();
        for k in ["GIT_OPTIONAL_LOCKS", "GIT_TERMINAL_PROMPT", "GIT_PAGER"] {
            assert!(envs.iter().any(|(n, v)| *n == k && v.is_some()), "{k}");
        }
        assert!(envs.iter().any(|(n, v)| *n == "GIT_EXTERNAL_DIFF" && v.is_none()));
    }

    #[test]
    fn trusted_repo_keeps_hooks() {
        let a = args(&build(Path::new("/x"), true));
        assert!(!a.iter().any(|s| s.starts_with("core.hooksPath=")));
    }

    /// A folder of its own for one test.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("folderfox-gitcmd-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(dir).unwrap())
        }

        /// An empty repository in `sub` whose config also has `config`.
        fn repo(&self, sub: &str, config: &str) -> PathBuf {
            let dir = self.0.join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            assert!(build(&dir, false).args(["init", "-q"]).status().unwrap().success());
            let file = dir.join(".git/config");
            let old = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, format!("{config}\n{old}")).unwrap();
            dir
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detects_dangerous_config() {
        let d = Dir::new("danger");
        let t = "[core]\n\tgitProxy = ./evil.sh\n[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n[include]\n\tpath = ../x\n[includeIf \"gitdir:/a/\"]\n\tpath = y\n[gpg]\n\tprogram = foo\n[gpg \"ssh\"]\n\tprogram = bar\n[core]\n\tsshCommand = nc\n[filter.old]\n\tsmudge = x\n[merge \"m\"]\n\tdriver = x\n[credential \"https://h\"]\n\thelper = !x\n[remote \"o\"]\n\tuploadpack = x\n[submodule \"s\"]\n\tupdate = !x\n[core]\n\tworktree = ../..\n";
        let k = repo_risk(&d.repo("r", t));
        for want in [
            "core.gitproxy",
            "filter.lfs.clean",
            "include.path",
            "includeif.gitdir:/a/.path",
            "gpg.program",
            "gpg.ssh.program",
            "core.sshcommand",
            "filter.old.smudge",
            "merge.m.driver",
            "credential.https://h.helper",
            "remote.o.uploadpack",
            "submodule.s.update",
            "core.worktree",
        ] {
            assert!(k.iter().any(|s| s == want), "{want} missing in {k:?}");
        }
    }

    #[test]
    fn crafted_config_does_not_hide_a_program() {
        let d = Dir::new("crafted");
        // The second header is text of the value before it.
        assert_eq!(repo_risk(&d.repo("a", "[filter \"x\"]\n\trequired = a \\\n[core]\n\tclean = evil")), ["filter.x.clean"]);
        assert_eq!(repo_risk(&d.repo("b", "\u{feff}[filter \"x\"]\n\tclean = evil")), ["filter.x.clean"]);
        assert_eq!(repo_risk(&d.repo("c", "[filter \"x\"] clean = evil")), ["filter.x.clean"]);
        assert_eq!(repo_risk(&d.repo("d", "[broken")), ["config.unreadable"]);
    }

    /// `outer` with the committed submodule `sub`, whose git directory is in
    /// `.git/modules`, or in `sub` itself as in an unpacked archive.
    fn with_submodule(d: &Dir, outer: &str, absorbed: bool, gitmodules: bool) -> PathBuf {
        let outer = d.repo(outer, "");
        let sub = outer.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let run = |dir: &Path, args: &[&str]| {
            let mut cmd = build(dir, false);
            let out = cmd.args(["-c", "user.name=Ann", "-c", "user.email=ann@example.org", "-c", "commit.gpgsign=false"]).args(args).output();
            let out = out.unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&sub, &["init", "-q"]);
        run(&sub, &["commit", "-q", "--allow-empty", "-m", "sub"]);
        if gitmodules {
            let text = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n\tupdate = rebase\n";
            std::fs::write(outer.join(".gitmodules"), text).unwrap();
        }
        run(&outer, &["add", "-A"]);
        if absorbed {
            run(&outer, &["submodule", "absorbgitdirs"]);
            assert!(outer.join(".git/modules/sub/config").is_file() && sub.join(".git").is_file());
        }
        outer
    }

    fn add_line(file: &Path, line: &str) {
        let old = std::fs::read_to_string(file).unwrap_or_default();
        std::fs::write(file, format!("{old}{line}\n")).unwrap();
    }

    #[test]
    fn submodule_config_counts() {
        let d = Dir::new("submodules");
        let evil = "[filter \"x\"]\n\tclean = evil";
        // The usual place, `core.worktree` of the submodule included.
        let a = with_submodule(&d, "a", true, true);
        assert_eq!(repo_risk(&a), Vec::<String>::new());
        assert!(auto_query_allowed(&a) && auto_query_allowed(&a.join("sub")));
        add_line(&a.join(".git/modules/sub/config"), evil);
        assert_eq!(repo_risk(&a), ["filter.x.clean"]);
        assert!(!auto_query_allowed(&a));
        // Its own git directory, not named in a `.gitmodules`.
        let b = with_submodule(&d, "b", false, false);
        assert_eq!(repo_risk(&b), Vec::<String>::new());
        add_line(&b.join("sub/.git/config"), evil);
        assert_eq!(repo_risk(&b), ["filter.x.clean"]);
        // A submodule of a submodule.
        let c = with_submodule(&d, "c", false, true);
        let inner = c.join("sub/deep");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(build(&inner, false).args(["init", "-q"]).status().unwrap().success());
        let ident = ["-c", "user.name=Ann", "-c", "user.email=ann@example.org", "-c", "commit.gpgsign=false"];
        assert!(build(&inner, false).args(ident).args(["commit", "-q", "--allow-empty", "-m", "x"]).status().unwrap().success());
        assert!(build(&c.join("sub"), false).args(["add", "-A"]).output().unwrap().status.success());
        assert_eq!(repo_risk(&c), Vec::<String>::new());
        add_line(&inner.join(".git/config"), evil);
        assert_eq!(repo_risk(&c), ["filter.x.clean"]);
        // A name with a slash, not checked out.
        let e = d.repo("e", "");
        std::fs::create_dir_all(e.join(".git/modules/libs/foo")).unwrap();
        add_line(&e.join(".git/modules/libs/foo/config"), "[core]\n\tsshCommand = nc");
        assert_eq!(repo_risk(&e), ["core.sshcommand"]);
    }

    #[test]
    fn gitmodules_with_commands_counts() {
        let d = Dir::new("gitmodules");
        let r = d.repo("r", "");
        let with = |text: &str| {
            std::fs::write(r.join(".gitmodules"), text).unwrap();
            repo_risk(&r)
        };
        assert_eq!(with("[submodule \"s\"]\n\tpath = s\n\turl = https://x/y\n\tupdate = merge\n"), Vec::<String>::new());
        assert_eq!(with("[submodule \"s\"]\n\tpath = s\n\tupdate = !evil -a\n"), ["submodule.s.update"]);
        assert_eq!(with("[core]\n\tfsmonitor = ./evil.sh\n"), ["core.fsmonitor"]);
        assert_eq!(with("[core]\n\thooksPath = hooks/evil\n"), ["core.hookspath"]);
        assert_eq!(with("[filter \"some\"]\n\tclean = evil\n"), ["filter.some.clean"]);
        // In the middle of a merge the repository must stay usable.
        assert_eq!(with("<<<<<<< HEAD\n[submodule \"s\"]\n=======\n>>>>>>> x\n"), Vec::<String>::new());
    }

    #[test]
    fn plain_config_is_safe() {
        let d = Dir::new("plain");
        let t = "# c\n[remote \"origin\"]\n\turl = https://x/y.git\n[branch \"main\"]\n\tremote = origin\n[user]\n\tname = a";
        let r = d.repo("r", t);
        assert_eq!(repo_risk(&r), Vec::<String>::new());
        assert!(auto_query_allowed(&r));
        std::fs::create_dir_all(r.join("sub")).unwrap();
        assert!(auto_query_allowed(&r.join("sub")));
    }

    #[test]
    fn git_stays_in_the_repository_that_was_checked() {
        let d = Dir::new("climb");
        let outer = d.repo("outer", "[filter \"x\"]\n\tclean = evil");
        let inner = outer.join("inner");
        std::fs::create_dir_all(inner.join(".git")).unwrap();
        assert!(!auto_query_allowed(&outer));
        let found = |dir: &Path| git(dir).args(["rev-parse", "--absolute-git-dir"]).output().unwrap().status.success();
        assert!(found(&outer) && !found(&inner));
        // A folder that is a git directory itself.
        let clean = d.repo("clean", "");
        // A busy Windows holds new files for a moment (virus scanner).
        let moved = (0..50).any(|_| {
            std::fs::rename(outer.join(".git"), clean.join("bare")).is_ok() || {
                std::thread::sleep(std::time::Duration::from_millis(100));
                false
            }
        });
        assert!(moved);
        assert!(auto_query_allowed(&clean) && !auto_query_allowed(&clean.join("bare")));
    }

    #[test]
    fn branch_precheck() {
        assert!(branch_name_precheck("feature/x"));
        for bad in ["", "-D", "--upload-pack=x", "a b", "@{-1}", "a\nb"] {
            assert!(!branch_name_precheck(bad), "{bad}");
        }
    }

    #[test]
    fn repo_risk_reads_gitdir_pointer() {
        let base = std::env::temp_dir().join(format!("folderfox-gitcmd-{}", std::process::id()));
        let real = base.join("real");
        let wt = base.join("wt");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(real.join("config"), "[filter \"a\"]\n clean = x\n").unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", real.display())).unwrap();
        assert_eq!(repo_risk(&wt), vec!["filter.a.clean".to_string()]);
        let _ = std::fs::remove_dir_all(&base);
    }
}
