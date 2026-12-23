//! Background auto-updater with `minisign` signature verification,
//! metered-network & active-copy guards, and automatic rollback.
//!
//! Model (three install kinds, see `PackageKind`):
//! - Windows portable / per-user install in a writable folder: a release
//!   carries `folderfox-v<ver>-windows-x64.zip` (exe, look, preview worker, dialog
//!   DLL) and `<zip>.minisig`.
//! - Linux tar.gz install (exe folder writable, not an AppImage, not under
//!   `/usr` outside `/usr/local`): `folderfox-v<ver>-linux-x64.tar.gz` (a top
//!   folder with `folderfox`, `folderfox-look`, `folderfox-preview-worker`, ...) + `.minisig`.
//! - AppImage whose folder is writable: `folderfox-v<ver>-x86_64.AppImage` +
//!   `.AppImage.minisig`; the whole file is replaced.
//!
//! CI signs every package with the trusted comment `folderfox <ver> <asset>`, so
//! the signature binds version and file name: an old signed package cannot be
//! replayed as a newer one or under another name.
//! - `check_and_stage` downloads both, verifies them with the key compiled into
//!   this binary and stores them in `.folderfox-update/` beside the exe (or beside
//!   the AppImage).
//! - `startup_guard` (next launch, before GPUI) verifies the staged package
//!   again, refuses anything not newer than the running version, extracts the
//!   known files (archives; bare names at any depth, regular files only) as
//!   `<name>.new`, swaps every file (`<name>` -> `<name>.bak`), probes
//!   `<exe> --verify-update` and rolls everything back on failure. An AppImage
//!   is written as `<appimage>.new`, probed, swapped in, probed again and
//!   restored from `<appimage>.bak` if that fails. The `.bak` files and the
//!   stage folder are removed once the new version starts cleanly.
//! - The first window launch after a swap records its PID; when it ends without
//!   reaching `confirm_startup_ok`, the next window launch restores the `.bak`
//!   files and starts the restored version. Service modes (`--api`, `--portal`,
//!   ...) take no part in any of this: they never install a staged package and
//!   never confirm a start.
//! - Every change of `update_state.json` goes through `with_state`, which holds
//!   an OS file lock; without the lock nothing is changed, applied or rolled back.
//! - Where FolderFox cannot replace its own files (Program Files without
//!   elevation, read-only folders, system packages) it only reports the new
//!   version.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{App, AppContext as _};

use crate::i18n::{tr, trf};

/// Default GitHub Releases API endpoint for FolderFox.
pub const RELEASES_API: &str = "https://api.github.com/repos/kitsuneorg/folderfox/releases/latest";
pub const RELEASES_LATEST_WEB: &str = "https://github.com/kitsuneorg/folderfox/releases/latest";
const RELEASES_DOWNLOAD_BASE: &str = "https://github.com/kitsuneorg/folderfox/releases/download";

/// Embedded minisign public key (base64, `RW...`). Debug builds may override it
/// with `FOLDERFOX_UPDATE_PUBKEY` for testing; release builds always use this one.
pub const MINISIGN_PUBLIC_KEY: &str = "RWTzUEz+clzHnx3b9CKnsQ4gGr85/sAIo6r5DVwxhqW3fja0G9nlKlJ+";

/// Current package version compiled into this binary.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Staged { version: String },
    AvailableUnsigned { version: String, url: String },
    /// A newer release exists but this install cannot update itself (read-only
    /// folder, AppImage, Linux package): the user installs it from `url`.
    Manual { version: String, url: String },
    /// This version failed to start after a previous update and was rolled
    /// back; it is skipped so the updater never loops on a crashing build.
    FailedBefore { version: String, url: String },
    SkippedBusy,
    SkippedMetered,
    Error(String),
}

/// How far the update of this installation has got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum UpdateStage {
    #[default]
    Idle,
    /// A verified package waits for the next window launch.
    Staged,
    /// Swapped in, not yet confirmed by `confirm_startup_ok()`.
    PendingVerify,
    RolledBack,
    /// Some `.bak` files could not be put back.
    RollbackFailed,
}

impl<'de> serde::Deserialize<'de> for UpdateStage {
    /// Anything unknown is `Idle`: failing here would discard the whole file.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(match value.as_str() {
            Some("staged") => UpdateStage::Staged,
            Some("pending_verify") => UpdateStage::PendingVerify,
            Some("rolled_back") => UpdateStage::RolledBack,
            Some("rollback_failed") => UpdateStage::RollbackFailed,
            _ => UpdateStage::Idle,
        })
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct UpdateState {
    /// Identity of the installation this state belongs to: canonical target
    /// path plus package kind. Empty in files written by older builds.
    #[serde(default)]
    install: String,
    #[serde(default)]
    stage: UpdateStage,
    #[serde(default)]
    from_version: String,
    #[serde(default)]
    to_version: String,
    #[serde(default)]
    last_check_unix: u64,
    #[serde(default)]
    rollback_reason: Option<String>,
    /// A newer release this install cannot put in place by itself.
    #[serde(default)]
    seen_version: String,
    /// A boot attempt under `pending_verify` was recorded; finding it set
    /// again on the next start means the previous launch crashed before
    /// `confirm_startup_ok()`.
    #[serde(default)]
    verify_attempted: bool,
    /// The process that made this attempt: while it is alive the attempt is
    /// still under way, not crashed.
    #[serde(default)]
    verify_pid: Option<u32>,
    /// A version rolled back after failing to start; skipped when checking.
    #[serde(default)]
    failed_version: String,
}

fn state_file() -> Option<PathBuf> {
    dirs::data_local_dir()
        .or_else(dirs::cache_dir)
        .map(|d| d.join("FolderFox").join("update_state.json"))
}

/// Identifies the installation for the shared `update_state.json`: two copies
/// of FolderFox on one machine must not apply or roll back each other's update.
fn install_key(kind: PackageKind, target: &Path) -> String {
    let kind = match kind {
        PackageKind::WindowsZip => "windows-zip",
        PackageKind::LinuxTar => "linux-tar",
        PackageKind::AppImage => "appimage",
    };
    let resolved = match std::fs::canonicalize(target) {
        Ok(path) => path,
        Err(_) => {
            let dir = target
                .parent()
                .map(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf()))
                .unwrap_or_default();
            dir.join(target.file_name().unwrap_or_default())
        }
    };
    format!("{kind}|{}", resolved.display())
}

/// A file without an identity was written by an older build: the first
/// installation that reads it may claim it.
fn state_belongs_to(state: &UpdateState, key: &str) -> bool {
    state.install.is_empty() || state.install == key
}

/// First arguments of the modes that pass `startup_guard` but never open the
/// main window, so they never reach `confirm_startup_ok()`.
const SERVICE_MODES: &[&str] = &[
    "--api",
    "--look",
    "--open-with-folder",
    "--pick",
    "--pick-pipe",
    "--portal",
    "--restore-default",
    "--set-default",
];

/// Whether `first_arg` starts a service mode instead of the main window.
fn is_service_mode(first_arg: Option<&std::ffi::OsStr>) -> bool {
    first_arg.and_then(|a| a.to_str()).is_some_and(|a| SERVICE_MODES.contains(&a))
}

/// Whether a process with this ID exists. An unclear answer counts as alive:
/// it only puts a rollback off, while a wrong "dead" would undo a good update.
#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    // 0 and negative values address process groups.
    let Some(id) = libc::pid_t::try_from(pid).ok().filter(|id| *id > 0) else { return false };
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(id, 0) } != 0 {
        return std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    }
    // A zombie has ended, only its parent has not collected it yet.
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        && let Some((_, rest)) = stat.rsplit_once(')')
    {
        return !matches!(rest.trim_start().chars().next(), Some('Z' | 'X'));
    }
    true
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    if pid == 0 {
        return false;
    }
    // SAFETY: plain calls; the handle is closed before returning.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => {
                // Signaled once the process has ended, even while others hold it open.
                let ended = WaitForSingleObject(process, 0) == WAIT_OBJECT_0;
                let _ = CloseHandle(process);
                !ended
            }
            // No such process; anything else (access denied) means there is one.
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingVerifyAction {
    Ignore,
    RecordAttempt,
    RollBack,
}

/// What a launch as process `me` does about an update that has not been
/// confirmed yet.
fn pending_verify_action(
    state: &UpdateState,
    owned: bool,
    service_mode: bool,
    me: u32,
    alive: &dyn Fn(u32) -> bool,
) -> PendingVerifyAction {
    if !owned || service_mode {
        return PendingVerifyAction::Ignore;
    }
    match state.verify_pid.filter(|_| state.verify_attempted) {
        // Another launch is still starting (such as a quick double click).
        Some(pid) if pid != me && alive(pid) => PendingVerifyAction::Ignore,
        // Our own ID was recorded by an earlier process that had it before us.
        Some(_) => PendingVerifyAction::RollBack,
        // No attempt, or nothing that proves it crashed.
        None => PendingVerifyAction::RecordAttempt,
    }
}

/// Applies `pending_verify_action` to `state` and the files of `target`; the
/// caller saves the state unless the action is `Ignore`.
fn track_pending_verify(
    kind: PackageKind,
    target: &Path,
    state: &mut UpdateState,
    owned: bool,
    service_mode: bool,
    me: u32,
    alive: &dyn Fn(u32) -> bool,
) -> PendingVerifyAction {
    let action = pending_verify_action(state, owned, service_mode, me, alive);
    match action {
        PendingVerifyAction::Ignore => {}
        PendingVerifyAction::RecordAttempt => {
            state.verify_attempted = true;
            state.verify_pid = Some(me);
        }
        PendingVerifyAction::RollBack => {
            rollback_failed_start(kind, target, state);
        }
    }
    action
}

fn version_failed_before(state: &UpdateState, version: &str) -> bool {
    !state.failed_version.is_empty() && state.failed_version == version
}

fn current_install_key() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let (kind, target) = install_target(&exe);
    Some(install_key(kind, &target))
}

fn my_state_owned(state: &UpdateState, mine: Option<&str>) -> bool {
    mine.is_none_or(|key| state_belongs_to(state, key))
}

/// Tries for the state lock, 20 ms apart: about 1 s where a window waits for it.
const LOCK_ATTEMPTS: usize = 50;
/// About 10 s, where nobody waits or giving up would cost a false rollback.
const LOCK_ATTEMPTS_PATIENT: usize = 500;

/// OS lock serializing `update_state.json` changes and the file operations that
/// go with them across processes. The system releases it when its holder ends,
/// however that happens. The file itself stays: unlinking it would let two
/// processes hold locks on two different files of the same name.
struct StateLock(std::fs::File);

impl Drop for StateLock {
    fn drop(&mut self) {
        // Closing is not enough while a child being spawned still shares the file.
        let _ = self.0.unlock();
    }
}

fn acquire_lock_at(lock_path: &Path, max_attempts: usize) -> Option<StateLock> {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path).ok()?;
    for attempt in 0..max_attempts {
        match file.try_lock() {
            Ok(()) => return Some(StateLock(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                if attempt + 1 < max_attempts {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            Err(std::fs::TryLockError::Error(e)) => {
                crate::debug_log!("updater: cannot lock {}: {e}", lock_path.display());
                return None;
            }
        }
    }
    None
}

/// The update state while its lock is held: the only way to save it.
struct LockedState {
    state: UpdateState,
    path: PathBuf,
    _lock: StateLock,
}

impl LockedState {
    fn save(&self) -> Result<(), String> {
        crate::util::write_json_atomic(&self.path, &self.state, false).map_err(|e| {
            crate::debug_log!("updater: cannot save {}: {e}", self.path.display());
            format!("{}: {e}", self.path.display())
        })
    }
}

/// Runs `change` on the freshly loaded state under the lock, which is released
/// before this returns. `None`: no lock, `change` did not run. `change` saves
/// by itself, since some steps have to be on disk before the next one.
fn with_state<R>(max_attempts: usize, change: impl FnOnce(&mut LockedState) -> R) -> Option<R> {
    with_state_at(&state_file()?, max_attempts, change)
}

fn with_state_at<R>(path: &Path, max_attempts: usize, change: impl FnOnce(&mut LockedState) -> R) -> Option<R> {
    // Not `.lock`: versions up to 0.6.4 create and delete that one, and wait
    // for it whenever it exists.
    let Some(lock) = acquire_lock_at(&path.with_extension("oslock"), max_attempts) else {
        crate::debug_log!("updater: state lock unavailable, nothing changed");
        return None;
    };
    let state = crate::util::load_json_resilient(path);
    Some(change(&mut LockedState { state, path: path.to_path_buf(), _lock: lock }))
}

/// A look at the state without the lock; changes go through `with_state`.
fn load_state() -> UpdateState {
    state_file()
        .map(|p| crate::util::load_json_resilient(&p))
        .unwrap_or_default()
}

fn status_cell() -> &'static Mutex<Option<String>> {
    static STATUS: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    STATUS.get_or_init(|| Mutex::new(None))
}

fn set_status_banner(msg: Option<String>) {
    *status_cell().lock().unwrap_or_else(|e| e.into_inner()) = msg;
}

/// Returns the latest user-visible updater status or rollback notice, if any.
pub fn status_notice() -> Option<String> {
    status_cell().lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Starts `target` with the arguments of this process; true when it runs.
fn hand_off_to(target: &Path) -> bool {
    std::process::Command::new(target).args(std::env::args_os().skip(1)).spawn().is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupWork {
    Nothing,
    Verify,
    Apply,
    ShowNotice,
}

/// What a launch has to do about the update state it finds.
fn startup_work(stage: UpdateStage, owned: bool, service_mode: bool) -> StartupWork {
    // A service call must neither swap the program nor end before it answered.
    if service_mode || !owned {
        return StartupWork::Nothing;
    }
    match stage {
        UpdateStage::Idle => StartupWork::Nothing,
        UpdateStage::PendingVerify => StartupWork::Verify,
        UpdateStage::Staged => StartupWork::Apply,
        UpdateStage::RolledBack | UpdateStage::RollbackFailed => StartupWork::ShowNotice,
    }
}

/// Runs BEFORE GPUI starts on every process launch.
/// - Handles `--verify-update`: exits immediately with code 0 (proves OS/AV allowed the new binary to execute).
/// - If a verified package is staged, installs it (see the module docs) and
///   rolls every file back if the new exe does not start.
/// - If we are booting right after a successful swap (`pending_verify`), waits
///   for `confirm_startup_ok()` before removing the `.bak` files. When the
///   launch before this one crashed, restores them and starts the old version.
/// - Service modes and launches that cannot get the state lock do none of this.
pub fn startup_guard() {
    let first_arg = std::env::args_os().nth(1);
    if first_arg.as_deref().and_then(|a| a.to_str()) == Some("--verify-update") {
        std::process::exit(0);
    }
    if is_service_mode(first_arg.as_deref()) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let (kind, target) = install_target(&exe);
    let mine = install_key(kind, &target);
    remove_failed_leftovers(kind, &target);
    let handed_off = with_state(LOCK_ATTEMPTS, |locked| {
        let owned = state_belongs_to(&locked.state, &mine);
        match startup_work(locked.state.stage, owned, false) {
            StartupWork::Nothing => false,
            StartupWork::Verify => verify_pending(locked, kind, &target, &mine),
            StartupWork::Apply => apply_staged(locked, kind, &target, &mine),
            StartupWork::ShowNotice => {
                set_status_banner(locked.state.rollback_reason.clone());
                false
            }
        }
    });
    // The lock is released by now: the started version needs it.
    if handed_off == Some(true) {
        std::process::exit(0);
    }
}

/// `startup_guard` for an update that is not confirmed yet; true when the
/// restored version was started and this process has to end.
fn verify_pending(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    // The updated binary has started, but deleting the `.bak` files waits for
    // `confirm_startup_ok()` after GPUI initializes: if this start fails
    // before that, the backups must stay for a rollback.
    let had_backup = main_backup(kind, target).is_some_and(|bak| bak.exists());
    match track_pending_verify(kind, target, &mut locked.state, true, false, std::process::id(), &is_pid_alive) {
        PendingVerifyAction::Ignore => false,
        PendingVerifyAction::RecordAttempt => {
            let _ = locked.save();
            false
        }
        PendingVerifyAction::RollBack => {
            locked.state.install = mine.to_string();
            let _ = locked.save();
            // This process still runs the version that cannot start: go on
            // in the restored one. Without a backup `target` is unchanged.
            if had_backup && locked.state.stage == UpdateStage::RolledBack && hand_off_to(target) {
                return true;
            }
            set_status_banner(locked.state.rollback_reason.clone());
            false
        }
    }
}

/// `startup_guard` for a staged package; true when the new version was started
/// and this process has to end.
fn apply_staged(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    // The file may have been swapped since the download.
    if kind == PackageKind::AppImage && !is_replaceable(target) {
        return false;
    }
    // Never replace files under a running FolderFox instance; that instance
    // will apply the staged update on its next restart.
    if another_instance_running() {
        return false;
    }
    let result = apply_staged_package(kind, target, &locked.state.to_version);
    locked.state.install = mine.to_string();
    match result {
        Ok(()) => {
            locked.state.stage = UpdateStage::PendingVerify;
            locked.state.verify_attempted = false;
            locked.state.verify_pid = None;
            // Hand off execution to the new binary with the original arguments,
            // but only when a failed start of it could be noticed.
            if locked.save().is_ok() && hand_off_to(target) {
                return true;
            }
            // Handoff failed: actually roll back from .bak before clearing PendingVerify.
            let restore_errs = restore_known_backups(kind, target);
            if let Some(dir) = target.parent() {
                let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
            }
            if restore_errs.is_empty() {
                locked.state.stage = UpdateStage::RolledBack;
                locked.state.rollback_reason = Some(tr("Не удалось перезапустить обновлённый FolderFox").into());
            } else {
                locked.state.stage = UpdateStage::RollbackFailed;
                locked.state.rollback_reason = Some(trf(
                    "Обновление не установлено, откат выполнен не полностью: {}",
                    &[&restore_errs.join("; ")],
                ));
            }
        }
        Err(e) => {
            if let Some(dir) = target.parent() {
                let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
            }
            crate::debug_log!("updater: staged package rejected: {e}");
            let incomplete = e.contains("rollback_incomplete:");
            locked.state.stage = if incomplete { UpdateStage::RollbackFailed } else { UpdateStage::RolledBack };
            let clean = e.strip_prefix("rollback_incomplete: ").unwrap_or(&e);
            locked.state.rollback_reason = Some(if incomplete {
                trf("Обновление не установлено, откат выполнен не полностью: {}", &[&crate::i18n::say(clean)])
            } else {
                trf("Обновление не установлено, выполнен откат: {}", &[&crate::i18n::say(clean)])
            });
        }
    }
    let _ = locked.save();
    set_status_banner(locked.state.rollback_reason.clone());
    false
}

/// True when another FolderFox instance answers from the shared instance file.
fn another_instance_running() -> bool {
    let Some(file) = crate::instance::info_file() else { return false };
    let Ok(text) = std::fs::read_to_string(&file) else { return false };
    let Ok(info) = serde_json::from_str::<serde_json::Value>(&text) else { return false };
    let Some(port) = info["port"].as_u64().and_then(|p| u16::try_from(p).ok()) else { return false };
    let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Restores one swapped file from `<name>.bak`. When replacing the running
/// executable in place is refused (Windows), renames it aside and retries.
fn restore_one_backup(dst: &Path, bak: &Path) -> Result<(), String> {
    if !bak.exists() {
        return Ok(());
    }
    if let Err(first) = std::fs::rename(bak, dst) {
        let aside = sidecar_path(dst, &format!("failed-{}", std::process::id()));
        if std::fs::rename(dst, &aside).is_err() {
            return Err(format!("{} -> {}: {first}", bak.display(), dst.display()));
        }
        match std::fs::rename(bak, dst) {
            Ok(()) => {
                // The old process may still hold the renamed binary; then a
                // later start removes it (`remove_failed_leftovers`).
                let _ = std::fs::remove_file(&aside);
            }
            Err(e) => {
                let _ = std::fs::rename(&aside, dst);
                return Err(format!("{} -> {}: {e}", bak.display(), dst.display()));
            }
        }
    }
    Ok(())
}

/// Restores only FolderFox's own swapped files from `<name>.bak`. Any other
/// `.bak` file in the folder belongs to the user and is never touched.
fn restore_known_backups(kind: PackageKind, target: &Path) -> Vec<String> {
    let mut errs = Vec::new();
    match kind {
        PackageKind::AppImage => {
            if let Err(e) = restore_one_backup(target, &sidecar_path(target, "bak")) {
                errs.push(e);
            }
        }
        PackageKind::WindowsZip | PackageKind::LinuxTar => {
            let Some(dir) = target.parent() else { return errs };
            for name in kind.files() {
                let dst = dir.join(name);
                if let Err(e) = restore_one_backup(&dst, &sidecar_path(&dst, "bak")) {
                    errs.push(e);
                }
            }
        }
    }
    errs
}

/// The backup of the program itself: the file a rollback has to bring back.
fn main_backup(kind: PackageKind, target: &Path) -> Option<PathBuf> {
    match kind {
        PackageKind::AppImage => Some(sidecar_path(target, "bak")),
        PackageKind::WindowsZip | PackageKind::LinuxTar => {
            Some(sidecar_path(&target.parent()?.join(kind.files().first()?), "bak"))
        }
    }
}

/// Removes `<name>.failed-<pid>` files of earlier rollbacks: Windows keeps the
/// replaced program locked until the process that rolled it back has ended
/// (see `restore_one_backup`). Only FolderFox's own files are looked at.
fn remove_failed_leftovers(kind: PackageKind, target: &Path) {
    let Some(dir) = target.parent() else { return };
    if is_system_path(target) {
        return;
    }
    let image = target.file_name().and_then(|n| n.to_str()).filter(|_| kind == PackageKind::AppImage);
    let names: Vec<&str> = kind.files().iter().copied().chain(image).collect();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else { continue };
        let Some(pid) = names
            .iter()
            .find_map(|name| file.strip_prefix(name)?.strip_prefix(".failed-"))
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u32>().ok())
        else {
            continue;
        };
        // Its process may be in the middle of the rollback and need it back.
        if (pid == std::process::id() || !is_pid_alive(pid)) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Rolls back an update whose new binary crashed before `confirm_startup_ok`
/// and marks its version as failed so it is not staged again. The reason for
/// the user is left in `state.rollback_reason`.
fn rollback_failed_start(kind: PackageKind, target: &Path, state: &mut UpdateState) {
    let restore_errs = restore_known_backups(kind, target);
    if let Some(dir) = target.parent() {
        let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
    }
    let reason = if restore_errs.is_empty() {
        state.stage = UpdateStage::RolledBack;
        trf("Обновление не установлено, выполнен откат: {}", &[&tr("новая версия не запустилась")])
    } else {
        state.stage = UpdateStage::RollbackFailed;
        trf("Обновление не установлено, откат выполнен не полностью: {}", &[&restore_errs.join("; ")])
    };
    if !state.to_version.is_empty() {
        state.failed_version = state.to_version.clone();
    }
    state.verify_attempted = false;
    state.verify_pid = None;
    state.rollback_reason = Some(reason);
}

/// This launch ends on purpose before `confirm_startup_ok()` (a running
/// FolderFox took over its request): its attempt must not look like a crash.
pub fn withdraw_startup_attempt() {
    let mine = current_install_key();
    // Patient: an attempt left behind looks like a crash to the next launch.
    with_state(LOCK_ATTEMPTS_PATIENT, |locked| {
        let owned = my_state_owned(&locked.state, mine.as_deref());
        if withdraw_attempt(&mut locked.state, owned, std::process::id()) {
            let _ = locked.save();
        }
    });
}

fn withdraw_attempt(state: &mut UpdateState, owned: bool, me: u32) -> bool {
    let ours = owned && state.stage == UpdateStage::PendingVerify && state.verify_attempted && state.verify_pid == Some(me);
    if ours {
        state.verify_attempted = false;
        state.verify_pid = None;
    }
    ours
}

/// Called by the main window's launch after the window opens (or immediately in
/// `--no-window` mode): the updated binary really runs, so the `.bak` backups
/// and the staging folder may be removed.
pub fn confirm_startup_ok() {
    let Ok(exe) = std::env::current_exe() else { return };
    let (kind, target) = install_target(&exe);
    let mine = install_key(kind, &target);
    let try_confirm = move |attempts| {
        with_state(attempts, |locked| {
            if locked.state.stage != UpdateStage::PendingVerify || !state_belongs_to(&locked.state, &mine) {
                return Ok(false);
            }
            if confirm_start(locked, kind, &target, &mine) {
                Ok(true)
            } else {
                Err(())
            }
        })
    };
    if !matches!(try_confirm(LOCK_ATTEMPTS), Some(Ok(_))) {
        // Unconfirmed, this good start would be rolled back at the next launch.
        std::thread::spawn(move || {
            let _ = try_confirm(LOCK_ATTEMPTS_PATIENT);
        });
    }
}

/// Ends a pending update as successful; true when there was one.
fn confirm_start(locked: &mut LockedState, kind: PackageKind, target: &Path, mine: &str) -> bool {
    if locked.state.stage != UpdateStage::PendingVerify || !state_belongs_to(&locked.state, mine) {
        return false;
    }
    locked.state.stage = UpdateStage::Idle;
    locked.state.verify_attempted = false;
    locked.state.verify_pid = None;
    locked.state.failed_version.clear();
    locked.state.install = mine.to_string();
    locked.state.rollback_reason = None;
    // Saved before the backups go: ending in between must not leave a pending
    // update that the next launch takes for a crashed one.
    if locked.save().is_err() {
        return false;
    }
    if let Some(dir) = target.parent() {
        for name in kind.files() {
            let _ = std::fs::remove_file(sidecar_path(&dir.join(name), "bak"));
        }
        let _ = std::fs::remove_dir_all(dir.join(STAGE_DIR));
    }
    if kind == PackageKind::AppImage {
        let _ = std::fs::remove_file(sidecar_path(target, "bak"));
    }
    let ver = &locked.state.to_version;
    if !ver.is_empty() {
        set_status_banner(Some(trf("FolderFox обновлён до v{}", &[ver])));
    }
    true
}

/// Folder beside the exe holding the verified package until the next launch.
const STAGE_DIR: &str = ".folderfox-update";
/// Files a Windows update may replace; anything else in the package is ignored.
const WINDOWS_FILES: &[&str] = &["folderfox.exe", "folderfox-look.exe", "folderfox-preview-worker.exe", "folderfox_dialog.dll"];
/// Files a Linux tar.gz update may replace (bare names, any folder depth).
const LINUX_FILES: &[&str] = &["folderfox", "folderfox-look", "folderfox-preview-worker"];
/// Largest package accepted (download and each extracted file).
const MAX_PACKAGE: u64 = 256 * 1024 * 1024;
/// The AppImage probe mounts a squashfs, so it gets more time than a plain exe.
const APPIMAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// What a release asset looks like for a given install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageKind {
    /// `folderfox-v<ver>-windows-x64.zip`, several files swapped in the exe folder.
    WindowsZip,
    /// `folderfox-v<ver>-linux-x64.tar.gz`, several files swapped in the exe folder.
    LinuxTar,
    /// `folderfox-v<ver>-x86_64.AppImage`, the single AppImage file is replaced.
    AppImage,
}

impl PackageKind {
    /// Files replaced inside the folder of the exe (empty for an AppImage).
    fn files(self) -> &'static [&'static str] {
        match self {
            PackageKind::WindowsZip => WINDOWS_FILES,
            PackageKind::LinuxTar => LINUX_FILES,
            PackageKind::AppImage => &[],
        }
    }
}

/// `folderfox-v0.12.0-windows-x64.zip`, `folderfox-v0.12.0-linux-x64.tar.gz` or
/// `folderfox-v0.12.0-x86_64.AppImage`, as CI names them for the running architecture.
pub fn package_asset(kind: PackageKind, version: &str) -> String {
    package_asset_for_arch(kind, version, std::env::consts::ARCH)
}

/// Release asset name for `arch` (`x86_64` or `aarch64`), as CI names them.
pub fn package_asset_for_arch(kind: PackageKind, version: &str, arch: &str) -> String {
    match kind {
        PackageKind::WindowsZip => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-windows-arm64.zip")
            } else {
                format!("folderfox-v{version}-windows-x64.zip")
            }
        }
        PackageKind::LinuxTar => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-linux-arm64.tar.gz")
            } else {
                format!("folderfox-v{version}-linux-x64.tar.gz")
            }
        }
        PackageKind::AppImage => {
            if arch == "aarch64" {
                format!("folderfox-v{version}-aarch64.AppImage")
            } else {
                format!("folderfox-v{version}-x86_64.AppImage")
            }
        }
    }
}

/// The trusted comment CI signs into `<package>.minisig`.
pub fn expected_comment(kind: PackageKind, version: &str) -> String {
    format!("folderfox {version} {}", package_asset(kind, version))
}

fn release_key() -> String {
    #[cfg(debug_assertions)]
    if let Some(k) = std::env::var("FOLDERFOX_UPDATE_PUBKEY").ok().filter(|s| !s.trim().is_empty()) {
        return k;
    }
    MINISIGN_PUBLIC_KEY.to_string()
}

/// Verifies a package: signature by `pubkey`, trusted comment bound to
/// `version`, and `version` newer than the running one.
pub fn verify_package(kind: PackageKind, zip: &[u8], sig_text: &str, version: &str, pubkey: &str) -> Result<(), String> {
    if !is_newer_version(CURRENT_VERSION, version) {
        return Err(format!("v{version} is not newer than v{CURRENT_VERSION}"));
    }
    check_signature(zip, sig_text, &expected_comment(kind, version), pubkey)
}

/// The key plugins are signed with: the one of the releases. A build made to
/// try plugins out takes its own from `FOLDERFOX_PLUGIN_PUBKEY` when it is
/// compiled; nothing can change it later. Never set it for a release.
pub fn plugin_key() -> String {
    match option_env!("FOLDERFOX_PLUGIN_PUBKEY") {
        Some(key) if !key.is_empty() => key.to_string(),
        _ => release_key(),
    }
}

/// The trusted comment of a good signature of `data`.
pub fn signed_text(data: &[u8], sig_text: &str, pubkey: &str) -> Result<String, String> {
    signed_comment(data, sig_text, pubkey)
}

/// The signature of `data` is ours and was made for `want` (its trusted comment).
fn check_signature(data: &[u8], sig_text: &str, want: &str, pubkey: &str) -> Result<(), String> {
    let comment = signed_comment(data, sig_text, pubkey)?;
    if comment != want {
        return Err(format!("signed for '{comment}', expected '{want}'"));
    }
    Ok(())
}

/// Checks the signature; the trusted comment is covered by it too.
fn signed_comment(data: &[u8], sig_text: &str, pubkey: &str) -> Result<String, String> {
    let pk = minisign_verify::PublicKey::from_base64(pubkey.trim()).map_err(|e| format!("invalid public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(sig_text.trim()).map_err(|e| format!("invalid signature: {e}"))?;
    pk.verify(data, &sig, false).map_err(|e| format!("signature mismatch: {e}"))?;
    Ok(sig.trusted_comment().trim().to_string())
}

/// Downloads `url` and `url.minisig`. The caller checks them.
pub fn download_pair(mirror: &str, url: &str, max_bytes: u64) -> Result<(Vec<u8>, String), String> {
    crate::util::ensure_tls_provider();
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(300)))
        .https_only(true)
        .build()
        .new_agent();
    let sig = download_text(&agent, &apply_mirror(mirror, &format!("{url}.minisig")), 16 * 1024)?;
    let data = download_bytes(&agent, &apply_mirror(mirror, url), max_bytes)?;
    Ok((data, sig))
}

/// Reads the package files that this install kind replaces. AppImages have no
/// inner files (the whole blob is the package) and are sanity-checked instead.
fn package_entries(kind: PackageKind, data: &[u8]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    match kind {
        PackageKind::WindowsZip => zip_entries(data, WINDOWS_FILES),
        PackageKind::LinuxTar => tar_entries(data, LINUX_FILES, MAX_PACKAGE),
        PackageKind::AppImage => {
            if data.len() < 4096 || !data.starts_with(b"\x7fELF") {
                return Err("not an AppImage (no ELF header)".into());
            }
            Ok(Vec::new())
        }
    }
}

/// Reads `known` files (by bare file name, any folder inside the zip).
/// `known[0]` is required.
fn zip_entries(zip: &[u8], known: &[&'static str]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    use std::io::Read as _;
    let mut arc = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for i in 0..arc.len() {
        let mut f = arc.by_index(i).map_err(|e| e.to_string())?;
        if !f.is_file() {
            continue;
        }
        let name = f.name().map_err(|e| e.to_string())?.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        let Some(known) = known.iter().find(|k| k.eq_ignore_ascii_case(&name)) else { continue };
        if out.iter().any(|(n, _)| n == known) {
            return Err(format!("duplicate {name} in package"));
        }
        let mut buf = Vec::new();
        (&mut f).take(MAX_PACKAGE + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > MAX_PACKAGE {
            return Err(format!("{name} is too large"));
        }
        out.push((*known, buf));
    }
    if !out.iter().any(|(n, _)| *n == known[0]) {
        return Err(format!("{} missing from package", known[0]));
    }
    Ok(out)
}

/// Reads `known` files (exact bare names, any folder depth) from a `.tar.gz`
/// in memory. Only regular files count: symlinks, hard links, devices and
/// directories are ignored. Each file is limited to `max_file` bytes.
/// `known[0]` is required.
fn tar_entries(targz: &[u8], known: &[&'static str], max_file: u64) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    use std::io::Read as _;
    let gz = flate2::read::GzDecoder::new(targz);
    let mut arc = tar::Archive::new(gz);
    let mut out: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for entry in arc.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        if entry.header().entry_type() != tar::EntryType::Regular {
            continue;
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let Some(known) = known.iter().find(|k| **k == name) else { continue };
        if out.iter().any(|(n, _)| n == known) {
            return Err(format!("duplicate {name} in package"));
        }
        if entry.size() > max_file {
            return Err(format!("{name} is too large"));
        }
        let mut buf = Vec::new();
        (&mut entry).take(max_file + 1).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        if buf.len() as u64 > max_file {
            return Err(format!("{name} is too large"));
        }
        out.push((*known, buf));
    }
    if !out.iter().any(|(n, _)| *n == known[0]) {
        return Err(format!("{} missing from package", known[0]));
    }
    Ok(out)
}

/// Verifies the staged package again (the files on disk may have been swapped
/// since the download) and installs it with an all-or-nothing rollback.
/// `target` is the exe, or the AppImage file for `PackageKind::AppImage`.
fn apply_staged_package(kind: PackageKind, target: &Path, version: &str) -> Result<(), String> {
    let dir = target.parent().ok_or("no exe folder")?;
    let stage = dir.join(STAGE_DIR);
    let asset = package_asset(kind, version);
    let data = crate::util::read_limited(&stage.join(&asset), MAX_PACKAGE).map_err(|e| format!("{asset}: {e}"))?;
    let sig = std::fs::read_to_string(stage.join(format!("{asset}.minisig"))).map_err(|e| format!("signature: {e}"))?;
    verify_package(kind, &data, &sig, version, &release_key())?;
    let files = package_entries(kind, &data)?;
    if kind == PackageKind::AppImage {
        return install_appimage(target, &data);
    }
    let targets: Vec<(PathBuf, Vec<u8>)> = files.into_iter().map(|(n, b)| (dir.join(n), b)).collect();
    install_files(&targets, target)
}

/// Replaces an AppImage: writes `<appimage>.new`, probes it, swaps it in
/// (`<appimage>` -> `<appimage>.bak`) and probes the final file; any failure
/// puts the original back. The `.bak` stays until the new version has started
/// cleanly (see `startup_guard`).
fn install_appimage(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let new = sidecar_path(target, "new");
    let bak = sidecar_path(target, "bak");
    let fail_new = |e: String| {
        let _ = std::fs::remove_file(&new);
        e
    };
    std::fs::write(&new, bytes).map_err(|e| fail_new(format!("{}: {e}", new.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| fail_new(format!("{}: {e}", new.display())))?;
    }
    if !probe_binary(&new, APPIMAGE_PROBE_TIMEOUT) {
        return Err(fail_new(tr("новая версия не запустилась").into()));
    }
    let had = target.exists();
    if had {
        let _ = std::fs::remove_file(&bak);
        std::fs::rename(target, &bak).map_err(|e| fail_new(format!("{}: {e}", target.display())))?;
    }
    if let Err(e) = std::fs::rename(&new, target) {
        let mut msg = fail_new(format!("{}: {e}", target.display()));
        if had
            && let Err(re) = std::fs::rename(&bak, target)
        {
            msg = format!("rollback_incomplete: {msg}; {} ({}: {re})", bak.display(), target.display());
        }
        return Err(msg);
    }
    if probe_binary(target, APPIMAGE_PROBE_TIMEOUT) {
        Ok(())
    } else {
        let mut probs = Vec::new();
        if let Err(e) = std::fs::remove_file(target) {
            probs.push(format!("{}: {e}", target.display()));
        }
        if had
            && let Err(e) = std::fs::rename(&bak, target)
        {
            probs.push(format!("{} -> {}: {e}", bak.display(), target.display()));
        }
        if probs.is_empty() {
            Err(tr("новая версия не запустилась").into())
        } else {
            Err(format!("rollback_incomplete: {}; {}", tr("новая версия не запустилась"), probs.join("; ")))
        }
    }
}

/// Writes every file as `<name>.new`, swaps them in (`<name>` -> `<name>.bak`),
/// then probes `exe --verify-update`. Any failure restores every original and
/// reports any backup that could not be restored.
fn install_files(files: &[(PathBuf, Vec<u8>)], exe: &Path) -> Result<(), String> {
    for (path, bytes) in files {
        let new = sidecar_path(path, "new");
        if let Err(e) = std::fs::write(&new, bytes) {
            for (p, _) in files {
                let _ = std::fs::remove_file(sidecar_path(p, "new"));
            }
            return Err(format!("{}: {e}", new.display()));
        }
    }
    // (path, had an original that is now at .bak)
    let mut swapped: Vec<(PathBuf, bool)> = Vec::new();
    let rollback = |swapped: &[(PathBuf, bool)]| -> Vec<String> {
        let mut probs = Vec::new();
        for (p, had) in swapped.iter().rev() {
            if let Err(e) = std::fs::remove_file(p)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                probs.push(format!("{}: {e}", p.display()));
            }
            if *had {
                let bak = sidecar_path(p, "bak");
                if let Err(e) = std::fs::rename(&bak, p) {
                    probs.push(format!("{} -> {}: {e}", bak.display(), p.display()));
                }
            }
        }
        for (p, _) in files {
            let _ = std::fs::remove_file(sidecar_path(p, "new"));
        }
        probs
    };
    for (path, _) in files {
        let bak = sidecar_path(path, "bak");
        let had = path.exists();
        if had {
            let _ = std::fs::remove_file(&bak);
            if let Err(e) = std::fs::rename(path, &bak) {
                let probs = rollback(&swapped);
                let msg = format!("{}: {e}", path.display());
                return Err(if probs.is_empty() { msg } else { format!("rollback_incomplete: {msg}; {}", probs.join("; ")) });
            }
        }
        if let Err(e) = std::fs::rename(sidecar_path(path, "new"), path) {
            let mut probs = Vec::new();
            if had
                && let Err(re) = std::fs::rename(&bak, path)
            {
                probs.push(format!("{} -> {}: {re}", bak.display(), path.display()));
            }
            probs.extend(rollback(&swapped));
            let msg = format!("{}: {e}", path.display());
            return Err(if probs.is_empty() { msg } else { format!("rollback_incomplete: {msg}; {}", probs.join("; ")) });
        }
        swapped.push((path.clone(), had));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
        }
    }
    if probe_binary(exe, Duration::from_secs(5)) {
        Ok(())
    } else {
        let probs = rollback(&swapped);
        let base = tr("новая версия не запустилась (антивирус?)");
        if probs.is_empty() {
            Err(base.into())
        } else {
            Err(format!("rollback_incomplete: {base}; {}", probs.join("; ")))
        }
    }
}

/// Which package this install takes and the file it replaces: the exe, or the
/// AppImage file when running from one (not necessarily updatable, see
/// `self_update_kind`).
fn install_target(exe: &Path) -> (PackageKind, PathBuf) {
    if cfg!(windows) {
        return (PackageKind::WindowsZip, exe.to_path_buf());
    }
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    match validated_appimage_path_for(exe, var("APPIMAGE"), var("APPDIR")) {
        Some(image) => (PackageKind::AppImage, image),
        None => (PackageKind::LinuxTar, exe.to_path_buf()),
    }
}

/// The `APPIMAGE` path when this process really runs from that image's mount
/// (`APPDIR`), by the same rules as `install_target`.
#[allow(dead_code)]
pub(crate) fn validated_appimage_path() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    validated_appimage_path_for(&exe, var("APPIMAGE"), var("APPDIR"))
}

fn validated_appimage_path_for(exe: &Path, image: Option<PathBuf>, mount: Option<PathBuf>) -> Option<PathBuf> {
    let (kind, target) = linux_install_target(exe, image, mount);
    (kind == PackageKind::AppImage).then_some(target)
}

/// `APPIMAGE` counts only when `exe` runs from the folder that image is mounted
/// at (`APPDIR`). Programs inherit both: in a FolderFox started from another
/// AppImage, such as a terminal, they name that one, and an update would
/// replace it.
fn linux_install_target(exe: &Path, image: Option<PathBuf>, mount: Option<PathBuf>) -> (PackageKind, PathBuf) {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    // Everything runs from "/": it proves nothing.
    let runs_from = |mount: &Path| {
        let mount = real(mount);
        mount.parent().is_some() && real(exe).starts_with(&mount)
    };
    match (image, mount) {
        (Some(image), Some(mount)) if runs_from(&mount) => (PackageKind::AppImage, image),
        _ => (PackageKind::LinuxTar, exe.to_path_buf()),
    }
}

/// Whether an update may replace `target`: a file that is there, by its full
/// path. The AppImage runtime resolves links, so a link was put there by
/// something else.
fn is_replaceable(target: &Path) -> bool {
    target.is_absolute() && std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_file())
}

/// System-package locations (`/usr/bin`, ...) belong to the package manager;
/// `/usr/local` is a manual install.
fn is_system_path(p: &Path) -> bool {
    p.starts_with("/usr") && !p.starts_with("/usr/local")
}

/// Pure decision behind `self_update_kind`: `writable(dir)` tells whether new
/// files can be created in `dir`, `is_file` whether `target` is a file that may
/// be replaced (see `is_replaceable`).
fn updatable(kind: PackageKind, target: &Path, is_file: bool, writable: &dyn Fn(&Path) -> bool) -> bool {
    let Some(dir) = target.parent() else { return false };
    match kind {
        PackageKind::WindowsZip => writable(dir),
        PackageKind::LinuxTar => !is_system_path(target) && writable(dir),
        PackageKind::AppImage => is_file && writable(dir),
    }
}

/// The package kind and target file when this install can replace itself
/// (false in Program Files without elevation, read-only or system folders).
fn self_update_kind(exe: &Path) -> Option<(PackageKind, PathBuf)> {
    let (kind, target) = install_target(exe);
    let is_file = is_replaceable(&target);
    updatable(kind, &target, is_file, &dir_writable).then_some((kind, target))
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".folderfox-write-probe-{}", std::process::id()));
    let ok = std::fs::OpenOptions::new().write(true).create_new(true).open(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn sidecar_path(exe: &Path, suffix: &str) -> PathBuf {
    let mut s = exe.as_os_str().to_os_string();
    s.push(".");
    s.push(suffix);
    PathBuf::from(s)
}

fn probe_binary(exe: &Path, timeout: Duration) -> bool {
    let Ok(mut child) = std::process::Command::new(exe)
        .arg("--verify-update")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// What the window offers: an update ready to start, or a release page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    Ready(String),
    Page(String),
}

static OFFER: Mutex<Option<Offer>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn offer() -> Option<Offer> {
    OFFER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn set_offer(offer: Option<Offer>) {
    *OFFER.lock().unwrap_or_else(|e| e.into_inner()) = offer;
}

/// Bytes loaded and the whole size (0 while the server is still being asked);
/// `None` when no check runs.
pub fn progress() -> Option<(u64, u64)> {
    BUSY.load(Ordering::Relaxed).then(|| (DONE.load(Ordering::Relaxed), TOTAL.load(Ordering::Relaxed)))
}

/// Only one check at a time: both would write to the same folder.
struct Turn;

impl Turn {
    fn take() -> Option<Turn> {
        (!BUSY.swap(true, Ordering::AcqRel)).then(|| {
            DONE.store(0, Ordering::Relaxed);
            TOTAL.store(0, Ordering::Relaxed);
            Turn
        })
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Looks for an update once a day, 30 s after the start at the earliest.
pub fn start_background(cx: &mut App) {
    let mine = current_install_key();
    let state = load_state();
    let seen = if my_state_owned(&state, mine.as_deref()) { state.seen_version } else { String::new() };
    if !seen.is_empty() && is_newer_version(CURRENT_VERSION, &seen) {
        set_offer(Some(Offer::Page(seen)));
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(30)).await;
        let mut last_local_check = 0u64;
        loop {
            let wanted = cx.update(|cx| crate::settings::General::get(cx).auto_update);
            let last = {
                let state = load_state();
                if my_state_owned(&state, mine.as_deref()) {
                    state.last_check_unix.max(last_local_check)
                } else {
                    last_local_check
                }
            };
            if wanted && unix_now().saturating_sub(last) >= 24 * 3600 {
                last_local_check = unix_now();
                cx.update(|cx| check(false, cx));
            }
            // The program can stay in the tray for weeks.
            cx.background_executor().timer(Duration::from_secs(3600)).await;
        }
    })
    .detach();
}

/// Checks in the background; the windows are redrawn as it goes on.
pub fn check(force: bool, cx: &mut App) {
    let Some(turn) = Turn::take() else { return };
    let mirror = crate::settings::General::get(cx).update_mirror;
    let work = cx.background_spawn(async move {
        let _turn = turn;
        check_and_stage(&mirror, force)
    });
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        while progress().is_some() {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        let outcome = work.await;
        match &outcome {
            CheckOutcome::Staged { version } => set_offer(Some(Offer::Ready(version.clone()))),
            CheckOutcome::AvailableUnsigned { version, .. } | CheckOutcome::Manual { version, .. } => {
                set_offer(Some(Offer::Page(version.clone())));
            }
            CheckOutcome::UpToDate | CheckOutcome::FailedBefore { .. } => set_offer(None),
            _ => {}
        }
        // A failed check nobody asked for is not worth a message.
        if force
            || !matches!(
                outcome,
                CheckOutcome::Error(_)
                    | CheckOutcome::FailedBefore { .. }
                    | CheckOutcome::SkippedBusy
                    | CheckOutcome::SkippedMetered
            )
        {
            set_status_banner(Some(outcome.text()));
        }
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

fn restart_guard(active_jobs: bool) -> Result<(), String> {
    if active_jobs {
        return Err(tr("Сначала дождитесь конца файловых операций").into());
    }
    Ok(())
}

/// Ends the program and starts the new version.
pub fn restart(cx: &mut App) -> Result<(), String> {
    restart_guard(crate::has_active_jobs())?;
    crate::settings_file::restart(cx)
}

impl CheckOutcome {
    fn text(&self) -> String {
        match self {
            CheckOutcome::UpToDate => trf("Установлена актуальная версия (v{}).", &[&CURRENT_VERSION]),
            CheckOutcome::Staged { version } => {
                trf("Обновление v{} загружено и проверено — применится при следующем запуске", &[version])
            }
            CheckOutcome::AvailableUnsigned { version, .. } => {
                trf("Доступна v{}, но без подписи minisign (автоустановка пропущена).", &[version])
            }
            CheckOutcome::Manual { version, url } => trf(
                "Доступна v{}. Эта установка не может обновиться сама (папка только для чтения или установка из пакета) — скачайте: {}",
                &[version, url],
            ),
            CheckOutcome::FailedBefore { version, url } => trf(
                "Версия v{} откачена после сбоя запуска и пропущена; скачайте вручную: {}",
                &[version, url],
            ),
            CheckOutcome::SkippedBusy => tr("Отложено: выполняется копирование файлов.").into(),
            CheckOutcome::SkippedMetered => tr("Отложено: лимитное подключение к интернету.").into(),
            CheckOutcome::Error(e) => trf("Ошибка проверки обновлений: {}", &[&crate::i18n::say(e)]),
        }
    }
}

/// Checks for an update now and downloads/verifies/stages it if signed.
/// When `force` is `false` (background check), skips if copying or on metered internet.
fn check_and_stage(mirror: &str, force: bool) -> CheckOutcome {
    let outcome = look_and_stage(mirror, force);
    // Put off, not done: asked again within the hour.
    if !matches!(outcome, CheckOutcome::SkippedBusy | CheckOutcome::SkippedMetered) {
        let mine = current_install_key();
        with_state(LOCK_ATTEMPTS_PATIENT, |locked| {
            let state = &mut locked.state;
            if !my_state_owned(state, mine.as_deref()) {
                return;
            }
            if let Some(key) = mine.as_deref() {
                state.install = key.to_string();
            }
            state.last_check_unix = unix_now();
            match &outcome {
                CheckOutcome::AvailableUnsigned { version, .. } | CheckOutcome::Manual { version, .. } => {
                    state.seen_version = version.clone();
                }
                CheckOutcome::FailedBefore { .. } | CheckOutcome::Error(_) => {}
                _ => state.seen_version.clear(),
            }
            let _ = locked.save();
        });
    }
    outcome
}

/// Makes `state` the one of installation `mine`, unless another installation
/// has an update under way.
fn claim_state(state: &mut UpdateState, mine: &str) -> Result<(), String> {
    if !state_belongs_to(state, mine) {
        if matches!(state.stage, UpdateStage::Staged | UpdateStage::PendingVerify | UpdateStage::RollbackFailed) {
            return Err("another FolderFox installation has an active pending update".into());
        }
        // Another installation's idle state: start fresh without touching its files.
        *state = UpdateState::default();
    }
    state.install = mine.to_string();
    Ok(())
}

/// `claim_state` for putting a new package in place: refuses while `.bak` files
/// of the update before may still be needed.
fn claim_for_staging(state: &mut UpdateState, mine: &str) -> Result<(), String> {
    claim_state(state, mine)?;
    match state.stage {
        UpdateStage::PendingVerify => Err("the previous update has not been confirmed yet".into()),
        UpdateStage::RollbackFailed => {
            Err("previous update rollback was incomplete; resolve leftover .bak files before updating again".into())
        }
        UpdateStage::Idle | UpdateStage::Staged | UpdateStage::RolledBack => Ok(()),
    }
}

/// `with_state` for the check, where a busy lock is an error like any other.
fn try_with_state<R>(change: impl FnOnce(&mut LockedState) -> Result<R, String>) -> Result<R, String> {
    with_state(LOCK_ATTEMPTS_PATIENT, change).unwrap_or_else(|| Err(tr("занято другой программой").into()))
}

fn look_and_stage(mirror: &str, force: bool) -> CheckOutcome {
    if !force && crate::ops::has_active_jobs() {
        return CheckOutcome::SkippedBusy;
    }
    if !force && is_metered_connection() {
        return CheckOutcome::SkippedMetered;
    }
    crate::util::ensure_tls_provider();
    let api_url = build_api_url(mirror);
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();

    let release_info = match fetch_release_via_api(&agent, &api_url) {
        Ok(info) => info,
        Err(ApiFetchErr::RateLimited) => match fetch_release_via_redirect(mirror) {
            Ok(info) => info,
            Err(e) => return CheckOutcome::Error(e),
        },
        Err(ApiFetchErr::Other(e)) => return CheckOutcome::Error(e),
    };

    let remote_ver = release_info.tag.trim_start_matches('v');
    if remote_ver.is_empty() || !is_newer_version(CURRENT_VERSION, remote_ver) {
        return CheckOutcome::UpToDate;
    }
    let html_url = release_info.html_url;

    let Ok(exe) = std::env::current_exe() else {
        return CheckOutcome::Error("cannot locate current executable".into());
    };
    let Some((kind, target)) = self_update_kind(&exe) else {
        return CheckOutcome::Manual { version: remote_ver.to_string(), url: html_url };
    };

    let package = package_asset(kind, remote_ver);
    let (zip_url, size, sig_url) = match release_info.body {
        Some(ref body) => {
            let (Some((zu, sz)), Some((su, _))) =
                (find_asset(body, &package), find_asset(body, &format!("{package}.minisig")))
            else {
                return CheckOutcome::AvailableUnsigned { version: remote_ver.to_string(), url: html_url };
            };
            (zu, sz, su)
        }
        None => {
            let zu = format!("{RELEASES_DOWNLOAD_BASE}/{}/{package}", release_info.tag);
            let su = format!("{zu}.minisig");
            let sz = head_content_length(&agent, &apply_mirror(mirror, &zu)).unwrap_or(0);
            if sz == 0 {
                return CheckOutcome::AvailableUnsigned { version: remote_ver.to_string(), url: html_url };
            }
            (zu, sz, su)
        }
    };
    let Some(dir) = target.parent() else {
        return CheckOutcome::Error("cannot locate install folder".into());
    };
    let stage = dir.join(STAGE_DIR);
    let mine = install_key(kind, &target);
    // The lock is not held while loading, so every step looks at the state anew.
    let known = try_with_state(|locked| {
        let unclaimed = locked.state.install.is_empty();
        claim_state(&mut locked.state, &mine)?;
        if version_failed_before(&locked.state, remote_ver) {
            return Ok(Some(CheckOutcome::FailedBefore { version: remote_ver.to_string(), url: html_url.clone() }));
        }
        // Loaded before and waiting for the restart (checked again then).
        if locked.state.stage == UpdateStage::Staged
            && locked.state.to_version == remote_ver
            && stage.join(&package).is_file()
        {
            if unclaimed {
                locked.save()?;
            }
            return Ok(Some(CheckOutcome::Staged { version: remote_ver.to_string() }));
        }
        Ok(None)
    });
    match known {
        Ok(None) => {}
        Ok(Some(outcome)) => return outcome,
        Err(e) => return CheckOutcome::Error(e),
    }

    // Re-check busy/metered right before downloading the package.
    if !force && crate::ops::has_active_jobs() {
        return CheckOutcome::SkippedBusy;
    }
    if !force && is_metered_connection() {
        return CheckOutcome::SkippedMetered;
    }

    let sig_text = match download_text(&agent, &apply_mirror(mirror, &sig_url), 16 * 1024) {
        Ok(s) => s,
        Err(e) => return CheckOutcome::Error(format!("sig download: {e}")),
    };
    // An older package still waiting there goes away: forget it first, or the
    // next start would miss its files.
    let cleared = try_with_state(|locked| {
        claim_for_staging(&mut locked.state, &mine)?;
        if locked.state.stage == UpdateStage::Staged {
            locked.state.stage = UpdateStage::Idle;
            locked.save()?;
            set_offer(None);
        }
        let _ = std::fs::remove_dir_all(&stage);
        Ok(())
    });
    if let Err(e) = cleared {
        return CheckOutcome::Error(e);
    }
    let staged = std::fs::create_dir_all(&stage)
        .map_err(|e| format!("cannot stage update beside the install: {e}"))
        .and_then(|_| fetch_package(&apply_mirror(mirror, &zip_url), size, &stage.join(&package)))
        .and_then(|data| {
            verify_package(kind, &data, &sig_text, remote_ver, &release_key()).map_err(|e| format!("verification failed: {e}"))?;
            package_entries(kind, &data).map_err(|e| format!("bad package: {e}"))?;
            std::fs::write(stage.join(format!("{package}.minisig")), &sig_text).map_err(|e| e.to_string())
        })
        .and_then(|_| {
            try_with_state(|locked| {
                claim_for_staging(&mut locked.state, &mine)?;
                locked.state.stage = UpdateStage::Staged;
                locked.state.from_version = CURRENT_VERSION.into();
                locked.state.to_version = remote_ver.to_string();
                locked.state.rollback_reason = None;
                locked.save()
            })
        });
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return CheckOutcome::Error(e);
    }

    CheckOutcome::Staged { version: remote_ver.to_string() }
}

struct ReleaseInfo {
    tag: String,
    html_url: String,
    body: Option<serde_json::Value>,
}

enum ApiFetchErr {
    RateLimited,
    Other(String),
}

fn fetch_release_via_api(agent: &ureq::Agent, api_url: &str) -> Result<ReleaseInfo, ApiFetchErr> {
    let mut resp = match agent
        .get(api_url)
        .header("User-Agent", &format!("FolderFox/{CURRENT_VERSION}"))
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(403 | 429)) => return Err(ApiFetchErr::RateLimited),
        Err(e) => return Err(ApiFetchErr::Other(e.to_string())),
    };
    let body: serde_json::Value = resp.body_mut().read_json().map_err(|e| ApiFetchErr::Other(e.to_string()))?;
    let tag = body["tag_name"].as_str().unwrap_or("").to_string();
    let html_url = body["html_url"]
        .as_str()
        .unwrap_or("https://github.com/kitsuneorg/folderfox/releases")
        .to_string();
    Ok(ReleaseInfo { tag, html_url, body: Some(body) })
}

/// Fallback when GitHub API returns 403/429 (e.g. shared office/VPN IP):
/// `github.com/.../releases/latest` responds with 302 `Location: .../releases/tag/vX.Y.Z`
/// without consuming GitHub REST API rate-limit quota.
fn fetch_release_via_redirect(mirror: &str) -> Result<ReleaseInfo, String> {
    crate::util::ensure_tls_provider();
    let url = apply_mirror(mirror, RELEASES_LATEST_WEB);
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent();
    let resp = agent
        .get(&url)
        .header("User-Agent", &format!("FolderFox/{CURRENT_VERSION}"))
        .call()
        .map_err(|e| e.to_string())?;
    let loc = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| format!("запасной запрос releases/latest: нет заголовка Location (HTTP {})", resp.status()))?;
    let tag = parse_tag_from_redirect_location(loc)
        .ok_or_else(|| format!("запасной запрос releases/latest: неожиданный Location '{loc}'"))?;
    Ok(ReleaseInfo {
        html_url: format!("https://github.com/kitsuneorg/folderfox/releases/tag/{tag}"),
        tag,
        body: None,
    })
}

/// Extracts the release tag (`v0.5.1`) from a GitHub `/releases/tag/<tag>` redirect URL.
pub(crate) fn parse_tag_from_redirect_location(location: &str) -> Option<String> {
    let (_, tail) = location.split_once("/releases/tag/")?;
    let tag = tail.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty()
        || tag.len() > 64
        || tag == "."
        || tag == ".."
        || tag.contains("..")
        || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return None;
    }
    Some(tag.to_string())
}

fn head_content_length(agent: &ureq::Agent, url: &str) -> Option<u64> {
    let resp = agent
        .head(url)
        .header("User-Agent", &format!("FolderFox/{CURRENT_VERSION}"))
        .call()
        .ok()?;
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Address and size of a release file.
fn find_asset(release: &serde_json::Value, name: &str) -> Option<(String, u64)> {
    let asset = release["assets"].as_array()?.iter().find(|a| a["name"].as_str() == Some(name))?;
    Some((asset["browser_download_url"].as_str()?.to_string(), asset["size"].as_u64().unwrap_or(0)))
}

/// Loads the package into `to` and returns its bytes. There is no limit on
/// the whole time, only on silence: a slow line takes as long as it takes.
fn fetch_package(url: &str, size: u64, to: &Path) -> Result<Vec<u8>, String> {
    if size == 0 || size > MAX_PACKAGE {
        return Err(format!("wrong package size in the release: {size}"));
    }
    let never = AtomicBool::new(false);
    TOTAL.store(size, Ordering::Relaxed);
    crate::deps::download(url, to, size, &crate::deps::Watch { cancel: &never, paused: &never, done: &DONE })?;
    std::fs::read(to).map_err(|e| e.to_string())
}

fn download_text(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<String, String> {
    let bytes = download_bytes(agent, url, max_bytes)?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn download_bytes(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let mut resp = agent
        .get(url)
        .header("User-Agent", &format!("FolderFox/{CURRENT_VERSION}"))
        .call()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut out)
        .map_err(|e| e.to_string())?;
    if out.len() as u64 > max_bytes {
        return Err("download exceeds size limit".into());
    }
    Ok(out)
}

pub fn build_api_url(mirror: &str) -> String {
    let m = mirror.trim().trim_end_matches('/');
    // Only https mirrors: the release JSON picks the files to download.
    if m.is_empty() || !m.starts_with("https://") {
        RELEASES_API.to_string()
    } else if m.contains("repos/") || m.ends_with(".json") {
        m.to_string()
    } else {
        format!("{m}/{RELEASES_API}")
    }
}

pub fn apply_mirror(mirror: &str, url: &str) -> String {
    let m = mirror.trim().trim_end_matches('/');
    if m.is_empty() || !m.starts_with("https://") || m.ends_with(".json") || url.starts_with(m) {
        url.to_string()
    } else {
        format!("{m}/{url}")
    }
}

/// Parses `MAJOR.MINOR.PATCH[-dev.N]` for reliable update ordering:
/// `0.12.0-dev.10 < 0.12.0-dev.11 < 0.12.0 < 0.13.0`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let parse = |s: &str| -> (u32, u32, u32, bool, u32) {
        let s = s.trim().trim_start_matches('v');
        let s = s.split('+').next().unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut nums = core.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        let maj = nums.next().unwrap_or(0);
        let min = nums.next().unwrap_or(0);
        let pat = nums.next().unwrap_or(0);
        let is_stable = pre.is_none();
        let pre_num = pre
            .and_then(|p| p.rsplit('.').next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        (maj, min, pat, is_stable, pre_num)
    };
    parse(candidate) > parse(current)
}

/// Returns `true` if the OS reports a metered or roaming internet connection.
#[allow(clippy::needless_bool)]
pub fn is_metered_connection() -> bool {
    if std::env::var_os("FOLDERFOX_FORCE_METERED").is_some() {
        return true;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Networking::NetworkListManager::{
            INetworkCostManager, NLM_CONNECTION_COST_APPROACHINGDATALIMIT,
            NLM_CONNECTION_COST_FIXED, NLM_CONNECTION_COST_OVERDATALIMIT,
            NLM_CONNECTION_COST_ROAMING, NLM_CONNECTION_COST_VARIABLE, NetworkListManager,
        };
        use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

        let _com = crate::winutil::ComGuard::sta();
        let mgr: Result<INetworkCostManager, _> =
            unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) };
        if let Ok(mgr) = mgr {
            let mut cost = 0u32;
            if unsafe { mgr.GetCost(&mut cost, std::ptr::null()) }.is_ok() {
                let metered_mask = (NLM_CONNECTION_COST_FIXED.0
                    | NLM_CONNECTION_COST_VARIABLE.0
                    | NLM_CONNECTION_COST_OVERDATALIMIT.0
                    | NLM_CONNECTION_COST_ROAMING.0
                    | NLM_CONNECTION_COST_APPROACHINGDATALIMIT.0) as u32;
                return (cost & metered_mask) != 0;
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_state_identity_separates_installations() {
        let a = install_key(PackageKind::LinuxTar, Path::new("/tmp/folderfox-a/folderfox"));
        let b = install_key(PackageKind::LinuxTar, Path::new("/tmp/folderfox-b/folderfox"));
        let appimage = install_key(PackageKind::AppImage, Path::new("/tmp/folderfox-a/folderfox"));
        assert_ne!(a, b);
        assert_ne!(a, appimage);
        let mut state = UpdateState::default();
        assert!(state_belongs_to(&state, &a), "legacy state without identity is claimable");
        state.install = a.clone();
        assert!(state_belongs_to(&state, &a));
        assert!(!state_belongs_to(&state, &b));
    }

    #[test]
    fn semver_ordering_handles_dev_and_stable() {
        assert!(is_newer_version("0.12.0-dev.10", "0.12.0-dev.11"));
        assert!(is_newer_version("0.12.0-dev.11", "0.12.0"));
        assert!(is_newer_version("0.12.0", "0.12.1"));
        assert!(is_newer_version("0.12.9", "0.13.0"));
        assert!(!is_newer_version("0.12.0-dev.11", "0.12.0-dev.11"));
        assert!(!is_newer_version("0.12.0", "0.12.0-dev.99"));
    }

    #[test]
    fn mirror_url_formatting() {
        assert_eq!(build_api_url(""), RELEASES_API);
        assert_eq!(
            build_api_url("https://mirror.example.com/"),
            format!("https://mirror.example.com/{RELEASES_API}")
        );
        assert_eq!(
            build_api_url("https://mirror.example.com/latest.json"),
            "https://mirror.example.com/latest.json"
        );
    }

    #[test]
    fn package_names_and_comment_bind_version() {
        let win = package_asset(PackageKind::WindowsZip, "0.12.0");
        assert_eq!(win, "folderfox-v0.12.0-windows-x64.zip");
        assert_eq!(package_asset(PackageKind::LinuxTar, "0.12.0"), "folderfox-v0.12.0-linux-x64.tar.gz");
        assert_eq!(package_asset(PackageKind::AppImage, "0.12.0"), "folderfox-v0.12.0-x86_64.AppImage");
        assert_eq!(expected_comment(PackageKind::WindowsZip, "0.12.0"), format!("folderfox 0.12.0 {win}"));
        // The comment differs per kind, so a signature for one asset is not valid for another.
        assert_eq!(
            expected_comment(PackageKind::AppImage, "0.12.0"),
            "folderfox 0.12.0 folderfox-v0.12.0-x86_64.AppImage"
        );
        assert_ne!(
            expected_comment(PackageKind::LinuxTar, "0.12.0"),
            expected_comment(PackageKind::AppImage, "0.12.0")
        );
        assert_ne!(
            expected_comment(PackageKind::LinuxTar, "0.12.0"),
            expected_comment(PackageKind::LinuxTar, "0.12.1")
        );
    }

    #[test]
    fn package_asset_matches_x86_64_and_aarch64() {
        assert_eq!(
            package_asset_for_arch(PackageKind::WindowsZip, "0.12.0", "x86_64"),
            "folderfox-v0.12.0-windows-x64.zip"
        );
        assert_eq!(
            package_asset_for_arch(PackageKind::WindowsZip, "0.12.0", "aarch64"),
            "folderfox-v0.12.0-windows-arm64.zip"
        );
        assert_eq!(
            package_asset_for_arch(PackageKind::LinuxTar, "0.12.0", "x86_64"),
            "folderfox-v0.12.0-linux-x64.tar.gz"
        );
        assert_eq!(
            package_asset_for_arch(PackageKind::LinuxTar, "0.12.0", "aarch64"),
            "folderfox-v0.12.0-linux-arm64.tar.gz"
        );
        assert_eq!(
            package_asset_for_arch(PackageKind::AppImage, "0.12.0", "x86_64"),
            "folderfox-v0.12.0-x86_64.AppImage"
        );
        assert_eq!(
            package_asset_for_arch(PackageKind::AppImage, "0.12.0", "aarch64"),
            "folderfox-v0.12.0-aarch64.AppImage"
        );
    }

    #[test]
    fn package_must_be_newer_and_signed() {
        let k = PackageKind::LinuxTar;
        let older = verify_package(k, b"zip", "x", "0.0.1", MINISIGN_PUBLIC_KEY);
        assert!(older.unwrap_err().contains("not newer"));
        let unsigned = verify_package(k, b"zip", "not a signature", "999.0.0", MINISIGN_PUBLIC_KEY);
        assert!(unsigned.is_err());
    }

    #[test]
    fn release_files_are_found_with_their_size() {
        let release = serde_json::json!({ "assets": [
            { "name": "a.zip.minisig", "browser_download_url": "https://x/s", "size": 310 },
            { "name": "a.zip", "browser_download_url": "https://x/a", "size": 58_000_000u64 },
            { "name": "b.zip", "browser_download_url": "https://x/b" },
        ] });
        assert_eq!(find_asset(&release, "a.zip"), Some(("https://x/a".into(), 58_000_000)));
        assert_eq!(find_asset(&release, "b.zip"), Some(("https://x/b".into(), 0)));
        assert_eq!(find_asset(&release, "c.zip"), None);
        assert_eq!(find_asset(&serde_json::json!({}), "a.zip"), None);
        // No size, or far too much: not even asked for.
        for size in [0, MAX_PACKAGE + 1] {
            assert!(fetch_package("https://x/b", size, Path::new("/nowhere/x")).is_err());
        }
    }

    #[test]
    fn one_check_at_a_time() {
        let turn = Turn::take().unwrap();
        assert_eq!(progress(), Some((0, 0)));
        assert!(Turn::take().is_none());
        drop(turn);
        assert_eq!(progress(), None);
    }

    #[test]
    fn https_only_mirrors() {
        assert_eq!(build_api_url("http://mirror.example.com"), RELEASES_API);
        assert_eq!(apply_mirror("http://mirror.example.com", "https://github.com/x"), "https://github.com/x");
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write as _;
        let mut out = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut out);
        for (name, data) in files {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        out.into_inner()
    }

    #[test]
    fn package_entries_take_known_files_only() {
        let exe = WINDOWS_FILES[0];
        let z = zip_of(&[(&format!("folderfox-v1-x/{exe}"), b"EXE"), ("folderfox-v1-x/README.md", b"r"), ("evil/../x.dll", b"d")]);
        let e = package_entries(PackageKind::WindowsZip, &z).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0], (exe, b"EXE".to_vec()));
        let no_exe = zip_of(&[("README.md", b"r")]);
        assert!(package_entries(PackageKind::WindowsZip, &no_exe).is_err());
    }

    #[test]
    fn failed_probe_restores_every_file() {
        let dir = std::env::temp_dir().join(format!("folderfox-update-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("folderfox-fake.exe");
        let worker = dir.join("worker-fake.exe");
        std::fs::write(&exe, b"OLD_EXE").unwrap();
        std::fs::write(&worker, b"OLD_WORKER").unwrap();
        // Not runnable: the probe fails and everything must be restored.
        let files = vec![(exe.clone(), b"NEW_EXE".to_vec()), (worker.clone(), b"NEW_WORKER".to_vec())];
        assert!(install_files(&files, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
        assert_eq!(std::fs::read(&worker).unwrap(), b"OLD_WORKER");
        for p in [&exe, &worker] {
            assert!(!sidecar_path(p, "new").exists() && !sidecar_path(p, "bak").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Builds a `.tar.gz` from `(path, kind, data)`; symlinks use `data` as the link target.
    fn targz_of(files: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut tb = tar::Builder::new(Vec::new());
        for (path, ty, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*ty);
            h.set_mode(0o755);
            if *ty == tar::EntryType::Symlink {
                h.set_size(0);
                tb.append_link(&mut h, path, std::str::from_utf8(data).unwrap()).unwrap();
            } else {
                h.set_size(data.len() as u64);
                tb.append_data(&mut h, path, *data).unwrap();
            }
        }
        let tar_bytes = tb.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &tar_bytes).unwrap();
        gz.finish().unwrap()
    }

    const REG: tar::EntryType = tar::EntryType::Regular;

    #[test]
    fn tar_entries_take_known_files_from_nested_folder_only() {
        let t = targz_of(&[
            ("folderfox-v1-linux-x64/folderfox", REG, b"EXE"),
            ("folderfox-v1-linux-x64/folderfox-look", REG, b"LOOK"),
            ("folderfox-v1-linux-x64/README.md", REG, b"r"),
            ("folderfox-v1-linux-x64/install.sh", REG, b"sh"),
            ("folderfox-v1-linux-x64/folderfox.desktop", REG, b"d"),
            ("a/b/c/folderfox-preview-worker", REG, b"W"),
        ]);
        let e = package_entries(PackageKind::LinuxTar, &t).unwrap();
        assert_eq!(e.len(), 3);
        assert!(e.contains(&("folderfox", b"EXE".to_vec())));
        assert!(e.contains(&("folderfox-look", b"LOOK".to_vec())));
        assert!(e.contains(&("folderfox-preview-worker", b"W".to_vec())));
        // Flat archive works too.
        let flat = targz_of(&[("folderfox", REG, b"EXE")]);
        assert_eq!(package_entries(PackageKind::LinuxTar, &flat).unwrap().len(), 1);
    }

    #[test]
    fn tar_entries_require_main_binary_and_reject_duplicates() {
        let no_exe = targz_of(&[("d/README.md", REG, b"r"), ("d/folderfox-look", REG, b"L")]);
        assert!(package_entries(PackageKind::LinuxTar, &no_exe).unwrap_err().contains("missing"));
        let dup = targz_of(&[("one/folderfox", REG, b"A"), ("two/folderfox", REG, b"B")]);
        assert!(package_entries(PackageKind::LinuxTar, &dup).unwrap_err().contains("duplicate"));
        assert!(package_entries(PackageKind::LinuxTar, b"not a tarball").is_err());
    }

    #[test]
    fn tar_entries_ignore_symlinks_and_non_regular() {
        let t = targz_of(&[
            ("d/folderfox", REG, b"EXE"),
            // A symlink named like a known file must neither count nor be a duplicate.
            ("d/sub/folderfox-look", tar::EntryType::Symlink, b"/etc/passwd"),
            ("d/folderfox-preview-worker", tar::EntryType::Directory, b""),
        ]);
        let e = package_entries(PackageKind::LinuxTar, &t).unwrap();
        assert_eq!(e, vec![("folderfox", b"EXE".to_vec())]);
        // A symlink alone does not satisfy the required main binary.
        let only_link = targz_of(&[("d/folderfox", tar::EntryType::Symlink, b"/bin/sh")]);
        assert!(package_entries(PackageKind::LinuxTar, &only_link).is_err());
    }

    #[test]
    fn tar_entries_reject_oversized_files() {
        let t = targz_of(&[("d/folderfox", REG, b"0123456789abcdef")]);
        assert!(tar_entries(&t, LINUX_FILES, 8).unwrap_err().contains("too large"));
        assert!(tar_entries(&t, LINUX_FILES, 16).is_ok());
        // Oversized files that are not part of the package are skipped, not rejected.
        let t2 = targz_of(&[("d/folderfox", REG, b"EXE"), ("d/big.bin", REG, b"0123456789abcdef")]);
        assert_eq!(tar_entries(&t2, LINUX_FILES, 8).unwrap().len(), 1);
    }

    #[test]
    fn appimage_blob_needs_elf_header() {
        let mut ok = vec![0u8; 8192];
        ok[..4].copy_from_slice(b"\x7fELF");
        assert!(package_entries(PackageKind::AppImage, &ok).unwrap().is_empty());
        assert!(package_entries(PackageKind::AppImage, &vec![0u8; 8192]).is_err());
        assert!(package_entries(PackageKind::AppImage, b"\x7fELF").is_err());
    }

    #[test]
    fn install_kinds_decide_self_update() {
        let yes = |_: &Path| true;
        let no = |_: &Path| false;
        let p = Path::new;
        // Windows: any writable folder.
        assert!(updatable(PackageKind::WindowsZip, p("C:/F/folderfox.exe"), true, &yes));
        assert!(!updatable(PackageKind::WindowsZip, p("C:/Program Files/F/folderfox.exe"), true, &no));
        // Linux tar.gz: writable, not a system package path.
        assert!(updatable(PackageKind::LinuxTar, p("/home/u/folderfox/folderfox"), true, &yes));
        assert!(updatable(PackageKind::LinuxTar, p("/usr/local/bin/folderfox"), true, &yes));
        assert!(!updatable(PackageKind::LinuxTar, p("/usr/bin/folderfox"), true, &yes));
        assert!(!updatable(PackageKind::LinuxTar, p("/opt/folderfox/folderfox"), true, &no));
        // AppImage: needs the file to exist and a writable folder.
        assert!(updatable(PackageKind::AppImage, p("/home/u/Apps/f.AppImage"), true, &yes));
        assert!(!updatable(PackageKind::AppImage, p("/home/u/Apps/f.AppImage"), false, &yes));
        assert!(!updatable(PackageKind::AppImage, p("/opt/f.AppImage"), true, &no));
    }

    #[test]
    fn appimage_variable_of_another_program_is_not_a_target() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let (mount, other) = (base.join("mount"), base.join("other"));
        let exe = mount.join("usr/bin/folderfox");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&exe, b"EXE").unwrap();
        let image = base.join("folderfox.AppImage");
        std::fs::write(&image, b"IMAGE").unwrap();
        let of = |mount: Option<&Path>| linux_install_target(&exe, Some(image.clone()), mount.map(Path::to_path_buf));

        assert_eq!(of(Some(&mount)), (PackageKind::AppImage, image.clone()));
        assert_eq!(validated_appimage_path_for(&exe, Some(image.clone()), Some(mount.clone())), Some(image.clone()));
        // Inherited from another AppImage, or set by hand.
        let own = (PackageKind::LinuxTar, exe.clone());
        assert_eq!(of(Some(&other)), own);
        assert_eq!(validated_appimage_path_for(&exe, Some(image.clone()), Some(other.clone())), None);
        assert_eq!(of(Some(Path::new("/"))), own);
        assert_eq!(of(None), own);
        assert_eq!(linux_install_target(&exe, None, Some(mount.clone())), own);
    }

    #[test]
    fn only_a_plain_file_is_replaced_by_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("folderfox.AppImage");
        assert!(!is_replaceable(&image), "missing");
        std::fs::write(&image, b"IMAGE").unwrap();
        assert!(is_replaceable(&image));
        assert!(!is_replaceable(dir.path()), "a folder");
        assert!(!is_replaceable(Path::new("folderfox.AppImage")), "not a full path");
        #[cfg(unix)]
        {
            let link = dir.path().join("link.AppImage");
            std::os::unix::fs::symlink(&image, &link).unwrap();
            assert!(!is_replaceable(&link), "a link");
        }
    }

    #[test]
    fn rollback_only_touches_folderfox_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("folderfox");
        let notes = dir.path().join("notes.txt");
        std::fs::write(&exe, b"NEW_EXE").unwrap();
        std::fs::write(sidecar_path(&exe, "bak"), b"OLD_EXE").unwrap();
        std::fs::write(&notes, b"user notes").unwrap();
        std::fs::write(sidecar_path(&notes, "bak"), b"user backup").unwrap();
        let unrelated = dir.path().join("other-program");
        std::fs::write(&unrelated, b"OTHER_NEW").unwrap();
        std::fs::write(sidecar_path(&unrelated, "bak"), b"OTHER_OLD").unwrap();

        let errs = restore_known_backups(PackageKind::LinuxTar, &exe);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
        assert!(!sidecar_path(&exe, "bak").exists());
        // User files and unrelated `.bak` files are left alone.
        assert_eq!(std::fs::read(&notes).unwrap(), b"user notes");
        assert_eq!(std::fs::read(sidecar_path(&notes, "bak")).unwrap(), b"user backup");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"OTHER_NEW");
        assert_eq!(std::fs::read(sidecar_path(&unrelated, "bak")).unwrap(), b"OTHER_OLD");
    }

    #[test]
    fn appimage_install_rolls_back_when_probe_fails() {
        let dir = std::env::temp_dir().join(format!("folderfox-appimage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("folderfox-test.AppImage");
        std::fs::write(&img, b"OLD_IMAGE").unwrap();
        // Garbage is not executable: the probe of `.new` fails, the original stays untouched.
        assert!(install_appimage(&img, b"NEW_IMAGE").is_err());
        assert_eq!(std::fs::read(&img).unwrap(), b"OLD_IMAGE");
        assert!(!sidecar_path(&img, "new").exists() && !sidecar_path(&img, "bak").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No system hands out this process ID.
    const DEAD_PID: u32 = 999_999_999;

    /// A folder with a swapped-in update to 0.13.0 that nobody confirmed yet.
    fn pending_update() -> (tempfile::TempDir, PathBuf, UpdateState) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("folderfox");
        let look = dir.path().join("folderfox-look");
        std::fs::write(&exe, b"NEW_EXE").unwrap();
        std::fs::write(&look, b"NEW_LOOK").unwrap();
        std::fs::write(sidecar_path(&exe, "bak"), b"OLD_EXE").unwrap();
        std::fs::write(sidecar_path(&look, "bak"), b"OLD_LOOK").unwrap();
        std::fs::create_dir_all(dir.path().join(STAGE_DIR)).unwrap();
        let state = UpdateState {
            stage: UpdateStage::PendingVerify,
            to_version: "0.13.0".into(),
            install: "linux-tar|/tmp/folderfox".into(),
            ..Default::default()
        };
        (dir, exe, state)
    }

    fn launch(exe: &Path, state: &mut UpdateState, args: &[&str], me: u32, alive: &dyn Fn(u32) -> bool) -> PendingVerifyAction {
        let service = is_service_mode(args.first().map(std::ffi::OsStr::new));
        track_pending_verify(PackageKind::LinuxTar, exe, state, true, service, me, alive)
    }

    #[test]
    fn pid_liveness() {
        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(DEAD_PID));
        assert!(!is_pid_alive(0));
        assert!(!is_pid_alive(u32::MAX));
        // Ended but not collected yet (a zombie on Unix, an open handle on Windows).
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let start = std::time::Instant::now();
        while is_pid_alive(pid) && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let ended = !is_pid_alive(pid);
        let _ = child.wait();
        assert!(ended || !cfg!(any(target_os = "linux", windows)));
    }

    #[test]
    fn service_modes_never_attempt_or_roll_back() {
        let (dir, exe, mut state) = pending_update();
        let dead = |_: u32| false;
        for round in 0..3 {
            for mode in SERVICE_MODES {
                assert_eq!(launch(&exe, &mut state, &[mode, "x"], 100 + round, &dead), PendingVerifyAction::Ignore, "{mode}");
                assert!(!state.verify_attempted && state.verify_pid.is_none(), "{mode}");
            }
        }
        // Not even after a window launch that did crash: the next one handles it.
        assert_eq!(launch(&exe, &mut state, &[], 200, &dead), PendingVerifyAction::RecordAttempt);
        assert_eq!(launch(&exe, &mut state, &["--api", "{}"], 201, &dead), PendingVerifyAction::Ignore);
        assert_eq!((state.stage, state.verify_pid), (UpdateStage::PendingVerify, Some(200)));
        assert!(state.failed_version.is_empty());
        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
        assert!(sidecar_path(&exe, "bak").exists() && dir.path().join(STAGE_DIR).exists());

        for window in [None, Some("/home/u"), Some("--no-window"), Some("--new-window"), Some("--wake-plugin=x")] {
            assert!(!is_service_mode(window.map(std::ffi::OsStr::new)), "{window:?}");
        }
    }

    #[test]
    fn live_attempt_is_not_rolled_back() {
        let (_dir, exe, mut state) = pending_update();
        assert_eq!(launch(&exe, &mut state, &[], 300, &is_pid_alive), PendingVerifyAction::RecordAttempt);
        // The first launch is still starting: this test's own process stands in for it.
        state.verify_pid = Some(std::process::id());
        for _ in 0..2 {
            assert_eq!(launch(&exe, &mut state, &[], DEAD_PID, &is_pid_alive), PendingVerifyAction::Ignore);
        }
        assert_eq!((state.stage, state.verify_pid), (UpdateStage::PendingVerify, Some(std::process::id())));
        assert!(state.failed_version.is_empty());
        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
        // An attempt without a process proves nothing: it is made again.
        state.verify_pid = None;
        assert_eq!(launch(&exe, &mut state, &[], 301, &is_pid_alive), PendingVerifyAction::RecordAttempt);
        assert_eq!(state.verify_pid, Some(301));
    }

    #[test]
    fn dead_attempt_restores_backups_and_marks_version_failed() {
        let (dir, exe, mut state) = pending_update();
        state.verify_attempted = true;
        state.verify_pid = Some(DEAD_PID);
        let me = std::process::id();
        assert_eq!(pending_verify_action(&state, false, false, me, &is_pid_alive), PendingVerifyAction::Ignore);
        assert_eq!(main_backup(PackageKind::LinuxTar, &exe), Some(sidecar_path(&exe, "bak")));

        assert_eq!(launch(&exe, &mut state, &[], me, &is_pid_alive), PendingVerifyAction::RollBack);
        assert_eq!(std::fs::read(&exe).unwrap(), b"OLD_EXE");
        assert_eq!(std::fs::read(dir.path().join("folderfox-look")).unwrap(), b"OLD_LOOK");
        assert!(!sidecar_path(&exe, "bak").exists());
        assert!(!dir.path().join(STAGE_DIR).exists());
        assert_eq!(state.stage, UpdateStage::RolledBack);
        assert_eq!(state.failed_version, "0.13.0");
        assert!(!state.verify_attempted && state.verify_pid.is_none());
        assert!(state.rollback_reason.as_deref().unwrap().contains("новая версия не запустилась"));
        assert!(version_failed_before(&state, "0.13.0"));
        assert!(!version_failed_before(&state, "0.13.1"));
    }

    #[test]
    fn reused_own_pid_counts_as_a_dead_attempt() {
        let (_dir, _exe, mut state) = pending_update();
        state.verify_attempted = true;
        state.verify_pid = Some(7);
        assert_eq!(pending_verify_action(&state, true, false, 7, &|_| true), PendingVerifyAction::RollBack);
    }

    #[test]
    fn handed_over_launch_withdraws_only_its_own_attempt() {
        let (_dir, exe, mut state) = pending_update();
        assert_eq!(launch(&exe, &mut state, &[], 400, &|_| false), PendingVerifyAction::RecordAttempt);
        assert!(!withdraw_attempt(&mut state, true, 401));
        assert!(!withdraw_attempt(&mut state, false, 400));
        assert_eq!(state.verify_pid, Some(400));
        assert!(withdraw_attempt(&mut state, true, 400));
        // The next launch starts over instead of rolling back.
        assert_eq!(launch(&exe, &mut state, &[], 402, &|_| false), PendingVerifyAction::RecordAttempt);
    }

    #[test]
    fn state_lock_refuses_a_second_holder_and_is_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("sub").join("update_state.oslock");
        let guard = acquire_lock_at(&lock, 1).expect("initial lock");
        assert!(acquire_lock_at(&lock, 2).is_none());
        drop(guard);
        // A file left behind, whatever is in it, is not a held lock.
        assert!(lock.exists());
        std::fs::write(&lock, format!("{}", std::process::id())).unwrap();
        assert!(acquire_lock_at(&lock, LOCK_ATTEMPTS).is_some());
    }

    #[test]
    fn state_is_not_changed_without_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update_state.json");
        let held = acquire_lock_at(&path.with_extension("oslock"), 1).unwrap();
        let mut ran = false;
        assert!(with_state_at(&path, 2, |_| ran = true).is_none());
        assert!(!ran && !path.exists());
        drop(held);
        assert!(with_state_at(&path, LOCK_ATTEMPTS, |locked| locked.save()).unwrap().is_ok());
        assert!(path.exists());
    }

    #[test]
    fn concurrent_state_changes_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update_state.json");
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        with_state_at(&path, 3000, |locked| {
                            locked.state.last_check_unix += 1;
                            locked.save().unwrap();
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(with_state_at(&path, LOCK_ATTEMPTS, |locked| locked.state.last_check_unix), Some(20));
    }

    #[test]
    fn update_stage_keeps_the_strings_of_older_versions() {
        for (stage, text) in [
            (UpdateStage::Idle, "idle"),
            (UpdateStage::Staged, "staged"),
            (UpdateStage::PendingVerify, "pending_verify"),
            (UpdateStage::RolledBack, "rolled_back"),
            (UpdateStage::RollbackFailed, "rollback_failed"),
        ] {
            assert_eq!(serde_json::to_value(stage).unwrap(), text);
            assert_eq!(serde_json::from_value::<UpdateStage>(text.into()).unwrap(), stage);
        }
        // An unknown stage does not take the other fields with it.
        for stage in [r#""""#, r#""downloading""#, "null", "7"] {
            let json = format!(r#"{{"stage":{stage},"failed_version":"0.6.2","last_check_unix":5}}"#);
            let state: UpdateState = serde_json::from_str(&json).unwrap();
            assert_eq!((state.stage, state.failed_version.as_str(), state.last_check_unix), (UpdateStage::Idle, "0.6.2", 5));
        }
        assert_eq!(serde_json::from_str::<UpdateState>("{}").unwrap().stage, UpdateStage::Idle);
    }

    #[test]
    fn service_modes_leave_a_staged_package_alone() {
        for mode in SERVICE_MODES {
            let service = is_service_mode(Some(std::ffi::OsStr::new(mode)));
            assert_eq!(startup_work(UpdateStage::Staged, true, service), StartupWork::Nothing, "{mode}");
        }
        assert_eq!(startup_work(UpdateStage::Staged, true, false), StartupWork::Apply);
        assert_eq!(startup_work(UpdateStage::Staged, false, false), StartupWork::Nothing);
        assert_eq!(startup_work(UpdateStage::PendingVerify, true, false), StartupWork::Verify);
        assert_eq!(startup_work(UpdateStage::RollbackFailed, true, false), StartupWork::ShowNotice);
    }

    #[test]
    fn confirmed_start_is_saved_and_never_rolled_back() {
        let (dir, exe, mut state) = pending_update();
        let mine = state.install.clone();
        state.verify_attempted = true;
        state.verify_pid = Some(DEAD_PID);
        let path = dir.path().join("update_state.json");
        crate::util::write_json_atomic(&path, &state, false).unwrap();
        let confirm = |mine: &str| {
            with_state_at(&path, LOCK_ATTEMPTS, |locked| confirm_start(locked, PackageKind::LinuxTar, &exe, mine)).unwrap()
        };

        assert!(!confirm("linux-tar|/another/folderfox"));
        assert!(sidecar_path(&exe, "bak").exists());
        assert!(confirm(&mine));
        assert!(!sidecar_path(&exe, "bak").exists() && !dir.path().join(STAGE_DIR).exists());
        let saved: UpdateState = crate::util::load_json_resilient(&path);
        assert_eq!((saved.stage, saved.verify_attempted, saved.verify_pid), (UpdateStage::Idle, false, None));
        assert_eq!(startup_work(saved.stage, true, false), StartupWork::Nothing);
        assert_eq!(std::fs::read(&exe).unwrap(), b"NEW_EXE");
        assert!(!confirm(&mine), "only once");
    }

    #[test]
    fn backups_stay_when_the_confirmation_cannot_be_saved() {
        let (dir, exe, state) = pending_update();
        let mine = state.install.clone();
        let lock = acquire_lock_at(&dir.path().join("test.oslock"), 1).unwrap();
        // The folder of the state file is a file: saving fails.
        let mut locked = LockedState { state, path: exe.join("update_state.json"), _lock: lock };
        assert!(!confirm_start(&mut locked, PackageKind::LinuxTar, &exe, &mine));
        assert!(sidecar_path(&exe, "bak").exists() && dir.path().join(STAGE_DIR).exists());
    }

    #[test]
    fn a_new_package_waits_for_the_update_before() {
        let staged_by = |install: &str, stage| {
            let mut state = UpdateState { stage, install: install.into(), failed_version: "0.6.2".into(), ..Default::default() };
            claim_for_staging(&mut state, "a").map(|()| (state.install, state.failed_version))
        };
        for stage in [UpdateStage::PendingVerify, UpdateStage::RollbackFailed] {
            assert!(staged_by("a", stage).is_err() && staged_by("b", stage).is_err());
        }
        assert!(staged_by("b", UpdateStage::Staged).is_err());
        for stage in [UpdateStage::Idle, UpdateStage::Staged, UpdateStage::RolledBack] {
            assert_eq!(staged_by("a", stage), Ok(("a".into(), "0.6.2".into())));
        }
        assert_eq!(staged_by("b", UpdateStage::Idle), Ok(("a".into(), String::new())));
    }

    #[test]
    fn stale_failed_files_are_removed_on_startup() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("folderfox");
        let at = |name: String| dir.path().join(name);
        let stale = [
            at(format!("folderfox.failed-{DEAD_PID}")),
            at(format!("folderfox.failed-{}", std::process::id())),
            at(format!("folderfox-look.failed-{DEAD_PID}")),
        ];
        let kept = [
            exe.clone(),
            at("folderfox.bak".into()),
            at("folderfox.failed-".into()),
            at("folderfox.failed-notes".into()),
            at("folderfox.failed-+5".into()),
            at(format!("other.failed-{DEAD_PID}")),
        ];
        for p in stale.iter().chain(&kept) {
            std::fs::write(p, b"x").unwrap();
        }
        remove_failed_leftovers(PackageKind::LinuxTar, &exe);
        assert!(stale.iter().all(|p| !p.exists()), "{stale:?}");
        assert!(kept.iter().all(|p| p.exists()), "{kept:?}");

        let image = at("My.AppImage".into());
        let old = at(format!("My.AppImage.failed-{DEAD_PID}"));
        std::fs::write(&old, b"x").unwrap();
        remove_failed_leftovers(PackageKind::AppImage, &image);
        assert!(!old.exists());
    }

    #[test]
    fn restart_waits_for_all_active_jobs() {
        assert!(restart_guard(false).is_ok());
        assert!(restart_guard(true).unwrap_err().contains("Сначала дождитесь"));
    }

    #[test]
    fn redirect_fallback_parses_tag_and_ignores_build_metadata() {
        assert_eq!(
            parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases/tag/v0.5.1").as_deref(),
            Some("v0.5.1")
        );
        assert_eq!(
            parse_tag_from_redirect_location("/kitsuneorg/folderfox/releases/tag/v0.6.0-rc.1?foo=1").as_deref(),
            Some("v0.6.0-rc.1")
        );
        assert_eq!(parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases"), None);
        assert_eq!(parse_tag_from_redirect_location("https://github.com/kitsuneorg/folderfox/releases/tag/../../evil"), None);
        assert!(!is_newer_version("0.5.1+build.1", "0.5.1+build.2"));
        assert!(is_newer_version("0.5.0+abc", "0.5.1+def"));
    }
}
