//! Lightweight ring-buffered diagnostics logger for state transitions, errors
//! and crash reports. Never call from the 2.5 ms real-time packet hot path.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Instant;

const MAX_LOG_ENTRIES: usize = 128;

struct DiagStore {
    epoch: Instant,
    entries: Mutex<VecDeque<String>>,
}

fn store() -> &'static DiagStore {
    static STORE: OnceLock<DiagStore> = OnceLock::new();
    STORE.get_or_init(|| DiagStore {
        epoch: Instant::now(),
        entries: Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
    })
}

fn push_entry(level: &str, component: &str, message: &str) {
    let s = store();
    let secs = s.epoch.elapsed().as_secs_f64();
    let line = format!("[+{secs:8.3}s] [{level}] [{component}] {message}");
    let mut guard = s.entries.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_LOG_ENTRIES {
        guard.pop_front();
    }
    guard.push_back(line);
}

/// Log an informational state transition.
pub fn info(component: &str, message: impl AsRef<str>) {
    push_entry("INFO", component, message.as_ref());
}

/// Log a recoverable error / fallback.
pub fn warn(component: &str, message: impl AsRef<str>) {
    push_entry("WARN", component, message.as_ref());
}

/// Log a fatal / unrecoverable condition.
pub fn error(component: &str, message: impl AsRef<str>) {
    push_entry("ERR ", component, message.as_ref());
}

/// Export a pasteable diagnostics bundle containing platform metadata,
/// caller-supplied live telemetry, and the last 128 state/error events.
pub fn export_report(live_summary: &str) -> String {
    let mut out = format!(
        "=== AudioShare Ultra Diagnostics ===\n\
         OS/Arch : {}/{}\n\
         Version : {}\n\
         {}\n\
         --- Event Log (newest last) ---\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        env!("CARGO_PKG_VERSION"),
        live_summary.trim()
    );
    let guard = store().entries.lock().unwrap_or_else(|e| e.into_inner());
    for line in guard.iter() {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Atomically append a panic line and format all buffered diagnostic entries
/// under a single non-blocking `try_lock()` guard.
fn record_and_format_panic(panic_msg: &str) -> String {
    let s = store();
    let secs = s.epoch.elapsed().as_secs_f64();
    let line = format!("[+{secs:8.3}s] [ERR ] [panic] {panic_msg}");

    let mut out = format!(
        "=== AudioShare Ultra Diagnostics ===\n\
         OS/Arch : {}/{}\n\
         Version : {}\n\
         Status  : FATAL PANIC\n\
         --- Event Log (newest last) ---\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        env!("CARGO_PKG_VERSION"),
    );

    // Hold a single `try_lock()` guard across both the ring append and full
    // 128-entry dump so a concurrent writer cannot race in between two lock
    // acquisitions and cause historical entries to be silently dropped.
    let guard_opt = match s.entries.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    };

    if let Some(mut guard) = guard_opt {
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(line);
        for entry in guard.iter() {
            out.push_str(entry);
            out.push('\n');
        }
    } else {
        out.push_str(&line);
        out.push('\n');
    }

    out
}

/// Install a panic hook that writes the last diagnostic buffer + panic location
/// to `crash_log_path` before `panic = "abort"` terminates a release binary.
pub fn install_crash_hook(crash_log_path: std::path::PathBuf) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        // Never block on the log mutex here. The panic may have fired while
        // this thread already held it (e.g. inside a formatting call), and a
        // second blocking lock() would deadlock before the crash log is
        // written. A single `try_lock()` guard keeps the hook bounded while
        // atomically pushing the panic line and dumping all buffered entries.
        let out = record_and_format_panic(&panic_info.to_string());
        let _ = std::fs::write(&crash_log_path, out);
        prev(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialize tests that share the process-global diagnostic ring buffer so
    /// `test_diagnostics_ring_buffer_is_bounded` cannot evict entries mid-test.
    static DIAG_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn test_diagnostics_ring_buffer_exports_events() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let report = export_report("Test: ring buffer");
        assert!(report.contains("OS/Arch"));
        assert!(report.contains("Test: ring buffer"));
        warn("test-component", "a recoverable fallback");
        let report = export_report("Test: after warn");
        assert!(report.contains("[WARN] [test-component] a recoverable fallback"));
    }

    #[test]
    fn test_diagnostics_ring_buffer_is_bounded() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..MAX_LOG_ENTRIES + 32 {
            info("flood", format!("entry {i}"));
        }
        let report = export_report("");
        let lines = report.lines().filter(|l| l.contains("[INFO] [flood]")).count();
        assert!(lines <= MAX_LOG_ENTRIES, "ring overflowed: {lines} entries");
        assert!(!report.contains("entry 31")); // oldest entries evicted
        assert!(report.contains("entry 159")); // newest retained
    }

    #[test]
    fn test_crash_hook_captures_history_and_panic_atomically() {
        let _guard = DIAG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let marker = "pre-crash-state-transition-marker";
        info("crash-test", marker);

        let crash_path = std::env::temp_dir().join(format!(
            "audioshare_crash_hook_test_{}.log",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&crash_path);

        // Install crash hook, trigger a caught panic, and verify both
        // historical ring entries and the panic message were written atomically.
        install_crash_hook(crash_path.clone());
        let res = std::panic::catch_unwind(|| {
            panic!("synthetic panic for crash hook verification");
        });
        assert!(res.is_err(), "expected caught panic");

        let written = std::fs::read_to_string(&crash_path)
            .expect("crash hook must write crash log file");
        let _ = std::fs::remove_file(&crash_path);

        assert!(
            written.contains("Status  : FATAL PANIC"),
            "missing fatal panic header: {written}"
        );
        assert!(
            written.contains(marker),
            "missing historical diagnostic entry: {written}"
        );
        assert!(
            written.contains("[ERR ] [panic]")
                && written.contains("synthetic panic for crash hook verification"),
            "missing panic payload in crash log: {written}"
        );
    }
}
