//! Non-Windows stand-in for `win`: lets the crate build and the UI run in demo mode.

use std::path::Path;

use crate::engine::Platform;
use crate::options::Existing;
use crate::plan::Plan;

pub fn ui_language() -> Option<u16> {
    None
}

pub fn harden() {}

pub fn detect_existing() -> Option<Existing> {
    None
}

pub fn detect_existing_in(_all_users: bool) -> Option<Existing> {
    None
}

pub fn is_elevated() -> bool {
    true
}

pub fn elevated_run(_args: &[String]) -> Result<u32, String> {
    Err("not supported on this system".into())
}

pub fn run_folderfox(_dir: &str, _arg: &str) {}

pub fn launch(_dir: &str) {}

/// Re-runs the uninstaller from a temporary copy so the folder can be deleted; `Ok(true)` = started.
pub fn relaunch_uninstaller_from_copy(_args: &[String]) -> Result<bool, String> {
    Ok(false)
}

pub fn schedule_self_delete() {}

pub fn settings_dir() -> Option<std::path::PathBuf> {
    None
}

pub struct SysPlatform;

pub fn platform() -> SysPlatform {
    SysPlatform
}

impl Platform for SysPlatform {
    fn close_running(&self, _dir: &Path) {}
    fn apply(&self, _plan: &Plan) -> Result<(), String> {
        Err("not supported on this system".into())
    }
    fn remove(&self, _all_users: bool, _dir: &str) -> Result<(), String> {
        Ok(())
    }
}

pub fn attach_console() {}
