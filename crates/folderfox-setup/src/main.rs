//! FolderFox installer and uninstaller (`folderfox-setup`).
//!
//! Without the release payload (`FOLDERFOX_SETUP_PAYLOAD` at build time) it runs
//! in demo mode: the screens work, nothing is installed.

#![cfg_attr(windows, windows_subsystem = "windows")]

// Shared with build.rs, which does the extraction; the app itself only tests it.
#[allow(dead_code)]
mod changelog;
mod engine;
mod flow;
mod i18n;
mod options;
mod payload;
mod plan;
mod safety;
mod ui;

#[cfg(windows)]
mod win;
#[cfg(not(windows))]
#[path = "stub.rs"]
mod win;

use options::Cli;

fn main() {
    win::harden();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match Cli::parse(args.clone()) {
        Ok(c) => c,
        Err(e) => {
            win::attach_console();
            eprintln!("{e}\n\n{}", options::USAGE);
            std::process::exit(2);
        }
    };
    if cli.help {
        win::attach_console();
        print!("{}", options::USAGE);
        return;
    }
    let code = if cli.uninstall { run_uninstall(&cli, &args) } else { run_install(&cli) };
    std::process::exit(code);
}

fn run_install(cli: &Cli) -> i32 {
    if cli.silent {
        return flow::silent_install(cli);
    }
    let env = options::Env::from_process();
    let existing = win::detect_existing();
    let mut opts = match &existing {
        Some(e) => options::Options::from_existing(e, &env),
        None => options::Options::defaults(&env),
    };
    opts.apply_cli(cli, &env);
    ui::run(ui::Mode::Install { opts, existing });
    0
}

fn run_uninstall(cli: &Cli, raw_args: &[String]) -> i32 {
    if cli.silent {
        // From the install folder: continue from a temporary copy so the
        // uninstaller (and the elevated all-users helper) can remove the whole
        // install folder, this exe included.
        if !cli.from_copy && !cli.elevated_child && win::relaunch_uninstaller_from_copy(raw_args).unwrap_or(false) {
            return 0;
        }
        let target_dir = flow::uninstall_target(cli).map(|(d, _)| d);
        let running_from_install = target_dir.as_deref().is_some_and(|d| {
            std::env::current_exe()
                .ok()
                .and_then(|me| me.parent().map(|p| p.to_string_lossy().replace('/', "\\")))
                .is_some_and(|me_dir| {
                    let a = me_dir.strip_prefix(r"\\?\").unwrap_or(&me_dir).trim_end_matches('\\');
                    let b = d.replace('/', "\\");
                    let b = b.strip_prefix(r"\\?\").unwrap_or(&b).trim_end_matches('\\');
                    a.eq_ignore_ascii_case(b)
                })
        });
        let code = flow::silent_uninstall(cli);
        if code == 0 && !cli.elevated_child && (cli.from_copy || running_from_install) {
            win::schedule_self_delete();
        }
        return code;
    }
    // From the install folder: continue from a temporary copy so the folder can be deleted.
    if !cli.from_copy && win::relaunch_uninstaller_from_copy(raw_args).unwrap_or(false) {
        return 0;
    }
    let Some((dir, all_users)) = flow::uninstall_target(cli) else { return 3 };
    ui::run(ui::Mode::Uninstall { dir, all_users, remove_settings: cli.remove_settings });
    if cli.from_copy && !cli.elevated_child {
        win::schedule_self_delete();
    }
    0
}
