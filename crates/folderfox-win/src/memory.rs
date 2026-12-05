//! Process memory inspection and working-set trimming for low-RAM background
//! (tray) mode.

use windows::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows::Win32::System::Threading::GetCurrentProcess;

/// Current resident working set of this process in bytes.
pub fn working_set_bytes() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    ok.as_bool().then_some(counters.WorkingSetSize as u64)
}

/// Asks Windows to trim unused pages from this process's working set.
/// Called when the last window closes into background tray mode (after
/// dropping in-memory caches) so idle RAM stays minimal.
pub fn trim_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}
