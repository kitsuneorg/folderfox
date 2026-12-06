//! Fast index build from the NTFS MFT (Windows, needs admin rights).
//!
//! `folderfox --mft-build <index dir>` is started through UAC, reads the MFT
//! of every fixed NTFS drive (seconds instead of minutes), walks the other
//! fixed drives normally, writes `index.bin` with the journal positions and
//! exits. Nothing stays running: afterwards the unprivileged app keeps the
//! index current through its change layer (see `index_changes`).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// When the elevated build was started from this app (for the status line).
static STARTED: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
/// A started build is no longer reported after this long.
const WAIT_AT_MOST: Duration = Duration::from_secs(300);

fn error_file() -> Option<PathBuf> {
    crate::index::index_dir().map(|d| d.join("mft_error.txt"))
}

/// Whether an elevated build started from here has not finished yet.
pub fn running() -> bool {
    let mut g = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let Some((at, built)) = *g else { return false };
    let done = crate::index::status().built.map_or(0, |t| {
        t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }) != built;
    if done || at.elapsed() > WAIT_AT_MOST || last_error().is_some() {
        *g = None;
        return false;
    }
    true
}

/// The error of the last elevated build, if it failed.
pub fn last_error() -> Option<String> {
    let text = std::fs::read_to_string(error_file()?).ok()?;
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(windows)]
pub fn start_elevated() -> Result<(), String> {
    use crate::i18n::tr;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    if running() || crate::index::is_building() {
        return Err(tr("индекс уже строится").into());
    }
    let dir = crate::index::index_dir().ok_or("no data dir")?;
    let _ = std::fs::create_dir_all(&dir);
    if let Some(f) = error_file() {
        let _ = std::fs::remove_file(f);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let exe_w = wide(&exe.to_string_lossy());
    let args_w = wide(&format!("--mft-build \"{}\"", dir.to_string_lossy().trim_end_matches('\\')));
    let h = unsafe {
        ShellExecuteW(None, w!("runas"), PCWSTR(exe_w.as_ptr()), PCWSTR(args_w.as_ptr()), PCWSTR::null(), SW_HIDE)
    };
    if (h.0 as isize) <= 32 {
        return Err(tr("Не удалось запустить с правами администратора (UAC отменён)").into());
    }
    let built = crate::index::status()
        .built
        .map_or(0, |t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), built));
    Ok(())
}

#[cfg(not(windows))]
pub fn start_elevated() -> Result<(), String> {
    Err("NTFS MFT is only available on Windows".into())
}

/// Entry point of `folderfox --mft-build <index dir>` (before GPUI starts).
pub fn run(dir: Option<PathBuf>) {
    let Some(dir) = dir else { return };
    // Elevated, writing into a folder the user owns: only a plain folder,
    // reached without links or junctions, is written to.
    if !plain_dir(&dir) {
        return;
    }
    crate::index::set_dir(dir);
    let result = build();
    if let Some(f) = error_file() {
        // Never through a link planted under this name.
        let _ = std::fs::remove_file(&f);
        if let Err(e) = result {
            use std::io::Write as _;
            if let Ok(mut out) = std::fs::OpenOptions::new().write(true).create_new(true).open(&f) {
                let _ = out.write_all(e.as_bytes());
            }
        }
    }
}

/// An absolute folder whose real path is the path itself (no symlink or
/// junction anywhere on the way) and that is not a link itself.
fn plain_dir(dir: &std::path::Path) -> bool {
    if !dir.is_absolute() {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else { return false };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    let Ok(real) = std::fs::canonicalize(dir) else { return false };
    let real = real.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    crate::util::path_eq(std::path::Path::new(&real), dir)
}

#[cfg(windows)]
fn build() -> Result<(), String> {
    use std::collections::HashMap;

    let skip = crate::index::skip_list();
    let mut rec = crate::index::Records::default();
    let mut journals = HashMap::new();
    let ntfs = folderfox_win::mft::ntfs_drive_letters();
    let mut walk_roots = Vec::new();
    let mut read = 0usize;
    let mut last_err = None;
    for root in crate::index::default_roots() {
        let letter = root.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase());
        let vol = letter
            .filter(|l| ntfs.contains(l))
            .map(|l| folderfox_win::mft::MftVolume::build(l));
        match vol {
            Some(Ok(v)) => {
                let root_text = root.to_string_lossy().into_owned();
                if crate::index::keeps(&root_text, &skip) {
                    rec.push(true, &root_text);
                }
                v.for_each_path(|p, is_dir| {
                    if crate::index::keeps(p, &skip) {
                        rec.push(is_dir, p);
                    }
                });
                journals.insert(root_text, v.journal());
                read += 1;
                // The volume's records go before the next one is read.
                drop(v);
            }
            Some(Err(e)) => {
                last_err = Some(e);
                walk_roots.push(root);
            }
            None => walk_roots.push(root),
        }
    }
    if read == 0 {
        return Err(last_err.unwrap_or_else(|| "No NTFS drives found".into()));
    }
    // Journal positions of walked drives are taken before the walk.
    journals.extend(crate::index::journal_positions(&walk_roots));
    crate::index::walk_roots(&walk_roots, &skip, &mut rec);
    crate::index::write_built(rec, journals)
}

#[cfg(not(windows))]
fn build() -> Result<(), String> {
    Err("NTFS MFT is only available on Windows".into())
}

/// What the settings page shows about the MFT build.
#[derive(Clone, Debug, Default)]
pub struct MftState {
    pub running: bool,
    pub error: Option<String>,
}

pub fn state() -> MftState {
    MftState { running: running(), error: last_error() }
}
