//! Programs of a developer: code editors and terminals found on this
//! computer, and starting the editor chosen in the settings.

use std::path::PathBuf;

use crate::i18n::{tr, trf};

/// A program to choose in the settings: its name and the command stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub command: String,
}

#[cfg(windows)]
fn quoted(p: &std::path::Path) -> String {
    let p = p.to_string_lossy();
    if p.contains(char::is_whitespace) { format!("\"{p}\"") } else { p.into_owned() }
}

/// Full path of a program in PATH.
pub fn in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| p.is_file())
}

/// Installed editors. Looks at the disk: not for the UI thread.
pub fn editors() -> Vec<Tool> {
    #[cfg(windows)]
    {
        folderfox_win::win_extras::detect_editors()
            .into_iter()
            .map(|e| Tool { name: e.name, command: quoted(&e.program) })
            .collect()
    }
    #[cfg(not(windows))]
    {
        const KNOWN: [(&str, &str); 14] = [
            ("VS Code", "code"),
            ("VSCodium", "codium"),
            ("Cursor", "cursor"),
            ("Zed", "zed"),
            ("Zed", "zeditor"),
            ("Windsurf", "windsurf"),
            ("Sublime Text", "subl"),
            ("IntelliJ IDEA", "idea"),
            ("Kate", "kate"),
            ("GNOME Text Editor", "gnome-text-editor"),
            ("gedit", "gedit"),
            ("Mousepad", "mousepad"),
            ("Geany", "geany"),
            ("Emacs", "emacs"),
        ];
        KNOWN
            .iter()
            .filter(|(_, bin)| in_path(bin).is_some())
            .map(|(name, bin)| Tool { name: name.to_string(), command: bin.to_string() })
            .collect()
    }
}

/// Installed terminals. "preset:" commands are started in the folder
/// without it on the command line, see `ops::open_terminal`.
pub fn terminals() -> Vec<Tool> {
    let tool = |name: &str, command: String| Tool { name: name.into(), command };
    #[cfg(windows)]
    {
        let mut out = Vec::new();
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
        const KNOWN: [(&str, &str, &str); 11] = [
            ("kitty", "kitty", "--directory"),
            ("foot", "foot", "--working-directory"),
            ("Alacritty", "alacritty", "--working-directory"),
            ("WezTerm", "wezterm", "start --cwd"),
            ("Ghostty", "ghostty", ""),
            ("Konsole", "konsole", "--workdir"),
            ("GNOME Terminal", "gnome-terminal", "--working-directory={dir}"),
            ("Ptyxis", "ptyxis", "--new-window --working-directory"),
            ("Xfce Terminal", "xfce4-terminal", "--working-directory={dir}"),
            ("Tilix", "tilix", "--working-directory={dir}"),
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
    let program = crate::ops::split_command(command).into_iter().next().unwrap_or_default();
    let stem = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = stem.strip_suffix(".exe").or_else(|| stem.strip_suffix(".cmd")).unwrap_or(stem);
    let known = match stem.to_ascii_lowercase().as_str() {
        "code" => "VS Code",
        "codium" => "VSCodium",
        "cursor" => "Cursor",
        "zed" | "zeditor" => "Zed",
        "windsurf" => "Windsurf",
        "subl" | "sublime_text" => "Sublime Text",
        "idea" | "idea64" => "IntelliJ IDEA",
        "kate" => "Kate",
        _ => stem,
    };
    known.to_string()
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
    }
}
