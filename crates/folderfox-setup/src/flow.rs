//! The install and uninstall sequences: elevation, files, system steps, per-user steps.

use std::path::Path;
use std::time::Duration;

use crate::engine::{self, Sink};
use crate::i18n::Lang;
use crate::options::Options;
use crate::payload;
use crate::safety;
use crate::win;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The installer was built without the release files (local builds): nothing is installed.
pub fn is_demo() -> bool {
    payload::embedded().is_empty()
}

/// Simulated work for the demo mode.
pub fn demo(sink: Sink, names: &[&str]) -> Result<(), String> {
    let steps = 40;
    for i in 0..=steps {
        let f = i as f32 / steps as f32;
        if !sink(f, names[(i * names.len() / (steps + 1)).min(names.len() - 1)]) {
            return Err("cancelled".into());
        }
        std::thread::sleep(Duration::from_millis(70));
    }
    Ok(())
}

pub const DEMO_FILES: [&str; 5] = ["folderfox.exe", "folderfox-look.exe", "folderfox-preview-worker.exe", "folderfox_dialog.dll", "README.md"];

#[cfg(any(windows, test))]
fn is_folderfox_dialog_dll(path: &str) -> bool {
    path.to_ascii_lowercase().contains("folderfox_dialog.dll")
}

/// Removes the per-user HKCU `folderfox_dialog.dll` Open/Save dialog COM hook
/// (same keys as `folderfox_win::dialog_reg::disable()`), so uninstalling
/// FolderFox never leaves Windows pointing at a missing DLL.
#[cfg(windows)]
fn remove_dialog_hook() {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegDeleteTreeW, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::PCWSTR;

    const CLSIDS: [&str; 2] = ["{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"];
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn registered_path(clsid: &str) -> Option<String> {
        let key = wide(&format!(r"Software\Classes\CLSID\{clsid}\InprocServer32"));
        let mut h = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), Some(0), KEY_READ, &mut h) } != ERROR_SUCCESS
        {
            return None;
        }
        let empty = wide("");
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        let mut out = None;
        if unsafe { RegQueryValueExW(h, PCWSTR(empty.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) }
            == ERROR_SUCCESS
            && len >= 2
        {
            let mut buf = vec![0u8; len as usize];
            let ok = unsafe {
                RegQueryValueExW(
                    h,
                    PCWSTR(empty.as_ptr()),
                    None,
                    Some(&mut ty),
                    Some(buf.as_mut_ptr()),
                    Some(&mut len),
                )
            } == ERROR_SUCCESS;
            if ok {
                let words: Vec<u16> =
                    buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let n = words.iter().position(|&c| c == 0).unwrap_or(words.len());
                out = Some(String::from_utf16_lossy(&words[..n]));
            }
        }
        unsafe { let _ = RegCloseKey(h); }
        out
    }
    for clsid in CLSIDS {
        if registered_path(clsid).is_some_and(|p| is_folderfox_dialog_dll(&p)) {
            let key = wide(&format!(r"Software\Classes\CLSID\{clsid}"));
            unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())); }
        }
    }
}

#[cfg(not(windows))]
fn remove_dialog_hook() {}

/// The folder of an install is safe to touch, and in all-users mode lies under Program Files.
fn check_install(opts: &Options) -> Result<(), String> {
    safety::is_safe_install_dir(&opts.dir)?;
    if opts.all_users {
        safety::check_all_users_dir(&opts.dir)?;
    }
    Ok(())
}

/// Installs (or updates) with `opts`. `elevated_child`: this is the helper started by an
/// unelevated installer, which performs the per-user steps itself afterwards.
pub fn install(opts: &Options, lang: Lang, elevated_child: bool, sink: Sink) -> Result<(), String> {
    if is_demo() {
        return demo(sink, &DEMO_FILES);
    }
    check_install(opts)?;
    let s = lang.s();
    if opts.all_users && !win::is_elevated() {
        sink(0.05, s.waiting_admin);
        let mut args = vec!["--silent".to_string(), "--elevated-child".to_string()];
        args.extend(opts.to_args());
        match win::elevated_run(&args)? {
            0 => {}
            code => return Err(format!("the administrator step failed (exit code {code})")),
        }
        sink(0.95, "");
    } else {
        let me = std::env::current_exe().ok();
        engine::run_install(
            payload::embedded(),
            opts,
            VERSION,
            s.open_in_label,
            me.as_deref(),
            &win::platform(),
            sink,
        )?;
    }
    // The default file manager is a per-user setting: only the unelevated process does it.
    if opts.default_fm && !elevated_child {
        win::run_folderfox(&opts.dir, "--set-default");
    }
    sink(1.0, "");
    Ok(())
}

/// Removes an install. `remove_settings` also deletes `%APPDATA%\FolderFox`.
pub fn uninstall(
    dir: &str,
    all_users: bool,
    remove_settings: bool,
    elevated_child: bool,
    sink: Sink,
) -> Result<(), String> {
    if is_demo() {
        return demo(sink, &DEMO_FILES);
    }
    safety::check_uninstall_dir(dir)?;
    if all_users && safety::check_all_users_dir(dir).is_err() {
        // Outside Program Files only the folder the (admin-written) HKLM entry names is accepted.
        let registered = win::detect_existing_in(true)
            .is_some_and(|e| e.dir.trim_end_matches('\\').eq_ignore_ascii_case(dir.trim_end_matches(['\\', '/'])));
        if !registered {
            return Err(format!("\"{dir}\" is not the all-users install of FolderFox"));
        }
    }
    if !elevated_child {
        // Puts the previous default file manager back; does nothing when FolderFox is not the default.
        win::run_folderfox(dir, "--restore-default");
        remove_dialog_hook();
    }
    if all_users && !win::is_elevated() {
        let args = ["--uninstall", "--silent", "--elevated-child", "--from-copy", "--all-users", "--dir", dir]
            .map(String::from);
        match win::elevated_run(&args)? {
            0 => {}
            code => return Err(format!("the administrator step failed (exit code {code})")),
        }
    } else {
        sink(0.05, "");
        let platform = win::platform();
        engine::Platform::close_running(&platform, Path::new(dir));
        engine::Platform::remove(&platform, all_users, dir)?;
        engine::remove_files(Path::new(dir), &mut |f, t| sink(0.1 + 0.85 * f, t))?;
    }
    if remove_settings
        && !elevated_child
        && let Some(settings) = win::settings_dir()
    {
        let _ = std::fs::remove_dir_all(settings);
    }
    sink(1.0, "");
    Ok(())
}

/// Prints an error where a console exists (the exe has the GUI subsystem).
fn report(e: &str) {
    win::attach_console();
    eprintln!("{e}");
}

/// `--silent` install: the previous options of an existing install, else the defaults, then the flags.
/// The elevated helper instead uses exactly the options it was given.
pub fn silent_install(cli: &crate::options::Cli) -> i32 {
    let env = crate::options::Env::from_process();
    let mut opts = if cli.elevated_child {
        match Options::from_cli_exact(cli, &env) {
            Ok(o) => o,
            Err(e) => {
                report(&e);
                return 2;
            }
        }
    } else {
        let mut o = match win::detect_existing() {
            Some(e) => Options::from_existing(&e, &env),
            None => Options::defaults(&env),
        };
        o.apply_cli(cli, &env);
        o
    };
    if !payload::list(payload::embedded()).is_ok_and(|l| crate::plan::payload_has_mpv(&l.into_iter().map(|(n, _)| n).collect::<Vec<_>>())) {
        opts.libmpv = false;
    }
    match install(&opts, Lang::detect(), cli.elevated_child, &mut |_, _| true) {
        Ok(()) => 0,
        Err(e) => {
            report(&e);
            1
        }
    }
}

/// `--uninstall --silent`.
pub fn silent_uninstall(cli: &crate::options::Cli) -> i32 {
    let Some((dir, all)) = uninstall_target(cli) else { return 3 };
    match uninstall(&dir, all, cli.remove_settings, cli.elevated_child, &mut |_, _| true) {
        Ok(()) => 0,
        Err(e) => {
            report(&e);
            1
        }
    }
}

/// The folder and mode to uninstall: `--dir`/`--all-users`, else the existing install, else the
/// folder this exe lives in. In all-users mode only the machine-wide registry entry is trusted.
pub fn uninstall_target(cli: &crate::options::Cli) -> Option<(String, bool)> {
    let existing = if cli.all_users_on() { win::detect_existing_in(true) } else { win::detect_existing() };
    let dir = cli
        .dir
        .clone()
        .or_else(|| existing.as_ref().map(|e| e.dir.clone()))
        .or_else(|| {
            std::env::current_exe().ok()?.parent().map(|p| p.to_string_lossy().into_owned())
        })?;
    let all = cli
        .all_users
        .unwrap_or_else(|| existing.as_ref().is_some_and(|e| e.all_users && e.dir.eq_ignore_ascii_case(&dir)));
    Some((dir, all))
}

#[cfg(test)]
mod tests {
    use super::is_folderfox_dialog_dll;

    #[test]
    fn identifies_only_folderfox_dialog_dll() {
        assert!(is_folderfox_dialog_dll(r"C:\Users\u\AppData\Local\FolderFox\dialog\1\folderfox_dialog.dll"));
        assert!(is_folderfox_dialog_dll(r"C:\x\FOLDERFOX_DIALOG.DLL"));
        assert!(!is_folderfox_dialog_dll(r"C:\Windows\System32\comdlg32.dll"));
        assert!(!is_folderfox_dialog_dll(""));
    }
}
