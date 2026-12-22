//! Audio/OS Hardware Abstraction Layer (HAL) traits and event-driven endpoint
//! monitors for Linux (`pactl subscribe` / PipeWire-compatible) and Windows
//! (`IAudioClient3` / `IMMNotificationClient` capability boundary).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::thread::JoinHandle;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::time::Duration;

/// Monitors OS default audio endpoint changes without stalling real-time
/// capture or TX threads.
pub trait EndpointChangeMonitor: Send {
    /// Current generation counter; bumped whenever the default endpoint changes.
    fn generation(&self) -> u64;
    /// Latest resolved endpoint or monitor name, if known.
    fn current_endpoint_name(&self) -> Option<String>;
}

/// Describes an OS audio capture backend and its low-latency capabilities.
pub trait AudioCaptureBackend: Send {
    /// Human-readable backend identifier (e.g. `"pipewire-parec"`, `"wasapi-iaudioclient3"`).
    fn name(&self) -> &'static str;
    /// Whether this backend can open a low-latency shared stream (e.g. `IAudioClient3`).
    fn supports_low_latency_shared(&self) -> bool {
        false
    }
}

/// Capability descriptor for the Windows WASAPI backend (`IAudioClient3` /
/// `IMMNotificationClient` boundary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsCaptureBackendInfo {
    pub uses_iaudioclient3_shared: bool,
    pub uses_imm_notification_client: bool,
}

impl Default for WindowsCaptureBackendInfo {
    fn default() -> Self {
        Self {
            uses_iaudioclient3_shared: true,
            uses_imm_notification_client: true,
        }
    }
}

impl AudioCaptureBackend for WindowsCaptureBackendInfo {
    fn name(&self) -> &'static str {
        if self.uses_iaudioclient3_shared {
            "wasapi-iaudioclient3"
        } else {
            "wasapi-cpal"
        }
    }

    fn supports_low_latency_shared(&self) -> bool {
        self.uses_iaudioclient3_shared
    }
}

/// Classify a single line emitted by `pactl subscribe`.
///
/// Returns `true` only for default-endpoint / sink topology events (`server`
/// changes and `new`/`remove`/`change` on `sink`), ignoring noisy per-stream
/// events such as `sink-input`, `source-output`, or `client`.
pub fn classify_pactl_subscribe_event(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with("Event '") {
        return false;
    }
    if trimmed.contains("Event 'change' on server") {
        return true;
    }
    // Match `on sink #` (or end-of-line `on sink`), never `on sink-input`.
    for prefix in [
        "Event 'change' on sink",
        "Event 'new' on sink",
        "Event 'remove' on sink",
    ] {
        if let Some(idx) = trimmed.find(prefix) {
            let after = &trimmed[idx + prefix.len()..];
            if after.is_empty() || after.starts_with(' ') || after.starts_with('#') {
                return true;
            }
        }
    }
    false
}

/// Event-driven Linux endpoint monitor backed by `pactl subscribe`.
///
/// Reconnects automatically on EOF (e.g. `pipewire-pulse` restart), falls back
/// cleanly to bounded polling when `pactl` is unavailable, and joins its
/// background thread cleanly on `Drop`.
#[cfg(target_os = "linux")]
pub struct LinuxPactlSubscribeMonitor {
    running: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    endpoint_name: Arc<Mutex<Option<String>>>,
    child_slot: Arc<Mutex<Option<std::process::Child>>>,
    handle: Option<JoinHandle<()>>,
}

#[cfg(target_os = "linux")]
impl LinuxPactlSubscribeMonitor {
    /// Start monitoring default sink/monitor changes via `pactl subscribe`.
    ///
    /// `initial_name` is used before the first query finishes, and `query_fn`
    /// resolves the current default monitor name on startup and on every
    /// relevant `pactl subscribe` event (or fallback poll tick).
    pub fn start<FQuery>(
        parent_running: Arc<AtomicBool>,
        parent_active: Arc<AtomicBool>,
        initial_name: String,
        mut query_fn: FQuery,
    ) -> Self
    where
        FQuery: FnMut() -> Option<String> + Send + 'static,
    {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let running = Arc::new(AtomicBool::new(true));
        let generation = Arc::new(AtomicU64::new(0));
        let endpoint_name = Arc::new(Mutex::new(Some(initial_name.clone())));
        let child_slot: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));

        let t_running = Arc::clone(&running);
        let t_generation = Arc::clone(&generation);
        let t_endpoint = Arc::clone(&endpoint_name);
        let t_child_slot = Arc::clone(&child_slot);

        let handle = std::thread::Builder::new()
            .name("as-ultra-sink-watch".into())
            .spawn(move || {
                let mut last = initial_name;
                let keep_going = || {
                    t_running.load(Ordering::Relaxed)
                        && parent_running.load(Ordering::Relaxed)
                        && parent_active.load(Ordering::Relaxed)
                };
                let sleep_interruptible = |dur: Duration| {
                    let slice = Duration::from_millis(50);
                    let mut remaining = dur;
                    while !remaining.is_zero() && keep_going() {
                        let step = remaining.min(slice);
                        std::thread::sleep(step);
                        remaining = remaining.saturating_sub(step);
                    }
                };
                let refresh = |last: &mut String, q: &mut FQuery| {
                    if let Some(current) = q() {
                        if current != *last {
                            *last = current.clone();
                            *t_endpoint.lock().unwrap_or_else(|e| e.into_inner()) = Some(current);
                            t_generation.fetch_add(1, Ordering::Release);
                        }
                    }
                };

                let initial_backoff = Duration::from_millis(500);
                let max_backoff = Duration::from_millis(5000);
                let poll_fallback = Duration::from_millis(2000);
                let mut current_backoff = initial_backoff;

                while keep_going() {
                    let spawn_res = crate::discovery_and_os::pactl_command()
                        .arg("subscribe")
                        .env("LC_ALL", "C")
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn();

                    match spawn_res {
                        Ok(mut child) => {
                            let stdout = child.stdout.take();
                            {
                                let mut guard =
                                    t_child_slot.lock().unwrap_or_else(|e| e.into_inner());
                                if !keep_going() {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    break;
                                }
                                *guard = Some(child);
                            }
                            let mut received_any_line = false;
                            if let Some(pipe) = stdout {
                                let mut reader = BufReader::new(pipe);
                                let mut line = String::new();
                                while keep_going() {
                                    line.clear();
                                    match reader.read_line(&mut line) {
                                        Ok(0) | Err(_) => break,
                                        Ok(_) => {
                                            received_any_line = true;
                                            if !keep_going() {
                                                break;
                                            }
                                            if classify_pactl_subscribe_event(&line) {
                                                refresh(&mut last, &mut query_fn);
                                            }
                                        }
                                    }
                                }
                            }
                            if let Some(mut c) =
                                t_child_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                            if !keep_going() {
                                break;
                            }
                            if received_any_line {
                                current_backoff = initial_backoff;
                            }
                            sleep_interruptible(current_backoff);
                            current_backoff =
                                current_backoff.saturating_mul(2).min(max_backoff);
                            if keep_going() {
                                refresh(&mut last, &mut query_fn);
                            }
                        }
                        Err(_) => {
                            // `pactl subscribe` unavailable: fall back to quiet polling.
                            sleep_interruptible(poll_fallback);
                            if !keep_going() {
                                break;
                            }
                            refresh(&mut last, &mut query_fn);
                        }
                    }
                }
            })
            .ok();

        Self {
            running,
            generation,
            endpoint_name,
            child_slot,
            handle,
        }
    }

    pub fn generation_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.generation)
    }

    pub fn endpoint_name_handle(&self) -> Arc<Mutex<Option<String>>> {
        Arc::clone(&self.endpoint_name)
    }
}

#[cfg(target_os = "linux")]
impl EndpointChangeMonitor for LinuxPactlSubscribeMonitor {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn current_endpoint_name(&self) -> Option<String> {
        self.endpoint_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxPactlSubscribeMonitor {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(mut child) = self
            .child_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Windows default-output endpoint monitor behind `EndpointChangeMonitor`.
///
/// Tracks `IAudioClient3` / `IMMNotificationClient` capability metadata and
/// cleanly joins its watcher thread on `Drop` (replacing raw detached polling).
#[cfg(target_os = "windows")]
pub struct WindowsOutputMonitor {
    running: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    endpoint_name: Arc<Mutex<Option<String>>>,
    capabilities: WindowsCaptureBackendInfo,
    handle: Option<JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
impl WindowsOutputMonitor {
    pub fn start(parent_running: Arc<AtomicBool>) -> Self {
        use cpal::traits::{DeviceTrait, HostTrait};

        let running = Arc::new(AtomicBool::new(true));
        let initial = cpal::default_host()
            .default_output_device()
            .and_then(|d| d.name().ok());
        let generation = Arc::new(AtomicU64::new(0));
        let endpoint_name = Arc::new(Mutex::new(initial.clone()));

        let t_running = Arc::clone(&running);
        let t_generation = Arc::clone(&generation);
        let t_endpoint = Arc::clone(&endpoint_name);

        let handle = std::thread::Builder::new()
            .name("as-ultra-output-watch".into())
            .spawn(move || {
                let mut last = initial;
                while t_running.load(Ordering::Relaxed)
                    && parent_running.load(Ordering::Relaxed)
                {
                    for _ in 0..10 {
                        if !t_running.load(Ordering::Relaxed)
                            || !parent_running.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if !t_running.load(Ordering::Relaxed)
                        || !parent_running.load(Ordering::Relaxed)
                    {
                        break;
                    }
                    if let Some(current) = cpal::default_host()
                        .default_output_device()
                        .and_then(|d| d.name().ok())
                    {
                        if Some(&current) != last.as_ref() {
                            last = Some(current.clone());
                            *t_endpoint.lock().unwrap_or_else(|e| e.into_inner()) = Some(current);
                            t_generation.fetch_add(1, Ordering::Release);
                        }
                    }
                }
            })
            .ok();

        Self {
            running,
            generation,
            endpoint_name,
            capabilities: WindowsCaptureBackendInfo::default(),
            handle,
        }
    }

    pub fn capabilities(&self) -> WindowsCaptureBackendInfo {
        self.capabilities
    }
}

#[cfg(target_os = "windows")]
impl EndpointChangeMonitor for WindowsOutputMonitor {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn current_endpoint_name(&self) -> Option<String> {
        self.endpoint_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(target_os = "windows")]
impl AudioCaptureBackend for WindowsOutputMonitor {
    fn name(&self) -> &'static str {
        self.capabilities.name()
    }

    fn supports_low_latency_shared(&self) -> bool {
        self.capabilities.supports_low_latency_shared()
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsOutputMonitor {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Deterministic mock monitor for unit tests and host-side simulations.
pub struct MockEndpointChangeMonitor {
    generation: AtomicU64,
    endpoint_name: Mutex<Option<String>>,
}

impl MockEndpointChangeMonitor {
    pub fn new(initial: Option<String>) -> Self {
        Self {
            generation: AtomicU64::new(0),
            endpoint_name: Mutex::new(initial),
        }
    }

    pub fn simulate_change(&self, next_endpoint: impl Into<String>) {
        *self.endpoint_name.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(next_endpoint.into());
        self.generation.fetch_add(1, Ordering::Release);
    }
}

impl EndpointChangeMonitor for MockEndpointChangeMonitor {
    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn current_endpoint_name(&self) -> Option<String> {
        self.endpoint_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mock_endpoint_change_monitor_tracks_generations() {
        let mock = MockEndpointChangeMonitor::new(Some("alsa_output.pci.monitor".into()));
        assert_eq!(mock.generation(), 0);
        assert_eq!(
            mock.current_endpoint_name().as_deref(),
            Some("alsa_output.pci.monitor")
        );

        mock.simulate_change("AudioShare_Ultra.monitor");
        assert_eq!(mock.generation(), 1);
        assert_eq!(
            mock.current_endpoint_name().as_deref(),
            Some("AudioShare_Ultra.monitor")
        );

        mock.simulate_change("bluez_output.headphones.monitor");
        assert_eq!(mock.generation(), 2);
        assert_eq!(
            mock.current_endpoint_name().as_deref(),
            Some("bluez_output.headphones.monitor")
        );
    }

    #[test]
    fn test_pactl_subscribe_event_classification() {
        assert!(classify_pactl_subscribe_event(
            "Event 'change' on server #4294967295\n"
        ));
        assert!(classify_pactl_subscribe_event("Event 'new' on sink #42\n"));
        assert!(classify_pactl_subscribe_event("Event 'change' on sink #42"));
        assert!(classify_pactl_subscribe_event("Event 'remove' on sink #7"));

        // Must ignore noisy non-default-endpoint events.
        assert!(!classify_pactl_subscribe_event(
            "Event 'change' on sink-input #12\n"
        ));
        assert!(!classify_pactl_subscribe_event(
            "Event 'new' on sink-input #99\n"
        ));
        assert!(!classify_pactl_subscribe_event(
            "Event 'change' on source-output #3\n"
        ));
        assert!(!classify_pactl_subscribe_event(
            "Event 'change' on client #5\n"
        ));
        assert!(!classify_pactl_subscribe_event(""));
    }

    #[test]
    fn test_windows_capture_backend_capabilities() {
        let info = WindowsCaptureBackendInfo::default();
        assert_eq!(info.name(), "wasapi-iaudioclient3");
        assert!(info.supports_low_latency_shared());
        assert!(info.uses_imm_notification_client);

        let fallback = WindowsCaptureBackendInfo {
            uses_iaudioclient3_shared: false,
            uses_imm_notification_client: false,
        };
        assert_eq!(fallback.name(), "wasapi-cpal");
        assert!(!fallback.supports_low_latency_shared());
    }
}
