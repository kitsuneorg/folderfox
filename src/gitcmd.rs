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
const HARDENING: &[&str] = &["core.fsmonitor=false", "core.pager=cat", "protocol.ext.allow=never"];

/// Builds a hardened `git -C <dir>` command. Hooks are disabled unless the
/// repository was explicitly trusted by the user.
pub fn git(dir: &Path) -> Command {
    let allow_hooks = repo_root(dir).is_some_and(|r| is_trusted(&r));
    build(dir, allow_hooks)
}

fn build(dir: &Path, allow_hooks: bool) -> Command {
    let mut cmd = Command::new("git");
    for kv in HARDENING {
        cmd.arg("-c").arg(kv);
    }
    if !allow_hooks {
        cmd.arg("-c").arg(format!("core.hooksPath={NULL_HOOKS}"));
    }
    cmd.arg("-C").arg(dir);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env_remove("GIT_EXTERNAL_DIFF")
        .env_remove("GIT_SSH_VARIANT_OVERRIDE")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Validates a new branch name: no leading `-`, no whitespace/control chars,
/// and accepted by `git check-ref-format --branch`.
pub fn valid_branch_name(dir: &Path, name: &str) -> bool {
    if !branch_name_precheck(name) {
        return false;
    }
    git(dir)
        .args(["check-ref-format", "--branch", name])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Cheap syntactic part of the branch-name check (no process spawned).
pub fn branch_name_precheck(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('@')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
}

// ---------------------------------------------------------------- repo trust

/// Directory that contains `.git` for `dir` (nearest ancestor), canonicalised.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
    let a = dir.ancestors().find(|a| a.join(".git").exists())?;
    Some(std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf()))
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

/// Resolves the git directory of the repository rooted at `root`: a `.git`
/// directory, or the target of a `.git` file (`gitdir: <path>`).
fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let target = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))?.trim();
    let p = PathBuf::from(target);
    Some(if p.is_absolute() { p } else { root.join(p) })
}

/// Repo-local config files for `root` (main config, plus the shared one for
/// linked worktrees, plus `config.worktree`).
fn local_config_files(root: &Path) -> Vec<PathBuf> {
    let Some(gd) = resolve_git_dir(root) else { return Vec::new() };
    let mut out = Vec::new();
    let mut common = gd.clone();
    if let Ok(c) = std::fs::read_to_string(gd.join("commondir")) {
        let p = PathBuf::from(c.trim());
        common = if p.is_absolute() { p } else { gd.join(p) };
    }
    out.push(common.join("config"));
    out.push(gd.join("config.worktree"));
    out.push(common.join("config.worktree"));
    out.dedup();
    out
}

/// Returns the config keys in `text` (git INI syntax) that make git run
/// programs and cannot be neutralised with a plain `-c` override.
pub fn dangerous_config_keys(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut section = String::new();
    let mut sub = String::new();
    for raw in text.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let Some(end) = rest.find(']') else { continue };
            let head = &rest[..end];
            (section, sub) = match head.split_once(char::is_whitespace) {
                Some((s, r)) => (s.to_ascii_lowercase(), r.trim().trim_matches('"').to_string()),
                None => match head.split_once('.') {
                    Some((s, r)) => (s.to_ascii_lowercase(), r.to_string()),
                    None => (head.to_ascii_lowercase(), String::new()),
                },
            };
            line = rest[end + 1..].trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
        }
        let key = line.split(['=', ' ', '\t']).next().unwrap_or("").to_ascii_lowercase();
        let bad = match (section.as_str(), key.as_str()) {
            ("filter", "clean" | "smudge" | "process") => true,
            ("include" | "includeif", "path") => true,
            ("core", "gitproxy" | "sshcommand" | "alternaterefscommand") => true,
            ("gpg", "program") => true,
            _ => false,
        };
        if bad {
            let name = if sub.is_empty() { format!("{section}.{key}") } else { format!("{section}.{sub}.{key}") };
            if !found.contains(&name) {
                found.push(name);
            }
        }
    }
    found
}

/// Program-running keys found in the repo-local config of the repository
/// rooted at `root`. An unreadable (but existing) config counts as risky.
pub fn repo_risk(root: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    for f in local_config_files(root) {
        if !f.exists() {
            continue;
        }
        match crate::util::read_limited(&f, 1 << 20) {
            Ok(b) => keys.extend(dangerous_config_keys(&String::from_utf8_lossy(&b))),
            Err(_) => keys.push("config.unreadable".to_string()),
        }
    }
    keys
}

/// Whether git may run in `dir`: no dangerous repo-local config, or trusted.
pub fn auto_query_allowed(dir: &Path) -> bool {
    let Some(root) = repo_root(dir) else { return true };
    // Resolve the unresolved (non-canonical) root too: `.git` lookups work on either.
    repo_risk(&root).is_empty() || is_trusted(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn detects_dangerous_config() {
        let t = "[core]\n\trepositoryformatversion = 0\n\tgitProxy = ./evil.sh\n[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n[include]\n\tpath = ../x\n[includeIf \"gitdir:/a/\"]\n\tpath = y\n[gpg]\n\tprogram = foo\n[gpg \"ssh\"]\n\tprogram = bar\n[core]\n\tsshCommand = nc\n[filter.old]\n\tsmudge = x\n";
        let k = dangerous_config_keys(t);
        for want in [
            "core.gitproxy",
            "filter.lfs.clean",
            "include.path",
            "includeif.gitdir:/a/.path",
            "gpg.program",
            "gpg.ssh.program",
            "core.sshcommand",
            "filter.old.smudge",
        ] {
            assert!(k.iter().any(|s| s == want), "{want} missing in {k:?}");
        }
    }

    #[test]
    fn plain_config_is_safe() {
        let t = "# c\n[core]\n\tbare = false\n\tfilemode = true\n[remote \"origin\"]\n\turl = https://x/y.git\n[branch \"main\"]\n\tremote = origin\n[user]\n\tname = a\n";
        assert!(dangerous_config_keys(t).is_empty());
        // inline key after the section header
        assert!(!dangerous_config_keys("[filter \"x\"] clean = evil").is_empty());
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
