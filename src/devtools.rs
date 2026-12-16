//! Programs of a developer: code editors and terminals found on this
//! computer, and starting the editor chosen in the settings.

use std::path::{Path, PathBuf};

use crate::i18n::{tr, trf};

/// A program to choose in the settings: its name and the command stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub command: String,
}

#[cfg(windows)]
fn quoted(p: &Path) -> String {
    let p = p.to_string_lossy();
    if p.contains(char::is_whitespace) { format!("\"{p}\"") } else { p.into_owned() }
}

fn is_executable_file(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Full path of an executable program in an explicit `PATH`-style search list.
pub(crate) fn find_in_path(name: &str, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| is_executable_file(p))
}

/// Full path of an executable program in PATH.
pub fn in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_in_path(name, &path)
}

/// On Linux, `/sbin/zed` and `/usr/sbin/zed` are the OpenZFS Event Daemon,
/// NOT the Zed code editor. Reject `sbin` paths and verify the binary belongs
/// to the real Zed editor.
#[cfg(not(windows))]
fn is_real_zed_editor(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if s.starts_with("/sbin/") || s.starts_with("/usr/sbin/") || s.contains("/sbin/") {
        return false;
    }
    if let Ok(real) = std::fs::canonicalize(path) {
        let rs = real.to_string_lossy();
        if rs.starts_with("/sbin/") || rs.starts_with("/usr/sbin/") || rs.contains("/sbin/") {
            return false;
        }
        // Official Zed tarball/package installs under `zed.app` or `zed-editor` or `~/.local`.
        if rs.contains("zed.app") || rs.contains("zed-editor") || rs.contains("zeditor") {
            return true;
        }
    }
    // Check for a Zed desktop entry so random `zed` binaries aren't misidentified.
    let home_apps = dirs::data_local_dir().map(|d| d.join("applications"));
    let dirs_to_check = [
        home_apps.as_deref(),
        Some(Path::new("/usr/share/applications")),
        Some(Path::new("/usr/local/share/applications")),
    ];
    for dir in dirs_to_check.into_iter().flatten() {
        for desktop in ["dev.zed.Zed.desktop", "zed.desktop", "zeditor.desktop"] {
            if dir.join(desktop).is_file() {
                return true;
            }
        }
    }
    false
}

#[cfg(not(windows))]
fn has_flatpak_app(app_id: &str) -> bool {
    if in_path("flatpak").is_none() {
        return false;
    }
    let user_dir = dirs::data_local_dir().map(|d| d.join("flatpak/app").join(app_id));
    let sys_dir = Path::new("/var/lib/flatpak/app").join(app_id);
    user_dir.is_some_and(|d| d.is_dir()) || sys_dir.is_dir()
}

/// Installed editors. Looks at the disk: not for the UI thread.
pub fn editors() -> Vec<Tool> {
    #[cfg(windows)]
    {
        let mut out: Vec<Tool> = folderfox_win::win_extras::detect_editors()
            .into_iter()
            .map(|e| Tool { name: e.name, command: quoted(&e.program) })
            .collect();
        let mut seen: std::collections::HashSet<String> = out.iter().map(|t| t.name.clone()).collect();
        for (name, exe) in [
            ("VSCodium", "codium.cmd"),
            ("Neovide", "neovide.exe"),
            ("Neovim", "nvim.exe"),
            ("Vim", "vim.exe"),
            ("Helix", "hx.exe"),
            ("IntelliJ IDEA", "idea64.exe"),
            ("RustRover", "rustrover64.exe"),
            ("CLion", "clion64.exe"),
            ("PyCharm", "pycharm64.exe"),
        ] {
            if !seen.contains(name)
                && let Some(p) = in_path(exe)
            {
                seen.insert(name.into());
                out.push(Tool { name: name.into(), command: quoted(&p) });
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        const KNOWN: [(&str, &str); 27] = [
            ("VS Code", "code"),
            ("VSCodium", "codium"),
            ("Cursor", "cursor"),
            ("Zed", "zeditor"),
            ("Zed", "zed"),
            ("Windsurf", "windsurf"),
            ("Sublime Text", "subl"),
            ("Neovide", "neovide"),
            ("Neovim-Qt", "nvim-qt"),
            ("GVim", "gvim"),
            ("Neovim", "nvim"),
            ("Vim", "vim"),
            ("Helix", "hx"),
            ("Micro", "micro"),
            ("Nano", "nano"),
            ("IntelliJ IDEA", "idea"),
            ("RustRover", "rustrover"),
            ("CLion", "clion"),
            ("PyCharm", "pycharm"),
            ("GoLand", "goland"),
            ("WebStorm", "webstorm"),
            ("Kate", "kate"),
            ("GNOME Text Editor", "gnome-text-editor"),
            ("gedit", "gedit"),
            ("Mousepad", "mousepad"),
            ("Geany", "geany"),
            ("Emacs", "emacs"),
        ];
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (name, bin) in KNOWN {
            if seen.contains(name) {
                continue;
            }
            let Some(found) = in_path(bin) else { continue };
            if bin == "zed" && !is_real_zed_editor(&found) {
                continue;
            }
            seen.insert(name);
            out.push(Tool { name: name.to_string(), command: bin.to_string() });
        }
        // Flatpak GUI editors (only if native binary wasn't already found).
        for (name, app_id) in [
            ("VS Code", "com.visualstudio.code"),
            ("VSCodium", "com.vscodium.codium"),
            ("Zed", "dev.zed.Zed"),
            ("Sublime Text", "com.sublimetext.three"),
            ("Kate", "org.kde.kate"),
        ] {
            if !seen.contains(name) && has_flatpak_app(app_id) {
                seen.insert(name);
                out.push(Tool { name: name.to_string(), command: format!("flatpak run {app_id}") });
            }
        }
        out
    }
}

/// Installed terminals. "preset:" commands are started in the folder
/// without it on the command line, see `ops::open_terminal`.
pub fn terminals() -> Vec<Tool> {
    let tool = |name: &str, command: String| Tool { name: name.into(), command };
    #[cfg(windows)]
    {
        let mut out = Vec::new();
        if in_path("wt.exe").is_some() {
            out.push(tool("Windows Terminal", "wt.exe -d {dir}".into()));
        }
        for (name, exe) in [("PowerShell 7", "pwsh.exe"), ("Windows PowerShell", "powershell.exe"), ("cmd", "cmd.exe")] {
            if in_path(exe).is_some() {
                out.push(tool(name, format!("preset:{exe}")));
            }
        }
        let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default();
        let bash = program_files.join(r"Git\git-bash.exe");
        if bash.is_file() {
            out.push(tool("Git Bash", format!("preset:{}", bash.display())));
        }
        for (name, exe, args) in [("WezTerm", "wezterm-gui.exe", "start --cwd"), ("Alacritty", "alacritty.exe", "--working-directory")] {
            if let Some(p) = in_path(exe) {
                out.push(tool(name, format!("{} {args}", quoted(&p))));
            }
        }
        out
    }
    #[cfg(not(windows))]
    {
        const KNOWN: [(&str, &str, &str); 18] = [
            ("kitty", "kitty", "--directory"),
            ("foot", "foot", "--working-directory"),
            ("Alacritty", "alacritty", "--working-directory"),
            ("WezTerm", "wezterm", "start --cwd"),
            ("Ghostty", "ghostty", "--working-directory={dir}"),
            ("Rio", "rio", "--working-dir"),
            ("Konsole", "konsole", "--workdir"),
            ("GNOME Console", "kgx", "--working-directory={dir}"),
            ("GNOME Terminal", "gnome-terminal", "--working-directory={dir}"),
            ("Ptyxis", "ptyxis", "--new-window --working-directory"),
            ("Xfce Terminal", "xfce4-terminal", "--working-directory={dir}"),
            ("Tilix", "tilix", "--working-directory={dir}"),
            ("Terminator", "terminator", "--working-directory={dir}"),
            ("MATE Terminal", "mate-terminal", "--working-directory={dir}"),
            ("LXTerminal", "lxterminal", "--working-directory={dir}"),
            ("Sakura", "sakura", "-d"),
            ("URxvt", "urxvt", "-cd"),
            ("xterm", "xterm", ""),
        ];
        KNOWN
            .iter()
            .filter(|(_, bin, _)| in_path(bin).is_some())
            .map(|(name, bin, args)| {
                tool(name, if args.is_empty() { format!("preset:{bin}") } else { format!("{bin} {args}") })
            })
            .collect()
    }
}

/// What a command is called in a menu: the known name, else the program.
pub fn name_of(command: &str) -> String {
    let parts = crate::ops::split_command(command);
    if parts.first().map(String::as_str) == Some("flatpak")
        && parts.get(1).map(String::as_str) == Some("run")
        && let Some(app_id) = parts.get(2)
    {
        return match app_id.as_str() {
            "com.visualstudio.code" => "VS Code",
            "com.vscodium.codium" => "VSCodium",
            "dev.zed.Zed" => "Zed",
            "com.sublimetext.three" => "Sublime Text",
            "org.kde.kate" => "Kate",
            other => other.rsplit('.').next().unwrap_or(other),
        }
        .to_string();
    }
    let program = parts.into_iter().next().unwrap_or_default();
    let stem = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".cmd")).unwrap_or(stem);
    let known = match stem.to_ascii_lowercase().as_str() {
        "code" => "VS Code",
        "codium" => "VSCodium",
        "cursor" => "Cursor",
        "zed" | "zeditor" => "Zed",
        "windsurf" => "Windsurf",
        "subl" | "sublime_text" => "Sublime Text",
        "nvim" => "Neovim",
        "vim" => "Vim",
        "gvim" => "GVim",
        "neovide" => "Neovide",
        "hx" | "helix" => "Helix",
        "nano" => "Nano",
        "micro" => "Micro",
        "idea" | "idea64" => "IntelliJ IDEA",
        "rustrover" | "rustrover64" => "RustRover",
        "clion" | "clion64" => "CLion",
        "pycharm" | "pycharm64" => "PyCharm",
        "goland" | "goland64" => "GoLand",
        "webstorm" | "webstorm64" => "WebStorm",
        "kate" => "Kate",
        _ => stem,
    };
    known.to_string()
}

/// True when `program` is a terminal-based (TUI) editor that needs a terminal
/// emulator to run interactively on Unix.
#[cfg(not(windows))]
fn is_tui_editor(program: &str) -> bool {
    let stem = program.rsplit('/').next().unwrap_or(program);
    matches!(stem, "vim" | "nvim" | "vi" | "hx" | "helix" | "nano" | "micro")
}

/// Spawns `program` + `args` inside the first available Linux terminal emulator.
#[cfg(not(windows))]
fn spawn_in_terminal(program: &str, args: &[std::ffi::OsString]) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let candidates: &[(&str, &[&str])] = &[
        ("kitty", &["-e"]),
        ("foot", &["--"]),
        ("alacritty", &["-e"]),
        ("wezterm", &["start", "--"]),
        ("ghostty", &["-e"]),
        ("konsole", &["-e"]),
        ("kgx", &["--"]),
        ("gnome-terminal", &["--"]),
        ("ptyxis", &["--new-window", "--"]),
        ("xfce4-terminal", &["-x"]),
        ("tilix", &["-e"]),
        ("terminator", &["-x"]),
        ("x-terminal-emulator", &["-e"]),
        ("xterm", &["-e"]),
    ];
    let env_term = std::env::var("TERMINAL").ok().filter(|t| !t.trim().is_empty());
    let mut order: Vec<(String, Vec<&str>)> = Vec::new();
    if let Some(t) = env_term {
        order.push((t, vec!["-e"]));
    }
    for (bin, flag) in candidates {
        if in_path(bin).is_some() {
            order.push(((*bin).to_string(), flag.to_vec()));
        }
    }
    for (term, flags) in order {
        let mut c = Command::new(&term);
        c.args(&flags).arg(program).args(args);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(mut child) = c.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
    }
    Err(trf("не удалось запустить: {}", &[&program]))
}

/// The program and its arguments for `command` with `targets`.
fn editor_args(command: &str, targets: &[PathBuf]) -> Option<(String, Vec<std::ffi::OsString>)> {
    let mut parts = crate::ops::split_command(command).into_iter();
    let program = parts.next()?;
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let mut placed = false;
    for part in parts {
        if part == "{path}" {
            placed = true;
            args.extend(targets.iter().map(|t| t.into()));
        } else {
            args.push(part.into());
        }
    }
    if !placed {
        args.extend(targets.iter().map(|t| t.into()));
    }
    Some((program, args))
}

pub fn open_editor(command: &str, targets: &[PathBuf]) -> Result<(), String> {
    let (program, args) = editor_args(command, targets).ok_or_else(|| tr("Редактор не задан").to_string())?;
    #[cfg(not(windows))]
    if is_tui_editor(&program) {
        return spawn_in_terminal(&program, &args);
    }
    let mut c = std::process::Command::new(&program);
    c.args(args);
    #[cfg(not(windows))]
    {
        use std::process::Stdio;
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    }
    let mut child = c.spawn().map_err(|_| trf("не удалось запустить: {}", &[&program]))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{editor_args, name_of};
    use std::path::PathBuf;

    #[test]
    fn commands_take_the_files() {
        let files = [PathBuf::from("/a b/c.rs"), PathBuf::from("/d")];
        let (p, a) = editor_args("\"/opt/my editor/code\" --reuse-window", &files).unwrap();
        assert_eq!((p.as_str(), a.len()), ("/opt/my editor/code", 3));
        assert_eq!(a[1], "/a b/c.rs");
        let (_, a) = editor_args("subl {path} --new-window", &files).unwrap();
        assert_eq!(a, ["/a b/c.rs", "/d", "--new-window"]);
        assert!(editor_args("  ", &files).is_none());
    }

    #[test]
    fn editors_are_called_by_name() {
        assert_eq!(name_of(r#""C:\Program Files\Microsoft VS Code\Code.exe" -n"#), "VS Code");
        assert_eq!(name_of("zeditor"), "Zed");
        assert_eq!(name_of("/usr/bin/nvim-qt"), "nvim-qt");
        assert_eq!(name_of("vim"), "Vim");
        assert_eq!(name_of("nvim"), "Neovim");
        assert_eq!(name_of("hx"), "Helix");
        assert_eq!(name_of("flatpak run dev.zed.Zed"), "Zed");
    }

    #[cfg(not(windows))]
    #[test]
    fn zfs_event_daemon_is_not_zed_editor() {
        assert!(!super::is_real_zed_editor(std::path::Path::new("/sbin/zed")));
        assert!(!super::is_real_zed_editor(std::path::Path::new("/usr/sbin/zed")));

        let tmp = tempfile::tempdir().unwrap();
        let zed_app_bin = tmp.path().join("zed.app").join("bin").join("zed");
        std::fs::create_dir_all(zed_app_bin.parent().unwrap()).unwrap();
        std::fs::write(&zed_app_bin, b"#!/bin/sh\n").unwrap();
        assert!(super::is_real_zed_editor(&zed_app_bin));
    }

    #[test]
    fn find_in_path_checks_executable_bit_and_finds_editors() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();

        let nvim = bin_dir.join("nvim");
        let hx = bin_dir.join("hx");
        let non_exec = bin_dir.join("vim");
        std::fs::write(&nvim, b"#!/bin/sh\n").unwrap();
        std::fs::write(&hx, b"#!/bin/sh\n").unwrap();
        std::fs::write(&non_exec, b"not executable\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&nvim, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&hx, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        }

        let path_var = std::env::join_paths([&bin_dir]).unwrap();
        assert_eq!(super::find_in_path("nvim", &path_var), Some(nvim));
        assert_eq!(super::find_in_path("hx", &path_var), Some(hx));
        assert_eq!(super::find_in_path("missing-editor", &path_var), None);
        #[cfg(unix)]
        assert_eq!(
            super::find_in_path("vim", &path_var),
            None,
            "non-executable files in PATH must be ignored on Unix"
        );
    }
}
