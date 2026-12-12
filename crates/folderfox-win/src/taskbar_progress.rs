//! Windows taskbar button progress indicator (`ITaskbarList3`), matching
//! Explorer while copying/moving files.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
    TaskbarList,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
    None,
    Indeterminate,
    Normal { done: u64, total: u64 },
    Paused { done: u64, total: u64 },
    Error,
}

/// Posts a taskbar progress update to the shared STA thread for `hwnd`.
pub fn set_progress(hwnd: isize, state: ProgressState) {
    if hwnd == 0 {
        return;
    }
    crate::sta::post(move |_| unsafe {
        thread_local! {
            // Made once on the STA thread, not for every update.
            static LIST: std::cell::RefCell<Option<ITaskbarList3>> = const { std::cell::RefCell::new(None) };
        }
        let made = LIST.with_borrow_mut(|list| {
            if list.is_none() {
                let tb: Option<ITaskbarList3> = CoCreateInstance(&TaskbarList, None, CLSCTX_ALL).ok();
                *list = tb.filter(|tb| tb.HrInit().is_ok());
            }
            list.clone()
        });
        let Some(tb) = made else {
            return;
        };
        let w = HWND(hwnd as *mut _);
        match state {
            ProgressState::None => {
                let _ = tb.SetProgressState(w, TBPF_NOPROGRESS);
            }
            ProgressState::Indeterminate => {
                let _ = tb.SetProgressState(w, TBPF_INDETERMINATE);
            }
            ProgressState::Normal { done, total } => {
                let _ = tb.SetProgressState(w, TBPF_NORMAL);
                let _ = tb.SetProgressValue(w, done, total.max(1));
            }
            ProgressState::Paused { done, total } => {
                let _ = tb.SetProgressState(w, TBPF_PAUSED);
                let _ = tb.SetProgressValue(w, done, total.max(1));
            }
            ProgressState::Error => {
                let _ = tb.SetProgressState(w, TBPF_ERROR);
            }
        }
    });
}
