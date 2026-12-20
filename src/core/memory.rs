// SPDX-License-Identifier: GPL-3.0-only
//! Cross-platform process memory queries backed by `libmimalloc-sys` and `/proc` on Linux.

/// Cross-platform process memory usage snapshot (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    /// Current resident set size (Working Set on Windows, RSS on macOS/Linux; 0 if unavailable).
    pub rss_bytes: usize,
    /// Peak resident set size reported by the OS (0 if unavailable).
    pub peak_rss_bytes: usize,
    /// Committed / private virtual memory reported by the OS (0 if unavailable).
    pub commit_bytes: usize,
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_status_kib(status: &str, key: &str) -> Option<usize> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let kib = rest.split_whitespace().next()?.parse::<usize>().ok()?;
            return kib.checked_mul(1024);
        }
    }
    None
}

/// Queries current process memory usage across platforms (Windows, macOS, Linux, BSD)
/// via `libmimalloc_sys::mi_process_info`, preferring `/proc/self/status` `VmRSS` / `VmHWM`
/// on Linux for live process RSS. Leaves `rss_bytes == 0` if live RSS is unavailable.
pub fn process_memory() -> ProcessMemory {
    let mut rss_bytes = 0usize;
    let mut peak_rss_bytes = 0usize;
    let mut commit_bytes = 0usize;
    // SAFETY: All non-null pointers reference valid stack locals; null pointers are explicitly
    // supported by `mi_process_info`.
    unsafe {
        libmimalloc_sys::mi_process_info(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut rss_bytes,
            &raw mut peak_rss_bytes,
            &raw mut commit_bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }

    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        if let Some(vm_rss) = parse_proc_status_kib(&status, "VmRSS:") {
            rss_bytes = vm_rss;
        }
        if let Some(vm_hwm) = parse_proc_status_kib(&status, "VmHWM:") {
            peak_rss_bytes = peak_rss_bytes.max(vm_hwm);
        }
    }

    ProcessMemory {
        rss_bytes,
        peak_rss_bytes,
        commit_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_reports_nonzero_rss_and_parses_proc_status() {
        let mem = process_memory();
        assert!(mem.rss_bytes > 0, "expected positive process RSS: {mem:?}");
        let sample =
            "Name:\tarad-forge\nVmPeak:\t  500000 kB\nVmHWM:\t  204800 kB\nVmRSS:\t  131072 kB\n";
        assert_eq!(
            parse_proc_status_kib(sample, "VmRSS:"),
            Some(131_072 * 1024)
        );
        assert_eq!(
            parse_proc_status_kib(sample, "VmHWM:"),
            Some(204_800 * 1024)
        );
        assert_eq!(parse_proc_status_kib(sample, "Missing:"), None);
    }
}
