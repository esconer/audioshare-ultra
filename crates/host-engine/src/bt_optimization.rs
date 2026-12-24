//! Bluetooth Coexistence & Automatic Video Lip-Sync / Remote Media Keys.

#[cfg(target_os = "linux")]
use std::process::Command;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::sync::Mutex;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::time::{Duration, Instant};

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteMediaCommand {
    None = 0,
    PlayPause = 1,
    NextTrack = 2,
    PrevTrack = 3,
}

impl RemoteMediaCommand {
    pub fn from_u8(val: u8) -> Self {
        match val {
            1 => Self::PlayPause,
            2 => Self::NextTrack,
            3 => Self::PrevTrack,
            _ => Self::None,
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LinuxSinkInfo {
    /// Numeric PipeWire node ID (`object.id`), required by `pw-cli s <id> ProcessLatency`.
    node_id: Option<String>,
    /// PulseAudio/PipeWire card index (`Card: N`), required by `pactl set-port-latency-offset`.
    card_idx: Option<String>,
    active_port: Option<String>,
}

/// Parse `object.id`, `Card:`, and `Active Port:` for `target_sink` from
/// `pactl list sinks`. Never overwrite `Card:` with kernel `alsa.card = "..."`
/// because `pactl set-port-latency-offset` expects the Pulse/PipeWire card ID.
#[cfg(target_os = "linux")]
fn parse_sink_info(text: &str, target_sink: &str) -> Option<LinuxSinkInfo> {
    let mut in_target = false;
    let mut info = LinuxSinkInfo::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Sink #") {
            if in_target {
                break;
            }
            info = LinuxSinkInfo::default();
        } else if let Some(name) = trimmed.strip_prefix("Name: ") {
            in_target = name.trim() == target_sink;
        } else if in_target {
            if let Some(id) = trimmed.strip_prefix("object.id = \"") {
                let id = id.trim_end_matches('"').trim();
                if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                    info.node_id = Some(id.to_string());
                }
            } else if let Some(card) = trimmed.strip_prefix("Card: ") {
                info.card_idx = Some(card.trim().to_string());
            } else if let Some(port) = trimmed.strip_prefix("Active Port: ") {
                info.active_port = Some(port.trim().to_string());
            }
        }
    }
    if in_target
        && (info.node_id.is_some() || (info.card_idx.is_some() && info.active_port.is_some()))
    {
        Some(info)
    } else {
        None
    }
}

#[cfg(all(target_os = "linux", test))]
fn parse_default_sink_card_and_port(text: &str, default_sink: &str) -> Option<(String, String)> {
    let info = parse_sink_info(text, default_sink)?;
    Some((info.card_idx?, info.active_port?))
}

#[cfg(target_os = "linux")]
const DEFAULT_LIPSYNC_CMD_TIMEOUT: Duration = Duration::from_millis(1_000);
#[cfg(target_os = "linux")]
const MAX_LIPSYNC_SINKS_STDOUT_BYTES: usize = 256 * 1024;

#[cfg(target_os = "linux")]
fn resolve_linux_lipsync_targets() -> Vec<LinuxSinkInfo> {
    let Some(text) = run_linux_command_bounded_with_opts(
        "pactl",
        &["list", "sinks"],
        DEFAULT_LIPSYNC_CMD_TIMEOUT,
        MAX_LIPSYNC_SINKS_STDOUT_BYTES,
        true,
    ) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    if let Some(virt) = parse_sink_info(&text, "AudioShare_Ultra") {
        targets.push(virt);
    }
    if let Some(def) = run_linux_command_bounded_with_opts(
        "pactl",
        &["get-default-sink"],
        DEFAULT_LIPSYNC_CMD_TIMEOUT,
        16 * 1024,
        true,
    ) {
        let default_sink = def.trim().to_string();
        if !default_sink.is_empty() && default_sink != "AudioShare_Ultra" {
            if let Some(info) = parse_sink_info(&text, &default_sink) {
                targets.push(info);
            }
        }
    }
    targets
}

/// Coalescing latest-wins lip-sync request slot. Storing the desired offset in
/// an atomic slot with a separate `pending` flag ensures a full worker channel
/// never drops the newest offset (such as a `0 ms` disconnect reset) and never
/// cancels earlier queued work by clobbering the desired value to `u16::MAX`.
#[cfg(target_os = "linux")]
struct LipsyncCoalescer {
    // Bit 16: pending flag. Low 16 bits: latest requested delay in ms (u16::MAX = unset).
    // Packing both into a single AtomicU32 makes request(), record_sync(), and take_pending()
    // strictly linearizable with zero tearing window between value and pending flag.
    state: AtomicU32,
}

#[cfg(target_os = "linux")]
impl LipsyncCoalescer {
    const PENDING_BIT: u32 = 1 << 16;
    const DELAY_MASK: u32 = 0xFFFF;

    const fn new() -> Self {
        Self {
            state: AtomicU32::new(u16::MAX as u32),
        }
    }

    fn request(&self, bt_delay_ms: u16) -> bool {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if (cur & Self::DELAY_MASK) as u16 == bt_delay_ms {
                return false;
            }
            let next = Self::PENDING_BIT | (bt_delay_ms as u32);
            match self.state.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => cur = actual,
            }
        }
    }

    fn record_sync(&self, bt_delay_ms: u16) {
        self.state.store(bt_delay_ms as u32, Ordering::Release);
    }

    fn take_pending(&self) -> Option<u16> {
        let prev = self.state.fetch_and(!Self::PENDING_BIT, Ordering::AcqRel);
        if (prev & Self::PENDING_BIT) != 0 {
            let val = (prev & Self::DELAY_MASK) as u16;
            if val != u16::MAX {
                return Some(val);
            }
        }
        None
    }

    fn latest(&self) -> u16 {
        (self.state.load(Ordering::Acquire) & Self::DELAY_MASK) as u16
    }
}

#[cfg(target_os = "linux")]
static LIPSYNC_STATE: LipsyncCoalescer = LipsyncCoalescer::new();
#[cfg(target_os = "linux")]
static LIPSYNC_APPLY_LOCK: Mutex<()> = Mutex::new(());
#[cfg(target_os = "linux")]
static LIPSYNC_APPLIED_TARGETS: std::sync::OnceLock<Mutex<Vec<LinuxSinkInfo>>> =
    std::sync::OnceLock::new();

/// Minimum spacing between remote media key dispatches. Called from the
/// host's hard real-time TX loop; rate-limits bursts from replayed/noisy LAN peers.
#[cfg(any(target_os = "linux", target_os = "windows"))]
const MEDIA_CMD_MIN_INTERVAL: Duration = Duration::from_millis(150);
#[cfg(any(target_os = "linux", target_os = "windows"))]
static LAST_MEDIA_CMD: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn media_command_due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|prev| now.saturating_duration_since(prev) >= MEDIA_CMD_MIN_INTERVAL)
}

#[cfg(target_os = "linux")]
const MAX_LIPSYNC_HISTORY_TARGETS: usize = 16;

#[cfg(target_os = "linux")]
fn lipsync_reset_cleared(
    pw_ok: Option<bool>,
    pa_ok: Option<bool>,
    still_present: bool,
) -> bool {
    if !still_present {
        return true;
    }
    matches!((pw_ok, pa_ok), (Some(true), _) | (_, Some(true)) | (None, None))
}

#[cfg(target_os = "linux")]
fn push_lipsync_target_capped<T: Clone + PartialEq>(history: &mut Vec<T>, target: &T) {
    if history.contains(target) {
        return;
    }
    if history.len() >= MAX_LIPSYNC_HISTORY_TARGETS {
        history.remove(0);
    }
    history.push(target.clone());
}

#[cfg(target_os = "linux")]
fn retain_failed_lipsync_targets<T: Clone + PartialEq>(
    history: &mut Vec<T>,
    reset_results: &[(T, bool)],
) {
    for (target, succeeded) in reset_results {
        if *succeeded {
            history.retain(|h| h != target);
        } else {
            push_lipsync_target_capped(history, target);
        }
    }
}

/// Apply the offset synchronously. Used by both the async normal path and the
/// exit-time synchronous reset (which must finish before the process dies).
#[cfg(target_os = "linux")]
fn apply_linux_lipsync_now(bt_delay_ms: u16) {
    let _guard = LIPSYNC_APPLY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if LIPSYNC_STATE.latest() != bt_delay_ms {
        return;
    }
    let offset_us = (bt_delay_ms as u64) * 1_000;
    let offset_ns = offset_us * 1_000;
    let live_targets = resolve_linux_lipsync_targets();
    let mut targets = live_targets.clone();
    let history = LIPSYNC_APPLIED_TARGETS.get_or_init(|| Mutex::new(Vec::new()));
    if bt_delay_ms == 0 {
        // Reset any sink we previously offset even if the default sink changed,
        // without draining live sinks until at least one backend reset succeeds.
        for old in history.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if !targets.contains(old) {
                targets.push(old.clone());
            }
        }
    } else {
        let mut hist = history.lock().unwrap_or_else(|e| e.into_inner());
        for t in &targets {
            push_lipsync_target_capped(&mut hist, t);
        }
    }
    let prop = format!("{{ ns = {} }}", offset_ns);
    let us_str = offset_us.to_string();
    let mut reset_results = Vec::new();
    for sink in &targets {
        // Apply EITHER native PipeWire node ProcessLatency OR PulseAudio port
        // offset — never both sequentially, because PipeWire-Pulse exposes both
        // `object.id` and `Card`/`Active Port`, and applying both stacks them
        // into a 2x video lip-sync offset. On reset (`bt_delay_ms == 0`), clear
        // both defensively to recover from any prior session.
        let mut pw_applied = false;
        let mut pw_ok: Option<bool> = None;
        if let Some(ref node_id) = sink.node_id {
            let ok = run_linux_command_bounded_with_opts(
                "pw-cli",
                &["s", node_id, "ProcessLatency", &prop],
                DEFAULT_LIPSYNC_CMD_TIMEOUT,
                16 * 1024,
                false,
            )
            .is_some();
            pw_applied = ok;
            pw_ok = Some(ok);
        }
        let mut pa_ok: Option<bool> = None;
        if !pw_applied || bt_delay_ms == 0 {
            if let (Some(ref card), Some(ref port)) = (&sink.card_idx, &sink.active_port) {
                let ok = run_linux_command_bounded_with_opts(
                    "pactl",
                    &["set-port-latency-offset", card, port, &us_str],
                    DEFAULT_LIPSYNC_CMD_TIMEOUT,
                    16 * 1024,
                    true,
                )
                .is_some();
                pa_ok = Some(ok);
            }
        }
        if bt_delay_ms == 0 {
            let still_present = live_targets.contains(sink);
            let succeeded = lipsync_reset_cleared(pw_ok, pa_ok, still_present);
            reset_results.push((sink.clone(), succeeded));
        }
    }
    if bt_delay_ms == 0 {
        let mut hist = history.lock().unwrap_or_else(|e| e.into_inner());
        retain_failed_lipsync_targets(&mut hist, &reset_results);
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BtWorkerJob {
    RemoteMedia(RemoteMediaCommand),
    #[cfg(target_os = "linux")]
    VideoLipsyncPoll,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn bt_worker_tx() -> &'static std::sync::mpsc::SyncSender<BtWorkerJob> {
    static WORKER_TX: std::sync::OnceLock<std::sync::mpsc::SyncSender<BtWorkerJob>> =
        std::sync::OnceLock::new();
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<BtWorkerJob>(4);
        let _ = std::thread::Builder::new()
            .name("as-ultra-bt-worker".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    match job {
                        BtWorkerJob::RemoteMedia(cmd) => dispatch_remote_media_command_now(cmd),
                        #[cfg(target_os = "linux")]
                        BtWorkerJob::VideoLipsyncPoll => {}
                    }
                    #[cfg(target_os = "linux")]
                    while let Some(ms) = LIPSYNC_STATE.take_pending() {
                        apply_linux_lipsync_now(ms);
                    }
                }
            });
        tx
    })
}

/// Automatically informs Linux PipeWire/PulseAudio of the phone's downstream
/// Bluetooth earbud delay so web browsers and video players delay video to match.
pub fn apply_automatic_video_lipsync_offset_ms(bt_delay_ms: u16) {
    #[cfg(target_os = "linux")]
    {
        // Coalesce repeated requests for the same delay. If the bounded channel
        // is already full, `LIPSYNC_STATE` retains the newest offset and
        // `pending == true`, so the worker will drain it after its active job.
        if LIPSYNC_STATE.request(bt_delay_ms) {
            let _ = bt_worker_tx().try_send(BtWorkerJob::VideoLipsyncPoll);
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = bt_delay_ms;
    }
}

/// Synchronously reset any applied PipeWire/PulseAudio latency offset to 0 ms.
/// Call during process shutdown so the OS cannot kill a detached reset thread.
pub fn reset_video_lipsync_offset_blocking() {
    #[cfg(target_os = "linux")]
    {
        LIPSYNC_STATE.record_sync(0);
        apply_linux_lipsync_now(0);
    }
}

/// Tracks session lip-sync updates so host shutdown always runs a synchronous
/// `0 ms` reset if any non-zero offset was ever applied during the session,
/// even if an asynchronous `0 ms` reset was already dispatched and still in flight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LipsyncSessionTracker {
    last_applied: u16,
    ever_applied: bool,
}

impl LipsyncSessionTracker {
    pub const fn new() -> Self {
        Self {
            last_applied: 0,
            ever_applied: false,
        }
    }

    pub fn should_apply(&mut self, lipsync_ms: u16) -> bool {
        if lipsync_ms != self.last_applied
            && (lipsync_ms == 0
                || self.last_applied == 0
                || lipsync_ms.abs_diff(self.last_applied) >= 10)
        {
            self.last_applied = lipsync_ms;
            if lipsync_ms != 0 {
                self.ever_applied = true;
            }
            true
        } else {
            false
        }
    }

    pub fn needs_shutdown_reset(&self) -> bool {
        self.ever_applied
    }

    pub fn last_applied_ms(&self) -> u16 {
        self.last_applied
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MprisPlaybackStatus {
    Playing,
    Paused,
    Stopped,
    Unknown,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct MprisPlayerCandidate {
    bus_name: String,
    status: MprisPlaybackStatus,
    can_control: bool,
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DbusMprisBackend {
    Gdbus,
    DbusSend,
}

/// Extract `org.mpris.MediaPlayer2.*` D-Bus bus names from either `gdbus` or
/// `dbus-send` `ListNames` output.
#[cfg(target_os = "linux")]
fn parse_mpris_bus_names(output: &str) -> Vec<String> {
    const PREFIX: &str = "org.mpris.MediaPlayer2.";
    let mut names = Vec::new();
    for segment in output.split(['\'', '"']) {
        if segment.starts_with(PREFIX)
            && segment.len() > PREFIX.len()
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && !names.iter().any(|existing| existing == segment)
        {
            names.push(segment.to_string());
        }
    }
    names
}

/// Parse MPRIS2 `PlaybackStatus` from `gdbus` (`(<'Playing'>,)`) or `dbus-send`
/// (`variant string "Playing"`) output.
#[cfg(target_os = "linux")]
fn parse_mpris_playback_status(output: &str) -> MprisPlaybackStatus {
    if output.contains("'Playing'") || output.contains("\"Playing\"") {
        MprisPlaybackStatus::Playing
    } else if output.contains("'Paused'") || output.contains("\"Paused\"") {
        MprisPlaybackStatus::Paused
    } else if output.contains("'Stopped'") || output.contains("\"Stopped\"") {
        MprisPlaybackStatus::Stopped
    } else {
        MprisPlaybackStatus::Unknown
    }
}

/// Parse MPRIS2 `CanControl` boolean from `gdbus` (`(<true>,)`) or `dbus-send`
/// (`variant boolean true`) output.
#[cfg(target_os = "linux")]
fn parse_mpris_can_control(output: &str) -> bool {
    output.contains("<true>")
        || output
            .lines()
            .any(|line| line.trim().ends_with("boolean true"))
}

/// Choose the best controllable MPRIS2 player:
/// `"Playing"` > `"Paused"` > any other player with `CanControl == true`.
/// Players with `CanControl == false` are skipped.
#[cfg(target_os = "linux")]
fn select_best_mpris_player(candidates: &[MprisPlayerCandidate]) -> Option<&str> {
    candidates
        .iter()
        .filter(|c| c.can_control)
        .min_by_key(|c| match c.status {
            MprisPlaybackStatus::Playing => 0u8,
            MprisPlaybackStatus::Paused => 1u8,
            MprisPlaybackStatus::Stopped | MprisPlaybackStatus::Unknown => 2u8,
        })
        .map(|c| c.bus_name.as_str())
}

#[cfg(target_os = "linux")]
const DEFAULT_MPRIS_CONTROL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

#[cfg(target_os = "linux")]
fn run_linux_command_bounded(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Option<String> {
    run_linux_command_bounded_with_opts(program, args, timeout, 16 * 1024, false)
}

#[cfg(target_os = "linux")]
fn run_linux_command_bounded_with_opts(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
    max_stdout_bytes: usize,
    c_locale: bool,
) -> Option<String> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut cmd = Command::new(program);
    if c_locale {
        cmd.env("LC_ALL", "C").env("LANG", "C");
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    unsafe {
        let fd = stdout.as_raw_fd();
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 1024];
    let mut drain = |stdout: &mut std::process::ChildStdout, buf: &mut Vec<u8>| {
        loop {
            if Instant::now() >= deadline {
                break;
            }
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if buf.len() < max_stdout_bytes {
                        let keep = n.min(max_stdout_bytes - buf.len());
                        buf.extend_from_slice(&chunk[..keep]);
                    }
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
    };
    loop {
        drain(&mut stdout, &mut buf);
        match child.try_wait() {
            Ok(Some(status)) => {
                drain(&mut stdout, &mut buf);
                return status
                    .success()
                    .then(|| String::from_utf8_lossy(&buf).into_owned());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn run_dbus_call(
    backend: DbusMprisBackend,
    dest: &str,
    path: &str,
    method: &str,
    gdbus_extra: &[&str],
    dbus_send_extra: &[&str],
) -> Option<String> {
    match backend {
        DbusMprisBackend::Gdbus => {
            let mut args = vec!["call", "--session", "--dest", dest, "--object-path", path, "--method", method];
            args.extend_from_slice(gdbus_extra);
            run_linux_command_bounded("gdbus", &args, DEFAULT_MPRIS_CONTROL_TIMEOUT)
        }
        DbusMprisBackend::DbusSend => {
            let dest_arg = format!("--dest={dest}");
            let mut args = vec!["--session", dest_arg.as_str(), "--type=method_call", "--print-reply", path, method];
            args.extend_from_slice(dbus_send_extra);
            run_linux_command_bounded("dbus-send", &args, DEFAULT_MPRIS_CONTROL_TIMEOUT)
        }
    }
}

#[cfg(target_os = "linux")]
fn run_dbus_list_names(backend: DbusMprisBackend) -> Option<String> {
    run_dbus_call(
        backend,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus.ListNames",
        &[],
        &[],
    )
}

#[cfg(target_os = "linux")]
fn query_mpris_property(backend: DbusMprisBackend, bus_name: &str, property: &str) -> Option<String> {
    let prop_arg = format!("string:{property}");
    run_dbus_call(
        backend,
        bus_name,
        "/org/mpris/MediaPlayer2",
        "org.freedesktop.DBus.Properties.Get",
        &["org.mpris.MediaPlayer2.Player", property],
        &["string:org.mpris.MediaPlayer2.Player", &prop_arg],
    )
}

#[cfg(target_os = "linux")]
fn invoke_mpris_method(backend: DbusMprisBackend, bus_name: &str, method: &str) -> bool {
    let member = format!("org.mpris.MediaPlayer2.Player.{method}");
    run_dbus_call(backend, bus_name, "/org/mpris/MediaPlayer2", &member, &[], &[]).is_some()
}

/// Probe MPRIS2 player properties with short-circuiting:
/// 1. Check `CanControl` first and skip `PlaybackStatus` for uncontrollable players.
/// 2. Break immediately on the first `CanControl && Playing` player, since
///    `select_best_mpris_player` always prefers the first `Playing` controllable
///    player (matching `Iterator::min_by_key` tie-breaking).
#[cfg(target_os = "linux")]
fn probe_mpris_candidates(
    names: Vec<String>,
    mut query_prop: impl FnMut(&str, &str) -> Option<String>,
) -> Vec<MprisPlayerCandidate> {
    let mut candidates = Vec::with_capacity(names.len());
    for bus_name in names {
        let can_control = query_prop(&bus_name, "CanControl")
            .map(|s| parse_mpris_can_control(&s))
            .unwrap_or(false);
        if !can_control {
            continue;
        }
        let status = query_prop(&bus_name, "PlaybackStatus")
            .map(|s| parse_mpris_playback_status(&s))
            .unwrap_or(MprisPlaybackStatus::Unknown);
        let is_playing = status == MprisPlaybackStatus::Playing;
        candidates.push(MprisPlayerCandidate {
            bus_name,
            status,
            can_control,
        });
        if is_playing {
            break;
        }
    }
    candidates
}

#[cfg(target_os = "linux")]
fn dispatch_mpris_via_backend(backend: DbusMprisBackend, method: &str) -> Result<bool, ()> {
    let Some(list_out) = run_dbus_list_names(backend) else {
        return Err(());
    };
    let names = parse_mpris_bus_names(&list_out);
    if names.is_empty() {
        return Ok(false);
    }
    let candidates = probe_mpris_candidates(names, |bus_name, prop| {
        query_mpris_property(backend, bus_name, prop)
    });
    let Some(target) = select_best_mpris_player(&candidates) else {
        return Ok(false);
    };
    Ok(invoke_mpris_method(backend, target, method))
}

#[cfg(target_os = "linux")]
fn dispatch_mpris_dbus(method: &str) -> bool {
    match dispatch_mpris_via_backend(DbusMprisBackend::Gdbus, method) {
        Ok(dispatched) => dispatched,
        Err(()) => dispatch_mpris_via_backend(DbusMprisBackend::DbusSend, method).unwrap_or(false),
    }
}

#[cfg(target_os = "linux")]
fn dispatch_remote_media_command_now(cmd: RemoteMediaCommand) {
    let (action, mpris_method, xdotool_key) = match cmd {
        RemoteMediaCommand::PlayPause => ("play-pause", "PlayPause", "XF86AudioPlay"),
        RemoteMediaCommand::NextTrack => ("next", "Next", "XF86AudioNext"),
        RemoteMediaCommand::PrevTrack => ("previous", "Previous", "XF86AudioPrev"),
        RemoteMediaCommand::None => return,
    };
    // 1. Try playerctl first if installed (bounded timeout so D-Bus stalls never hang).
    let playerctl_ok =
        run_linux_command_bounded("playerctl", &[action], DEFAULT_MPRIS_CONTROL_TIMEOUT).is_some();
    if playerctl_ok {
        return;
    }
    // 2. Pure gdbus / dbus-send MPRIS2 dispatcher (works on Wayland
    // without playerctl or xdotool).
    if dispatch_mpris_dbus(mpris_method) {
        return;
    }
    // 3. Restrict xdotool fallback to X11 sessions only (bounded timeout).
    let xdotool_ok = if std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland") {
        run_linux_command_bounded("xdotool", &["key", xdotool_key], DEFAULT_MPRIS_CONTROL_TIMEOUT)
            .is_some()
    } else {
        false
    };
    if !xdotool_ok {
        audioshare_protocol::diagnostics::warn(
            "bt-media",
            format!(
                "remote media command {:?} failed across all backends",
                cmd
            ),
        );
    }
}

#[cfg(target_os = "windows")]
fn dispatch_remote_media_command_now(cmd: RemoteMediaCommand) {
    const VK_MEDIA_NEXT_TRACK: u8 = 0xB0;
    const VK_MEDIA_PREV_TRACK: u8 = 0xB1;
    const VK_MEDIA_PLAY_PAUSE: u8 = 0xB3;
    const KEYEVENTF_KEYUP: u32 = 0x0002;

    let vk = match cmd {
        RemoteMediaCommand::PlayPause => VK_MEDIA_PLAY_PAUSE,
        RemoteMediaCommand::NextTrack => VK_MEDIA_NEXT_TRACK,
        RemoteMediaCommand::PrevTrack => VK_MEDIA_PREV_TRACK,
        RemoteMediaCommand::None => return,
    };
    unsafe {
        #[link(name = "user32")]
        extern "system" {
            fn keybd_event(b_vk: u8, b_scan: u8, dw_flags: u32, dw_extra_info: usize);
        }
        keybd_event(vk, 0, 0, 0);
        keybd_event(vk, 0, KEYEVENTF_KEYUP, 0);
    }
}

/// Executes Play/Pause/Next/Prev on the PC when the user taps their Bluetooth earbuds on the phone
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows")),
    allow(clippy::needless_return)
)]
pub fn execute_remote_media_command(cmd: RemoteMediaCommand) {
    if cmd == RemoteMediaCommand::None {
        return;
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        // Rate-limit BEFORE enqueuing: the feedback packet carrying a media
        // command can be replayed hundreds of times per second by a
        // misbehaving LAN peer.
        {
            let mut last = LAST_MEDIA_CMD.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if !media_command_due(*last, now) {
                return;
            }
            *last = Some(now);
        }
        // This function is called from the host's hard real-time TX loop.
        // Dispatch to the persistent background worker via non-blocking
        // `try_send` so D-Bus/MPRIS/Win32 calls and thread creation never
        // stall audio TX.
        let _ = bt_worker_tx().try_send(BtWorkerJob::RemoteMedia(cmd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn test_sink_card_parser_accepts_bluez_card_line() {
        let listing = "\
Sink #0
\tState: SUSPENDED
\tName: alsa_output.pci-0000_00_1f.3.analog-stereo
\tCard: 0
\tActive Port: analog-output-lineout

Sink #1
\tState: RUNNING
\tName: bluez_sink.AA_BB_CC_DD_EE_FF.a2dp_sink
\tCard: 3
\tActive Port: a2dp-sink
";
        // BlueZ has no `alsa.card` property; `Card:` is the only card id.
        assert_eq!(
            parse_default_sink_card_and_port(listing, "bluez_sink.AA_BB_CC_DD_EE_FF.a2dp_sink"),
            Some(("3".to_string(), "a2dp-sink".to_string()))
        );
        assert_eq!(
            parse_default_sink_card_and_port(listing, "alsa_output.pci-0000_00_1f.3.analog-stereo"),
            Some(("0".to_string(), "analog-output-lineout".to_string()))
        );
        assert_eq!(parse_default_sink_card_and_port(listing, "missing"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_sink_card_parser_prefers_pulse_card_index_and_reads_node_id() {
        let listing = "\
Sink #2
\tName: alsa_output.usb-Corsair
\tCard: 4
\tobject.id = \"56\"
\talsa.card = \"7\"
\tActive Port: analog-output
";
        let info = parse_sink_info(listing, "alsa_output.usb-Corsair").unwrap();
        assert_eq!(info.node_id.as_deref(), Some("56"));
        assert_eq!(
            parse_default_sink_card_and_port(listing, "alsa_output.usb-Corsair"),
            Some(("4".to_string(), "analog-output".to_string()))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w2_h5_3_parse_sink_info_ignores_alsa_card_when_pulse_card_absent() {
        let listing = "\
Sink #9
\tName: alsa_output.pci-0000_00_1f.3
\talsa.card = \"7\"
\tActive Port: analog-output-speaker
";
        assert_eq!(parse_sink_info(listing, "alsa_output.pci-0000_00_1f.3"), None);
        assert_eq!(
            parse_default_sink_card_and_port(listing, "alsa_output.pci-0000_00_1f.3"),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w2_h5_2_bounded_lipsync_command_enforces_timeout_locale_and_stdout_cap() {
        let started = Instant::now();
        let hung = run_linux_command_bounded_with_opts(
            "sleep",
            &["5"],
            Duration::from_millis(80),
            16 * 1024,
            true,
        );
        assert!(hung.is_none(), "hung subprocess must be killed on timeout");
        assert!(
            started.elapsed() < Duration::from_millis(1_000),
            "bounded helper must not wait for full sleep duration"
        );

        let locale_out = run_linux_command_bounded_with_opts(
            "sh",
            &["-c", "printf %s \"$LC_ALL:$LANG\""],
            Duration::from_millis(500),
            16 * 1024,
            true,
        )
        .expect("sh must succeed");
        assert_eq!(locale_out, "C:C");

        let large_out = run_linux_command_bounded_with_opts(
            "sh",
            &["-c", "head -c 24576 /dev/zero | tr \"\\0\" \"a\""],
            Duration::from_millis(500),
            MAX_LIPSYNC_SINKS_STDOUT_BYTES,
            false,
        )
        .expect("large stdout must succeed");
        assert_eq!(large_out.len(), 24_576);
    }

    #[test]
    fn test_remote_media_command() {
        assert_eq!(
            RemoteMediaCommand::from_u8(1),
            RemoteMediaCommand::PlayPause
        );
        assert_eq!(
            RemoteMediaCommand::from_u8(2),
            RemoteMediaCommand::NextTrack
        );
        assert_eq!(
            RemoteMediaCommand::from_u8(3),
            RemoteMediaCommand::PrevTrack
        );
        assert_eq!(RemoteMediaCommand::from_u8(0), RemoteMediaCommand::None);
        execute_remote_media_command(RemoteMediaCommand::None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_remote_media_command_throttle_window() {
        let t = Instant::now();
        assert!(media_command_due(None, t));
        assert!(!media_command_due(Some(t), t + Duration::from_millis(149)));
        assert!(media_command_due(Some(t), t + Duration::from_millis(150)));
        assert!(media_command_due(
            Some(t),
            t + Duration::from_millis(1_000)
        ));
    }

    #[test]
    fn test_apply_automatic_video_lipsync_offset_ms_runs_without_panic() {
        apply_automatic_video_lipsync_offset_ms(0);
        apply_automatic_video_lipsync_offset_ms(145);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_synchronous_lipsync_reset_runs_without_panic() {
        // The exit path must complete synchronously (no detached thread
        // killed by process exit). Do not assert on the shared static: the
        // parallel apply-offset test writes the same global concurrently.
        reset_video_lipsync_offset_blocking();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_parse_mpris_bus_names_gdbus_and_dbus_send() {
        let gdbus_out = "(['org.freedesktop.DBus', ':1.42', 'org.mpris.MediaPlayer2.brave.instance7559', 'org.mpris.MediaPlayer2.vlc', 'org.mpris.MediaPlayer2.vlc'],)\n";
        assert_eq!(
            parse_mpris_bus_names(gdbus_out),
            vec![
                "org.mpris.MediaPlayer2.brave.instance7559".to_string(),
                "org.mpris.MediaPlayer2.vlc".to_string(),
            ]
        );

        let dbus_send_out = "\
method return time=1795773705.870623 sender=org.freedesktop.DBus
   array [
      string \"org.freedesktop.DBus\"
      string \"org.mpris.MediaPlayer2.spotify\"
      string \"org.mpris.MediaPlayer2.firefox.instance_1_2\"
   ]
";
        assert_eq!(
            parse_mpris_bus_names(dbus_send_out),
            vec![
                "org.mpris.MediaPlayer2.spotify".to_string(),
                "org.mpris.MediaPlayer2.firefox.instance_1_2".to_string(),
            ]
        );

        assert!(parse_mpris_bus_names("(['org.freedesktop.DBus'],)\n").is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_parse_mpris_properties_gdbus_and_dbus_send() {
        assert_eq!(
            parse_mpris_playback_status("(<'Playing'>,)"),
            MprisPlaybackStatus::Playing
        );
        assert_eq!(
            parse_mpris_playback_status("   variant       string \"Paused\""),
            MprisPlaybackStatus::Paused
        );
        assert_eq!(
            parse_mpris_playback_status("(<'Stopped'>,)"),
            MprisPlaybackStatus::Stopped
        );
        assert_eq!(
            parse_mpris_playback_status(""),
            MprisPlaybackStatus::Unknown
        );

        assert!(parse_mpris_can_control("(<true>,)"));
        assert!(!parse_mpris_can_control("(<false>,)"));
        assert!(parse_mpris_can_control("   variant       boolean true"));
        assert!(!parse_mpris_can_control("   variant       boolean false"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_select_best_mpris_player_prefers_playing_then_paused_then_can_control() {
        // Playing > Paused > Stopped (all CanControl=true).
        let candidates = vec![
            MprisPlayerCandidate {
                bus_name: "org.mpris.MediaPlayer2.stopped".into(),
                status: MprisPlaybackStatus::Stopped,
                can_control: true,
            },
            MprisPlayerCandidate {
                bus_name: "org.mpris.MediaPlayer2.paused".into(),
                status: MprisPlaybackStatus::Paused,
                can_control: true,
            },
            MprisPlayerCandidate {
                bus_name: "org.mpris.MediaPlayer2.playing".into(),
                status: MprisPlaybackStatus::Playing,
                can_control: true,
            },
        ];
        assert_eq!(
            select_best_mpris_player(&candidates),
            Some("org.mpris.MediaPlayer2.playing")
        );

        // Without Playing, Paused beats Stopped/Unknown with CanControl=true.
        assert_eq!(
            select_best_mpris_player(&candidates[..2]),
            Some("org.mpris.MediaPlayer2.paused")
        );

        // Stopped/Unknown with CanControl=true still wins over uncontrollable Playing.
        let mixed = vec![
            MprisPlayerCandidate {
                bus_name: "org.mpris.MediaPlayer2.uncontrollable".into(),
                status: MprisPlaybackStatus::Playing,
                can_control: false,
            },
            MprisPlayerCandidate {
                bus_name: "org.mpris.MediaPlayer2.stopped_ctrl".into(),
                status: MprisPlaybackStatus::Stopped,
                can_control: true,
            },
        ];
        assert_eq!(
            select_best_mpris_player(&mixed),
            Some("org.mpris.MediaPlayer2.stopped_ctrl")
        );

        // No controllable player returns None.
        let none_ctrl = vec![MprisPlayerCandidate {
            bus_name: "org.mpris.MediaPlayer2.uncontrollable".into(),
            status: MprisPlaybackStatus::Playing,
            can_control: false,
        }];
        assert_eq!(select_best_mpris_player(&none_ctrl), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_lipsync_coalescer_preserves_latest_under_full_queue_without_cascading_cancel() {
        let coalescer = LipsyncCoalescer::new();
        let (tx, rx) = std::sync::mpsc::sync_channel::<BtWorkerJob>(4);

        // Simulate 5 rapid updates (exceeding channel capacity 4), ending in a 0 ms disconnect reset.
        let mut full_hits = 0usize;
        for ms in [110u16, 130, 150, 170, 0] {
            if coalescer.request(ms) && tx.try_send(BtWorkerJob::VideoLipsyncPoll).is_err() {
                full_hits += 1;
            }
        }
        assert_eq!(full_hits, 1, "5th update should observe a full 4-slot channel");
        // Latest desired value must remain 0 (never reset to u16::MAX).
        assert_eq!(coalescer.latest(), 0);

        // Drain channel just like the worker loop: the latest 0 ms reset must be applied.
        let mut applied = Vec::new();
        while let Ok(_job) = rx.try_recv() {
            while let Some(ms) = coalescer.take_pending() {
                if coalescer.latest() == ms {
                    applied.push(ms);
                }
            }
        }
        assert_eq!(applied, vec![0]);
        assert_eq!(coalescer.take_pending(), None);

        // Repeated identical requests coalesce to a no-op; a new non-zero value is delivered.
        assert!(!coalescer.request(0));
        assert!(coalescer.request(145));
        assert_eq!(coalescer.take_pending(), Some(145));

        // Synchronous reset clears pending state and records 0 ms as latest.
        assert!(coalescer.request(180));
        coalescer.record_sync(0);
        assert_eq!(coalescer.latest(), 0);
        assert_eq!(coalescer.take_pending(), None);
    }

    #[test]
    fn test_lipsync_session_tracker_hysteresis_and_shutdown_reset() {
        let mut tracker = LipsyncSessionTracker::new();
        assert!(!tracker.needs_shutdown_reset());
        assert_eq!(tracker.last_applied_ms(), 0);
        assert!(!tracker.should_apply(0));

        // First non-zero offset applies immediately and arms shutdown reset.
        assert!(tracker.should_apply(185));
        assert_eq!(tracker.last_applied_ms(), 185);
        assert!(tracker.needs_shutdown_reset());

        // Small jitter (< 10 ms) is suppressed.
        assert!(!tracker.should_apply(190));
        assert!(!tracker.should_apply(176));
        assert_eq!(tracker.last_applied_ms(), 185);

        // Delta >= 10 ms applies.
        assert!(tracker.should_apply(195));
        assert_eq!(tracker.last_applied_ms(), 195);

        // Async 0 ms reset applies, yet shutdown reset stays armed because a
        // non-zero offset was applied during the session.
        assert!(tracker.should_apply(0));
        assert_eq!(tracker.last_applied_ms(), 0);
        assert!(tracker.needs_shutdown_reset());
        assert!(!tracker.should_apply(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_p6_mpris_probe_checks_can_control_first_and_short_circuits_on_playing() {
        let names = vec![
            "org.mpris.MediaPlayer2.uncontrollable".to_string(),
            "org.mpris.MediaPlayer2.paused".to_string(),
            "org.mpris.MediaPlayer2.playing".to_string(),
            "org.mpris.MediaPlayer2.never_probed".to_string(),
        ];
        let mut calls: Vec<(String, String)> = Vec::new();
        let candidates = probe_mpris_candidates(names, |bus, prop| {
            calls.push((bus.to_string(), prop.to_string()));
            match (bus, prop) {
                ("org.mpris.MediaPlayer2.uncontrollable", "CanControl") => Some("(<false>,)".into()),
                ("org.mpris.MediaPlayer2.paused", "CanControl") => Some("(<true>,)".into()),
                ("org.mpris.MediaPlayer2.paused", "PlaybackStatus") => Some("(<'Paused'>,)".into()),
                ("org.mpris.MediaPlayer2.playing", "CanControl") => Some("(<true>,)".into()),
                ("org.mpris.MediaPlayer2.playing", "PlaybackStatus") => Some("(<'Playing'>,)".into()),
                _ => panic!("unexpected D-Bus probe for ({bus}, {prop})"),
            }
        });

        assert_eq!(
            calls,
            vec![
                ("org.mpris.MediaPlayer2.uncontrollable".into(), "CanControl".into()),
                ("org.mpris.MediaPlayer2.paused".into(), "CanControl".into()),
                ("org.mpris.MediaPlayer2.paused".into(), "PlaybackStatus".into()),
                ("org.mpris.MediaPlayer2.playing".into(), "CanControl".into()),
                ("org.mpris.MediaPlayer2.playing".into(), "PlaybackStatus".into()),
            ],
            "must check CanControl first, skip PlaybackStatus on uncontrollable players, and break on first Playing"
        );
        assert_eq!(
            select_best_mpris_player(&candidates),
            Some("org.mpris.MediaPlayer2.playing")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lipsync_target_retention_keeps_failed_resets_and_drops_succeeded() {
        let mut history = vec!["sink_a".to_string(), "sink_b".to_string(), "sink_c".to_string()];
        let results = vec![
            ("sink_a".to_string(), true),
            ("sink_b".to_string(), false),
            ("sink_d".to_string(), false),
        ];
        retain_failed_lipsync_targets(&mut history, &results);
        assert_eq!(
            history,
            vec!["sink_b".to_string(), "sink_c".to_string(), "sink_d".to_string()]
        );

        // Retrying sink_b successfully drops it while sink_d stays retained.
        retain_failed_lipsync_targets(&mut history, &[("sink_b".to_string(), true)]);
        assert_eq!(history, vec!["sink_c".to_string(), "sink_d".to_string()]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lipsync_reset_clears_on_single_backend_success_or_unplugged_sink() {
        // Unplugged sink (not in live target list) is pruned even if both backends fail.
        assert!(lipsync_reset_cleared(Some(false), Some(false), false));
        // Live sink clears as soon as any backend that ran succeeds.
        assert!(lipsync_reset_cleared(Some(true), Some(false), true));
        assert!(lipsync_reset_cleared(Some(false), Some(true), true));
        assert!(lipsync_reset_cleared(Some(true), None, true));
        assert!(lipsync_reset_cleared(None, Some(true), true));
        // Neither backend ran -> nothing to retry.
        assert!(lipsync_reset_cleared(None, None, true));
        // Live sink where every backend that ran failed stays retained.
        assert!(!lipsync_reset_cleared(Some(false), Some(false), true));
        assert!(!lipsync_reset_cleared(Some(false), None, true));
        assert!(!lipsync_reset_cleared(None, Some(false), true));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lipsync_history_is_capped_at_max_entries() {
        let mut history = Vec::new();
        for i in 0..(MAX_LIPSYNC_HISTORY_TARGETS + 5) {
            push_lipsync_target_capped(&mut history, &format!("sink_{i}"));
        }
        assert_eq!(history.len(), MAX_LIPSYNC_HISTORY_TARGETS);
        assert_eq!(history.first().map(String::as_str), Some("sink_5"));
        assert_eq!(
            history.last().map(String::as_str),
            Some(&format!("sink_{}", MAX_LIPSYNC_HISTORY_TARGETS + 4)[..])
        );
    }
}
