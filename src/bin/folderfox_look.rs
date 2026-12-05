//! `folderfox-look`: standalone DirectLook launcher.
//!
//! When `folderfox` sits next to `folderfox-look`, delegates to `folderfox --look <args>`
//! so users get the full isolated preview engine (libmpv video/audio player,
//! PDF, Office, 3D, PSD, RAW, SVG, code, archives) on the monitor under the
//! cursor with instant `Esc`/`Space` close and arrow navigation.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::process::Command;

fn main() {
    #[cfg(windows)]
    folderfox_win::ownfolder::leave();

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        eprintln!("Usage: folderfox-look <path> [--at <x>,<y>]");
        std::process::exit(1);
    }

    if let Ok(exe) = std::env::current_exe() {
        let main_name = if cfg!(windows) { "folderfox.exe" } else { "folderfox" };
        let main_bin = exe.with_file_name(main_name);
        if main_bin.is_file() {
            let status = Command::new(main_bin)
                .arg("--look")
                .args(&args)
                .status();
            std::process::exit(status.map_or(1, |s| s.code().unwrap_or(0)));
        }
    }
    eprintln!("folderfox-look: folderfox binary not found alongside folderfox-look");
    std::process::exit(1);
}
