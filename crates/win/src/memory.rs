//! Process memory statistics and working-set trimming.

use std::mem::size_of;

use windows::Win32::System::ProcessStatus::{
    EmptyWorkingSet, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::GetCurrentProcess;

/// Private working set in bytes (the number Windows Task Manager shows).
pub fn get_private_working_set_bytes() -> u64 {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX2::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
    counters.cb = size;
    let result = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX2).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
    };
    if result.is_ok() && counters.PrivateWorkingSetSize > 0 {
        return counters.PrivateWorkingSetSize as u64;
    }

    // Fall back to the plain working set when the EX2 counter is unavailable.
    let mut basic = PROCESS_MEMORY_COUNTERS::default();
    let basic_size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    basic.cb = basic_size;
    if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut basic, basic_size) }.is_ok() {
        return basic.WorkingSetSize as u64;
    }
    0
}

/// Human readable memory usage, e.g. `"42.5 MB"`.
pub fn get_formatted_memory_usage() -> String {
    let megabytes = get_private_working_set_bytes() as f64 / (1024.0 * 1024.0);
    format!("{megabytes:.1} MB")
}

/// Asks Windows to trim our working set; returns `true` on success.
pub fn trim_working_set() -> bool {
    unsafe { EmptyWorkingSet(GetCurrentProcess()).is_ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn working_set_is_positive_and_formatted() {
        assert!(get_private_working_set_bytes() > 0);
        let formatted = get_formatted_memory_usage();
        assert!(formatted.ends_with(" MB"), "unexpected format: {formatted}");
    }
}
