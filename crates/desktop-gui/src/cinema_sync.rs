//! Opt-in Cinematic Lip-Sync helpers for `desktop-gui`:
//! - One-click `mpv` script installer/uninstaller (embedded from `scripts/mpv-audioshare-sync.lua`).
//! - Built-in cross-platform VLC local HTTP sync bridge (`127.0.0.1:8080`, zero external crates).
//! - Telemetry -> `LipsyncSnapshot` builder (truthful measured latency) & Linux PipeWire double-sync guard.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use audioshare_host_engine::lipsync_sync::{
    recommended_buffer_floor_ms_adaptive, AtomicLipsyncState, LipsyncSnapshot,
    LipsyncSyncController, CINEMA_BUFFER_FLOOR_MS, MAX_LIPSYNC_LATENCY_MS,
};
use audioshare_host_engine::{
    HostTelemetry, MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS,
};

/// Embedded `mpv` lip-sync script (single source of truth with `scripts/mpv-audioshare-sync.lua`).
pub(crate) const MPV_SYNC_LUA: &str = include_str!("../../../scripts/mpv-audioshare-sync.lua");
pub(crate) const MPV_SCRIPT_FILENAME: &str = "mpv-audioshare-sync.lua";

/// Default VLC local HTTP interface port and password used by the 1-click launcher & bridge.
pub(crate) const DEFAULT_VLC_HTTP_PORT: u16 = 8080;
pub(crate) const DEFAULT_VLC_HTTP_PASSWORD: &str = "audioshare";

const VLC_CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
const VLC_IO_TIMEOUT: Duration = Duration::from_millis(200);

/// Normalize the VLC HTTP password consistently across launcher, copy command, and HTTP bridge.
#[inline]
pub(crate) fn effective_vlc_password(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_VLC_HTTP_PASSWORD
    } else {
        trimmed
    }
}

/// Returns `true` when Cinematic Mode owns external player lip-sync and Linux
/// PipeWire sink-latency compensation must be suppressed to avoid double-offsetting.
#[inline]
pub(crate) const fn should_suppress_pipewire_lipsync(cinematic_mode: bool) -> bool {
    cinematic_mode
}

/// Tighter Cinematic Mode hysteresis (6 ms deadband, 1000 ms hold) backed by
/// smoothed capture/RTT telemetry so small real drifts converge instead of
/// sticking inside a 12 ms deadband.
pub(crate) const CINEMA_LIPSYNC_DEADBAND_MS: u16 = 6;
pub(crate) const CINEMA_LIPSYNC_HOLD_MS: u64 = 1000;
/// Minimum intermediate slew step (ms) sent to VLC over HTTP; final converged
/// targets and `0 ms` resets always transmit immediately.
pub(crate) const VLC_MIN_SLEW_STEP_MS: i32 = 5;
/// Background Cinematic Mode ticker cadence (10 Hz), independent of GUI focus/minimize.
const CINEMA_TICKER_INTERVAL: Duration = Duration::from_millis(100);

/// Build a [`LipsyncSnapshot`] from live [`HostTelemetry`] using the true measured
/// end-to-end pipeline delay (capture + packetization + codec + actual downstream/BT + trim).
///
/// When `streaming` is `false`, returns a zeroed non-streaming snapshot so players
/// immediately reset `audio-delay` to `0`.
pub(crate) fn build_lipsync_snapshot(
    telemetry: &HostTelemetry,
    active_peers: u8,
    manual_trim_ms: i16,
    streaming: bool,
) -> LipsyncSnapshot {
    if !streaming {
        return LipsyncSnapshot::default();
    }

    let bt_delay_ms = telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed);
    let raw_downstream_ms = telemetry
        .max_client_downstream_delay_ms
        .load(Ordering::Relaxed);
    let bt_active = bt_delay_ms > 0;
    // Measure non-BT downstream delay before detecting Wi-Fi scan shield so
    // Bluetooth A2DP latency (145-220 ms) never permanently latches
    // `scan_shield_active = true`.
    let per_client_non_bt = telemetry
        .max_client_non_bt_downstream_delay_ms
        .load(Ordering::Relaxed);
    let downstream_non_bt = raw_downstream_ms.saturating_sub(bt_delay_ms);
    let scan_shield_active = per_client_non_bt.max(downstream_non_bt) >= 120;

    let packet_ms = ((telemetry
        .tx_packet_interval_us
        .load(Ordering::Relaxed)
        .saturating_add(500)
        / 1000)
        .min(u16::MAX as u32)) as u16;
    // Prefer the smoothed capture-ring EMA when available so OS capture
    // callback sawtooth jitter does not reset lip-sync hysteresis hold timers.
    let cap_us = {
        let ema = telemetry.capture_buffer_ema_us.load(Ordering::Relaxed);
        if ema > 0 {
            ema
        } else {
            telemetry.capture_buffer_us.load(Ordering::Relaxed)
        }
    };
    let cap_ms = (cap_us.saturating_add(500) / 1000).min(30) as u16;
    let codec_ms = if telemetry.active_codec_mode.load(Ordering::Relaxed)
        == audioshare_protocol::wire::CodecMode::OpusRld as u8
    {
        3
    } else {
        0
    };
    let net_rtt_half_ms = (telemetry
        .max_client_rtt_us
        .load(Ordering::Relaxed)
        .saturating_add(1000)
        / 2000)
        .min(125) as u16;

    // Report measured non-BT downstream delay plus the 10 ms baseline FIFO margin
    // (without any unbacked Cinema floor clamp) so clean Wi-Fi stays synced and
    // negative manual_lipsync_trim_ms adjustments are preserved.
    let jitter_ms = downstream_non_bt.saturating_add(10);
    let rtt_half_ms = packet_ms
        .saturating_add(cap_ms)
        .saturating_add(codec_ms)
        .saturating_add(net_rtt_half_ms);
    let hw_output_ms = bt_delay_ms;

    let trim = manual_trim_ms.clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);
    let raw_total = i32::from(jitter_ms)
        .saturating_add(i32::from(rtt_half_ms))
        .saturating_add(i32::from(hw_output_ms))
        .saturating_add(i32::from(trim));
    let total_latency_ms = raw_total.clamp(0, i32::from(MAX_LIPSYNC_LATENCY_MS)) as u16;

    LipsyncSnapshot {
        total_latency_ms,
        rtt_half_ms,
        jitter_ms,
        hw_output_ms,
        bt_active,
        scan_shield_active,
        active_peers,
        streaming: true,
    }
}

/// Resolve the OS-specific `mpv` scripts directory (`%APPDATA%\mpv\scripts` on Windows,
/// `$XDG_CONFIG_HOME/mpv/scripts` or `$HOME/.config/mpv/scripts` on Unix).
/// Rejects relative paths from untrusted environment variables.
pub(crate) fn mpv_scripts_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join("mpv").join("scripts"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            let p = PathBuf::from(xdg);
            if p.is_absolute() {
                return Some(p.join("mpv").join("scripts"));
            }
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|h| h.join(".config").join("mpv").join("scripts"))
    }
}

/// Full path to the installed `mpv-audioshare-sync.lua` script.
pub(crate) fn mpv_script_path() -> Option<PathBuf> {
    mpv_scripts_dir().map(|d| d.join(MPV_SCRIPT_FILENAME))
}

/// Returns `true` if `mpv-audioshare-sync.lua` is already installed in the user's mpv scripts folder.
pub(crate) fn is_mpv_script_installed() -> bool {
    mpv_script_path().is_some_and(|p| {
        std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file())
    })
}

/// Atomically install `mpv-audioshare-sync.lua` into the user's mpv scripts folder in one click.
/// Refuses to overwrite a symlink at the destination path.
pub(crate) fn install_mpv_script() -> Result<PathBuf, String> {
    let dir = mpv_scripts_dir()
        .ok_or_else(|| "Could not resolve absolute mpv config directory".to_string())?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    let path = dir.join(MPV_SCRIPT_FILENAME);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to overwrite symlink at {}",
                path.display()
            ));
        }
    }
    static NONCE: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!(
        ".{MPV_SCRIPT_FILENAME}.tmp.{}.{}",
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, MPV_SYNC_LUA)
        .map_err(|e| format!("Failed to write {}: {e}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("Failed to install {}: {e}", path.display()));
    }
    Ok(path)
}

/// Remove `mpv-audioshare-sync.lua` from the user's mpv scripts folder.
pub(crate) fn uninstall_mpv_script() -> Result<(), String> {
    let path = mpv_script_path()
        .ok_or_else(|| "Could not resolve absolute mpv config directory".to_string())?;
    if std::fs::symlink_metadata(&path).is_ok() {
        std::fs::remove_file(&path)
            .map_err(|e| format!("Failed to remove {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Format a signed millisecond delay as seconds with 3 decimal places for VLC's
/// `/requests/status.xml?command=audiodelay&val=<sec>` endpoint (e.g. `-300` -> `"-0.300"`).
pub(crate) fn format_vlc_delay_seconds(delay_ms: i32) -> String {
    let neg = delay_ms < 0;
    let abs = delay_ms.unsigned_abs();
    let whole = abs / 1000;
    let frac = abs % 1000;
    if neg {
        format!("-{whole}.{frac:03}")
    } else {
        format!("{whole}.{frac:03}")
    }
}

/// Minimal RFC 4648 Base64 encoder for HTTP Basic Auth (`:<password>`) with zero external crates.
pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Shell-safe single-quoted POSIX argument escaping (`'` -> `'\''`).
#[cfg(any(not(target_os = "windows"), test))]
pub(crate) fn shell_quote_posix(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Windows interactive `cmd.exe` argument escaping (safe against command injection
/// and `%VAR%` expansion when pasted into `cmd.exe`).
///
/// - When `arg` contains no `"`, `%`, `!`, or line breaks, wraps in `"..."` with
///   trailing backslashes doubled (`cmd.exe` keeps `&|<>()^` and spaces literal inside quotes).
/// - Otherwise emits unquoted caret-escaped tokens (`\^"` for `"`, `^X` for `&|<>()^%!`,
///   and `" "` for whitespace) so `cmd.exe` never flips quote state or expands variables.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn shell_quote_windows(arg: &str) -> String {
    let cleaned: String = arg.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    if !cleaned.chars().any(|c| matches!(c, '"' | '%' | '!')) {
        let mut out = String::with_capacity(cleaned.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in cleaned.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
        for _ in 0..backslashes * 2 {
            out.push('\\');
        }
        out.push('"');
        return out;
    }

    let mut out = String::with_capacity(cleaned.len() * 2);
    let mut backslashes = 0usize;
    for ch in cleaned.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..backslashes * 2 + 1 {
                    out.push('\\');
                }
                out.push_str("^\"");
                backslashes = 0;
            }
            '&' | '|' | '<' | '>' | '(' | ')' | '^' | '%' | '!' => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('^');
                out.push(ch);
            }
            ' ' | '\t' => {
                for _ in 0..backslashes * 2 {
                    out.push('\\');
                }
                backslashes = 0;
                out.push('"');
                out.push(ch);
                out.push('"');
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..backslashes {
        out.push('\\');
    }
    out
}

/// Build a shell-safe copy-pasteable VLC launch command that enables the local HTTP interface.
pub(crate) fn vlc_launch_command(port: u16, password: &str) -> String {
    let pass = effective_vlc_password(password);
    #[cfg(target_os = "windows")]
    {
        let quoted = shell_quote_windows(pass);
        format!(
            "\"C:\\Program Files\\VideoLAN\\VLC\\vlc.exe\" --extraintf http --http-port {port} --http-password {quoted}"
        )
    }
    #[cfg(target_os = "macos")]
    {
        let quoted = shell_quote_posix(pass);
        format!(
            "/Applications/VLC.app/Contents/MacOS/VLC --extraintf http --http-port {port} --http-password {quoted}"
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let quoted = shell_quote_posix(pass);
        format!("vlc --extraintf http --http-port {port} --http-password {quoted}")
    }
}

/// Launch VLC detached with its local HTTP interface enabled so AudioShare can auto-sync it.
pub(crate) fn launch_vlc_with_sync(port: u16, password: &str) -> Result<(), String> {
    let pass = effective_vlc_password(password);
    let port_str = port.to_string();
    let args = [
        "--extraintf",
        "http",
        "--http-port",
        port_str.as_str(),
        "--http-password",
        pass,
    ];

    let mut candidates: Vec<&str> = Vec::new();
    #[cfg(target_os = "windows")]
    {
        candidates.push("C:\\Program Files\\VideoLAN\\VLC\\vlc.exe");
        candidates.push("C:\\Program Files (x86)\\VideoLAN\\VLC\\vlc.exe");
        candidates.push("vlc");
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push("/Applications/VLC.app/Contents/MacOS/VLC");
        candidates.push("vlc");
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        candidates.push("vlc");
    }

    let mut last_err = String::new();
    for bin in candidates {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => last_err = format!("{bin}: {e}"),
        }
    }
    Err(format!(
        "Could not launch VLC ({last_err}). Install VLC or copy the launch command."
    ))
}

fn send_vlc_audiodelay_http(port: u16, password: &str, delay_ms: i32) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, VLC_CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(VLC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(VLC_IO_TIMEOUT));

    let val = format_vlc_delay_seconds(delay_ms);
    let effective_pass = effective_vlc_password(password);
    let creds = format!(":{effective_pass}");
    let auth_header = format!("Authorization: Basic {}\r\n", base64_encode(creds.as_bytes()));
    let req = format!(
        "GET /requests/status.xml?command=audiodelay&val={val} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         {auth_header}\
         Connection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut resp = [0u8; 64];
    let mut filled = 0usize;
    let deadline = std::time::Instant::now() + VLC_IO_TIMEOUT;
    while filled < 13 {
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut resp[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if resp[..filled].contains(&b'\n') {
                    break;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if filled < 12 {
        return false;
    }
    let prefix = &resp[..12];
    let delim_ok = filled == 12 || matches!(resp[12], b' ' | b'\r' | b'\n');
    delim_ok && (prefix == b"HTTP/1.1 200" || prefix == b"HTTP/1.0 200")
}

/// Parse VLC's `<audiodelay>...</audiodelay>` value (seconds) into signed milliseconds.
pub(crate) fn parse_vlc_status_audiodelay_ms(xml: &str) -> Option<i32> {
    let start_tag = "<audiodelay>";
    let end_tag = "</audiodelay>";
    let start = xml.find(start_tag)? + start_tag.len();
    let rest = &xml[start..];
    let end = rest.find(end_tag)?;
    let secs: f64 = rest[..end].trim().parse().ok()?;
    if !secs.is_finite() {
        return None;
    }
    Some((secs * 1000.0).round().clamp(-10_000.0, 10_000.0) as i32)
}

/// Read-only VLC HTTP status probe (`GET /requests/status.xml` without
/// `command=audiodelay`) so the 2-second keep-alive never disrupts VLC's audio
/// clock when the applied delay already matches.
fn query_vlc_audiodelay_ms_http(port: u16, password: &str) -> Option<Option<i32>> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, VLC_CONNECT_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(VLC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(VLC_IO_TIMEOUT));

    let effective_pass = effective_vlc_password(password);
    let creds = format!(":{effective_pass}");
    let auth_header = format!("Authorization: Basic {}\r\n", base64_encode(creds.as_bytes()));
    let req = format!(
        "GET /requests/status.xml HTTP/1.0\r\n\
         Host: 127.0.0.1:{port}\r\n\
         {auth_header}\
         Connection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;

    const MAX_STATUS_XML_BYTES: usize = 32_768;
    let mut resp = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let deadline = std::time::Instant::now() + VLC_IO_TIMEOUT;
    let mut status_checked = false;
    let mut found_closing_tag = false;
    let mut read_failed = false;
    while resp.len() < MAX_STATUS_XML_BYTES {
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            read_failed = true;
            break;
        };
        if remaining.is_zero() {
            read_failed = true;
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let prev_len = resp.len();
                let take = n.min(MAX_STATUS_XML_BYTES - prev_len);
                resp.extend_from_slice(&chunk[..take]);
                if !status_checked && resp.contains(&b'\n') {
                    if resp.len() < 13 {
                        return None;
                    }
                    let prefix = &resp[..12];
                    let delim_ok = matches!(resp[12], b' ' | b'\r' | b'\n');
                    if !(delim_ok && (prefix == b"HTTP/1.1 200" || prefix == b"HTTP/1.0 200")) {
                        return None;
                    }
                    status_checked = true;
                }
                let scan_start = prev_len.saturating_sub(12);
                if resp[scan_start..].windows(13).any(|w| w == b"</audiodelay>") {
                    found_closing_tag = true;
                    break;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                read_failed = true;
                break;
            }
        }
    }
    if read_failed && !found_closing_tag {
        return None;
    }
    if resp.len() < 12 {
        return None;
    }
    let prefix = &resp[..12];
    let delim_ok = resp.len() == 12 || matches!(resp[12], b' ' | b'\r' | b'\n');
    if !(delim_ok && (prefix == b"HTTP/1.1 200" || prefix == b"HTTP/1.0 200")) {
        return None;
    }
    let text = String::from_utf8_lossy(&resp);
    Some(parse_vlc_status_audiodelay_ms(&text))
}

const VLC_DELAY_UNSET: i32 = i32::MIN;

#[derive(Clone)]
pub(crate) struct VlcDelayHandle {
    tx: mpsc::Sender<VlcMsg>,
    connected: Arc<AtomicBool>,
    last_sent_ms: Arc<AtomicI32>,
}

impl VlcDelayHandle {
    pub(crate) fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub(crate) fn send_delay_ms(&self, delay_ms: i32) {
        self.last_sent_ms.store(delay_ms, Ordering::Relaxed);
        let _ = self.tx.send(VlcMsg::SetDelay(delay_ms));
    }
}

enum VlcMsg {
    SetDelay(i32),
    UpdatePassword(String),
    Shutdown,
}

const VLC_SHUTDOWN_WAIT: Duration = Duration::from_millis(1300);

/// Non-blocking cross-platform VLC HTTP sync bridge.
/// Automatically resets VLC `audiodelay` to `0` on drop without blocking the GUI thread;
/// call [`VlcHttpBridge::shutdown_blocking`] during app exit so the reset finishes before process exit.
pub(crate) struct VlcHttpBridge {
    tx: mpsc::Sender<VlcMsg>,
    connected: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    done: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    #[cfg(test)]
    handle: Option<JoinHandle<()>>,
    #[cfg(not(test))]
    _handle: Option<JoinHandle<()>>,
    last_sent_ms: Arc<AtomicI32>,
}

impl VlcHttpBridge {
    pub(crate) fn spawn(port: u16, password: String) -> Self {
        let (tx, rx) = mpsc::channel::<VlcMsg>();
        let connected = Arc::new(AtomicBool::new(false));
        let connected_bg = Arc::clone(&connected);
        let shutting_down = Arc::new(AtomicBool::new(false));
        let shutting_down_bg = Arc::clone(&shutting_down);
        let done = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let done_bg = Arc::clone(&done);

        let handle = thread::Builder::new()
            .name("audioshare-vlc-sync".to_string())
            .spawn(move || {
                let mut current_pass = password;
                let mut current_delay: Option<i32> = None;
                let mut applied_nonzero = false;

                loop {
                    if shutting_down_bg.load(Ordering::Acquire) {
                        // Drain any queued password updates while skipping stale SetDelay messages.
                        while let Ok(msg) = rx.try_recv() {
                            if let VlcMsg::UpdatePassword(p) = msg {
                                current_pass = p;
                            }
                        }
                        if applied_nonzero {
                            let _ = send_vlc_audiodelay_http(port, &current_pass, 0);
                        }
                        connected_bg.store(false, Ordering::Relaxed);
                        break;
                    }
                    match rx.recv_timeout(Duration::from_millis(2000)) {
                        Ok(VlcMsg::SetDelay(mut ms)) => {
                            // Coalesce any queued slew updates so VLC only receives the latest delay.
                            let mut shutdown_now = false;
                            while let Ok(next) = rx.try_recv() {
                                match next {
                                    VlcMsg::SetDelay(newer) => ms = newer,
                                    VlcMsg::UpdatePassword(p) => current_pass = p,
                                    VlcMsg::Shutdown => {
                                        shutdown_now = true;
                                        break;
                                    }
                                }
                            }
                            if shutdown_now || shutting_down_bg.load(Ordering::Acquire) {
                                // Skip stale queued non-zero updates during shutdown.
                                if applied_nonzero {
                                    let _ = send_vlc_audiodelay_http(port, &current_pass, 0);
                                }
                                connected_bg.store(false, Ordering::Relaxed);
                                break;
                            }
                            current_delay = Some(ms);
                            let ok = send_vlc_audiodelay_http(port, &current_pass, ms);
                            connected_bg.store(ok, Ordering::Relaxed);
                            if ok {
                                applied_nonzero = ms != 0;
                            }
                        }
                        Ok(VlcMsg::UpdatePassword(p)) => {
                            current_pass = p;
                            if shutting_down_bg.load(Ordering::Acquire) {
                                continue;
                            }
                            if let Some(ms) = current_delay {
                                let ok = send_vlc_audiodelay_http(port, &current_pass, ms);
                                connected_bg.store(ok, Ordering::Relaxed);
                                if ok {
                                    applied_nonzero = ms != 0;
                                }
                            }
                        }
                        Ok(VlcMsg::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            if applied_nonzero {
                                let _ = send_vlc_audiodelay_http(port, &current_pass, 0);
                            }
                            connected_bg.store(false, Ordering::Relaxed);
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            // Non-disruptive keep-alive: when already connected, probe status.xml
                            // read-only and re-send `command=audiodelay` only if VLC restarted or
                            // drifted (> 3 ms), avoiding 2-second clock resyncs during playback.
                            if shutting_down_bg.load(Ordering::Acquire) {
                                continue;
                            }
                            if let Some(ms) = current_delay {
                                if connected_bg.load(Ordering::Relaxed) {
                                    match query_vlc_audiodelay_ms_http(port, &current_pass) {
                                        _ if shutting_down_bg.load(Ordering::Acquire) => {
                                            continue;
                                        }
                                        None => {
                                            connected_bg.store(false, Ordering::Relaxed);
                                        }
                                        Some(None) => {
                                            // Response was HTTP 200 without `<audiodelay>` (e.g., truncated
                                            // metadata > 32 KB or idle state) — do not spam clock resets.
                                        }
                                        Some(Some(vlc_ms)) if (vlc_ms - ms).abs() <= 3 => {
                                            // Already in sync — do not disturb VLC's audio clock.
                                        }
                                        Some(Some(_)) => {
                                            let ok =
                                                send_vlc_audiodelay_http(port, &current_pass, ms);
                                            connected_bg.store(ok, Ordering::Relaxed);
                                            if ok {
                                                applied_nonzero = ms != 0;
                                            }
                                        }
                                    }
                                } else {
                                    let ok = send_vlc_audiodelay_http(port, &current_pass, ms);
                                    connected_bg.store(ok, Ordering::Relaxed);
                                    if ok {
                                        applied_nonzero = ms != 0;
                                    }
                                }
                            }
                        }
                    }
                }
                let (lock, cvar) = &*done_bg;
                if let Ok(mut finished) = lock.lock() {
                    *finished = true;
                    cvar.notify_all();
                }
            })
            .ok();

        if handle.is_none() {
            let (lock, cvar) = &*done;
            if let Ok(mut finished) = lock.lock() {
                *finished = true;
                cvar.notify_all();
            }
        }

        Self {
            tx,
            connected,
            shutting_down,
            done,
            #[cfg(test)]
            handle,
            #[cfg(not(test))]
            _handle: handle,
            last_sent_ms: Arc::new(AtomicI32::new(VLC_DELAY_UNSET)),
        }
    }

    /// Push a new delay (in ms) only when it changes.
    pub(crate) fn set_delay_ms(&mut self, delay_ms: i32) {
        if self.last_sent_ms.swap(delay_ms, Ordering::Relaxed) == delay_ms {
            return;
        }
        let _ = self.tx.send(VlcMsg::SetDelay(delay_ms));
    }

    pub(crate) fn update_password(&mut self, password: String) {
        let _ = self.tx.send(VlcMsg::UpdatePassword(password));
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub(crate) fn delay_handle(&self) -> VlcDelayHandle {
        VlcDelayHandle {
            tx: self.tx.clone(),
            connected: Arc::clone(&self.connected),
            last_sent_ms: Arc::clone(&self.last_sent_ms),
        }
    }

    /// Push a delay update to VLC, suppressing tiny `< 5 ms` intermediate slew
    /// steps while always transmitting `0 ms` resets and final converged targets.
    #[allow(dead_code)]
    pub(crate) fn set_delay_ms_throttled(&mut self, delay_ms: i32, is_final: bool) {
        let prev = self.last_sent_ms.load(Ordering::Relaxed);
        if prev == delay_ms {
            return;
        }
        if !is_final
            && delay_ms != 0
            && prev != VLC_DELAY_UNSET
            && (delay_ms - prev).abs() < VLC_MIN_SLEW_STEP_MS
        {
            return;
        }
        self.last_sent_ms.store(delay_ms, Ordering::Relaxed);
        let _ = self.tx.send(VlcMsg::SetDelay(delay_ms));
    }

    /// Signal shutdown (skipping any stale queued `SetDelay` messages) and wait
    /// up to `VLC_SHUTDOWN_WAIT` for the worker to send `audiodelay=0.000` and exit.
    pub(crate) fn shutdown_blocking(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        let _ = self.tx.send(VlcMsg::Shutdown);
        let (lock, cvar) = &*self.done;
        let deadline = std::time::Instant::now() + VLC_SHUTDOWN_WAIT;
        let Ok(mut finished) = lock.lock() else {
            return;
        };
        while !*finished {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now())
            else {
                break;
            };
            if remaining.is_zero() {
                break;
            }
            match cvar.wait_timeout(finished, remaining) {
                Ok((guard, _)) => finished = guard,
                Err(_) => break,
            }
        }
    }
}

impl Drop for VlcHttpBridge {
    fn drop(&mut self) {
        // Signal background worker to skip stale updates, send audiodelay=0.000, and exit.
        // Never block the GUI thread on Drop against a potentially stalled local peer;
        // shutdown_resources() calls shutdown_blocking() explicitly on exit.
        self.shutting_down.store(true, Ordering::Release);
        let _ = self.tx.send(VlcMsg::Shutdown);
        #[cfg(test)]
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Rate-limited slew budget accumulator (~120 ms/s across arbitrary tick cadences).
pub(crate) fn lipsync_slew_max_step_ms(prev_ms: Option<u64>, now_ms: u64, accum_us: &mut u64) -> u16 {
    let dt_ms = prev_ms
        .map(|p| now_ms.saturating_sub(p))
        .unwrap_or(16)
        .min(1000);
    if dt_ms == 0 {
        return 0;
    }
    *accum_us = accum_us.saturating_add(dt_ms.saturating_mul(120));
    let step = (*accum_us / 1000).min(60);
    *accum_us = if step == 60 {
        0
    } else {
        *accum_us - step * 1000
    };
    step as u16
}

/// Dedicated 10 Hz background ticker for Cinematic Mode lip-sync so VLC/mpv
/// updates continue smoothly even when the AudioShare GUI window is unfocused,
/// minimized to tray, or occluded behind fullscreen video playback.
pub(crate) struct CinemaSyncTicker {
    stop: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl CinemaSyncTicker {
    pub(crate) fn spawn(
        telemetry: Arc<HostTelemetry>,
        lipsync_state: Arc<AtomicLipsyncState>,
        host_cinema_sync_active: Arc<AtomicBool>,
        vlc_handle: Option<VlcDelayHandle>,
    ) -> Self {
        let stop = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("audioshare-cinema-ticker".to_string())
            .spawn(move || {
                let mut controller =
                    LipsyncSyncController::new(CINEMA_LIPSYNC_DEADBAND_MS, CINEMA_LIPSYNC_HOLD_MS);
                let mut last_update_ms: Option<u64> = None;
                let mut slew_accum_us: u64 = 0;
                let mut last_vlc_sent_ms: Option<i32> = None;

                loop {
                    let client_count = telemetry.active_clients_count.load(Ordering::Relaxed);
                    let trim_ms = telemetry.manual_lipsync_trim_ms.load(Ordering::Relaxed);
                    let streaming = client_count > 0;

                    let mpv_active = lipsync_state.cinema_sync_active();
                    let vlc_active = vlc_handle
                        .as_ref()
                        .is_some_and(VlcDelayHandle::is_connected);
                    let cinema_live = mpv_active || vlc_active;

                    let raw_snap = build_lipsync_snapshot(&telemetry, client_count, trim_ms, streaming);
                    let now_ms = lipsync_state.elapsed_ms();
                    let max_step_ms =
                        lipsync_slew_max_step_ms(last_update_ms, now_ms, &mut slew_accum_us);
                    last_update_ms = Some(now_ms);
                    let smoothed_ms = controller.update_smooth(raw_snap, now_ms, max_step_ms);
                    let is_final = smoothed_ms == controller.target_latency_ms();
                    let published = LipsyncSnapshot {
                        total_latency_ms: smoothed_ms,
                        ..raw_snap
                    };
                    lipsync_state.publish(published);

                    if let Some(ref vlc) = vlc_handle {
                        let delay_ms = published.recommended_audio_delay_ms();
                        let should_send = match last_vlc_sent_ms {
                            None => true,
                            Some(prev) if prev == delay_ms => false,
                            Some(_) if delay_ms == 0 || is_final => true,
                            Some(prev) => (delay_ms - prev).abs() >= VLC_MIN_SLEW_STEP_MS,
                        };
                        if should_send {
                            last_vlc_sent_ms = Some(delay_ms);
                            vlc.send_delay_ms(delay_ms);
                        }
                    }

                    if host_cinema_sync_active.load(Ordering::Acquire) != cinema_live {
                        let client_jitter_p95_ms =
                            (((telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed) as u32)
                                + 500)
                                / 1000) as u16;
                        let adaptive_floor_ms = recommended_buffer_floor_ms_adaptive(
                            CINEMA_BUFFER_FLOOR_MS,
                            client_jitter_p95_ms,
                            cinema_live,
                        );
                        audioshare_protocol::diagnostics::info(
                            "cinema-sync",
                            format!(
                                "active={} adaptive_floor_ms={} client_jitter_p95_ms={} smoothed_ms={}",
                                cinema_live, adaptive_floor_ms, client_jitter_p95_ms, smoothed_ms
                            ),
                        );
                        host_cinema_sync_active.store(cinema_live, Ordering::Release);
                    }

                    let (lock, cvar) = &*stop_bg;
                    let Ok(guard) = lock.lock() else {
                        break;
                    };
                    if *guard {
                        break;
                    }
                    let Ok((guard, _)) = cvar.wait_timeout(guard, CINEMA_TICKER_INTERVAL) else {
                        break;
                    };
                    if *guard {
                        break;
                    }
                }
            })
            .ok();

        Self { stop, handle }
    }
}

impl Drop for CinemaSyncTicker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn test_format_vlc_delay_seconds() {
        assert_eq!(format_vlc_delay_seconds(0), "0.000");
        assert_eq!(format_vlc_delay_seconds(-95), "-0.095");
        assert_eq!(format_vlc_delay_seconds(-300), "-0.300");
        assert_eq!(format_vlc_delay_seconds(-1000), "-1.000");
        assert_eq!(format_vlc_delay_seconds(45), "0.045");
    }

    #[test]
    fn test_base64_encode_rfc4648() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b":audioshare"), "OmF1ZGlvc2hhcmU=");
        assert_eq!(base64_encode(b":vlc"), "OnZsYw==");
    }

    #[test]
    fn test_shell_quoting_prevents_metacharacter_injection() {
        assert_eq!(shell_quote_posix("a'b; rm -rf /"), "'a'\\''b; rm -rf /'");
        assert_eq!(shell_quote_posix("$(whoami)"), "'$(whoami)'");
        assert_eq!(shell_quote_windows("a\"b%PATH%"), "a\\^\"b^%PATH^%");
        assert_eq!(
            shell_quote_windows("\"&calc.exe&\""),
            "\\^\"^&calc.exe^&\\^\""
        );
        assert_eq!(shell_quote_windows("a\" b"), "a\\^\"\" \"b");
        assert_eq!(shell_quote_windows("pass\\"), "\"pass\\\\\"");
        assert_eq!(shell_quote_windows("a\\\"b"), "a\\\\\\^\"b");
        assert_eq!(shell_quote_windows("a\\\\b"), "\"a\\\\b\"");
        let cmd = vlc_launch_command(8080, "p'w;echo");
        #[cfg(target_os = "windows")]
        assert!(cmd.contains("--http-password \"p'w;echo\""));
        #[cfg(not(target_os = "windows"))]
        assert!(cmd.contains("--http-password 'p'\\''w;echo'"));
        assert_eq!(effective_vlc_password("   "), DEFAULT_VLC_HTTP_PASSWORD);
        assert_eq!(effective_vlc_password("  secret  "), "secret");
    }

    #[test]
    fn test_pipewire_double_sync_suppression_guard() {
        assert!(!should_suppress_pipewire_lipsync(false));
        assert!(should_suppress_pipewire_lipsync(true));
    }

    #[test]
    fn test_build_lipsync_snapshot_truthful_clean_wifi_and_bt_300ms() {
        let tel = HostTelemetry::default();
        // Stopped stream always snaps to 0.
        let stopped = build_lipsync_snapshot(&tel, 0, 25, false);
        assert!(!stopped.streaming);
        assert_eq!(stopped.recommended_audio_delay_ms(), 0);

        // Clean Wi-Fi reports true measured latency (never artificially inflated to 65 ms).
        tel.max_client_downstream_delay_ms
            .store(15, Ordering::Relaxed);
        let clean = build_lipsync_snapshot(&tel, 1, 0, true);
        assert!(clean.streaming);
        assert_eq!(clean.jitter_ms, 25); // 15 downstream + 10 base floor
        assert!(clean.total_latency_ms < 65);
        assert_eq!(
            clean.recommended_audio_delay_ms(),
            -(clean.total_latency_ms as i32)
        );

        // Bluetooth active (~220 ms BT + 55 ms downstream + 25 ms trim = ~310 ms).
        tel.max_client_bt_delay_ms.store(220, Ordering::Relaxed);
        tel.max_client_downstream_delay_ms
            .store(275, Ordering::Relaxed);
        let bt = build_lipsync_snapshot(&tel, 1, 25, true);
        assert!(bt.bt_active);
        assert_eq!(bt.hw_output_ms, 220);
        assert!(bt.total_latency_ms >= 300);
        assert_eq!(bt.recommended_audio_delay_ms(), -(bt.total_latency_ms as i32));
    }

    #[test]
    fn test_vlc_bridge_sends_delay_and_resets_to_zero_on_drop() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let srv = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    captured_srv.lock().unwrap().push(req);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
                }
            }
        });

        {
            let mut bridge = VlcHttpBridge::spawn(port, "audioshare".to_string());
            bridge.set_delay_ms(-300);
            for _ in 0..40 {
                if bridge.is_connected() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert!(bridge.is_connected());
            // Drop triggers automatic audiodelay=0.000 reset.
        }

        srv.join().expect("server thread");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2, "expected set-delay + drop-reset requests");
        assert!(reqs[0].contains("command=audiodelay&val=-0.300"));
        assert!(reqs[0].contains("Authorization: Basic OmF1ZGlvc2hhcmU="));
        assert!(reqs[1].contains("command=audiodelay&val=0.000"));
    }

    #[test]
    fn test_vlc_bridge_update_password_sets_applied_nonzero_for_drop_reset() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let srv = thread::spawn(move || {
            // 1st request: wrong password -> 401; 2nd: updated password -> 200; 3rd: drop reset -> 200
            for idx in 0..3 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    captured_srv.lock().unwrap().push(req);
                    if idx == 0 {
                        let _ = stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n");
                    } else {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
                    }
                }
            }
        });

        {
            let mut bridge = VlcHttpBridge::spawn(port, "wrong".to_string());
            bridge.set_delay_ms(-250);
            thread::sleep(Duration::from_millis(40));
            assert!(!bridge.is_connected());
            bridge.update_password("vlc".to_string());
            for _ in 0..40 {
                if bridge.is_connected() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert!(bridge.is_connected());
        }

        srv.join().expect("server thread");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected 401 + updated-pass 200 + drop reset 200");
        assert!(reqs[1].contains("Authorization: Basic OnZsYw=="));
        assert!(reqs[2].contains("command=audiodelay&val=0.000"));
    }

    #[test]
    fn test_build_lipsync_snapshot_includes_rtt_ema_and_non_bt_scan_shield() {
        let tel = HostTelemetry::default();
        tel.tx_packet_interval_us.store(2_500, Ordering::Relaxed); // rounds to 3 ms
        tel.capture_buffer_us.store(20_000, Ordering::Relaxed); // raw spike
        tel.capture_buffer_ema_us.store(10_000, Ordering::Relaxed); // smoothed 10 ms
        tel.max_client_rtt_us.store(16_000, Ordering::Relaxed); // RTT/2 = 8 ms
        tel.max_client_bt_delay_ms.store(180, Ordering::Relaxed);
        tel.max_client_downstream_delay_ms
            .store(195, Ordering::Relaxed); // 15 ms non-BT FIFO

        let bt = build_lipsync_snapshot(&tel, 1, 0, true);
        assert!(bt.bt_active);
        assert!(
            !bt.scan_shield_active,
            "BT delay alone must not latch scan_shield_active"
        );
        assert_eq!(bt.jitter_ms, 25); // 15 non-BT + 10 base
        assert_eq!(bt.rtt_half_ms, 3 + 10 + 8); // rounded pkt + EMA cap + RTT/2
        assert_eq!(bt.hw_output_ms, 180);
        assert_eq!(bt.total_latency_ms, 226);

        // When non-BT FIFO actually crosses 120 ms on BT, scan_shield_active arms.
        tel.max_client_downstream_delay_ms
            .store(305, Ordering::Relaxed); // 125 ms non-BT
        let bt_shield = build_lipsync_snapshot(&tel, 1, 0, true);
        assert!(bt_shield.scan_shield_active);
    }

    #[test]
    fn test_parse_vlc_status_audiodelay_ms() {
        let xml = "<root><volume>256</volume><audiodelay>-0.145</audiodelay></root>";
        assert_eq!(parse_vlc_status_audiodelay_ms(xml), Some(-145));
        assert_eq!(
            parse_vlc_status_audiodelay_ms("<root><audiodelay>0</audiodelay></root>"),
            Some(0)
        );
        assert_eq!(
            parse_vlc_status_audiodelay_ms("<root><audiodelay>NaN</audiodelay></root>"),
            None
        );
        assert_eq!(parse_vlc_status_audiodelay_ms("<root/>"), None);
    }

    #[test]
    fn test_vlc_bridge_coalesces_queued_slew_updates() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let srv = thread::spawn(move || {
            // Delay the very first response slightly so subsequent queued SetDelay
            // messages accumulate in the channel and get coalesced into one request.
            let _ = listener.set_nonblocking(false);
            for idx in 0..3 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    captured_srv.lock().unwrap().push(req);
                    if idx == 0 {
                        thread::sleep(Duration::from_millis(40));
                    }
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
                }
            }
        });

        {
            let mut bridge = VlcHttpBridge::spawn(port, "audioshare".to_string());
            bridge.set_delay_ms(-50);
            thread::sleep(Duration::from_millis(10));
            // Burst 20 intermediate 1 ms slew steps while the first request is in flight.
            for ms in (-70..-50).rev() {
                bridge.set_delay_ms(ms);
            }
            for _ in 0..40 {
                if captured.lock().unwrap().len() >= 2 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        srv.join().expect("server thread");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3, "expected initial + 1 coalesced + drop-reset");
        assert!(reqs[1].contains("command=audiodelay&val=-0.070"));
        assert!(reqs[2].contains("command=audiodelay&val=0.000"));
    }

    #[test]
    fn test_cinema_sync_ticker_updates_state_in_background() {
        let tel = Arc::new(HostTelemetry::default());
        tel.active_clients_count.store(1, Ordering::Relaxed);
        tel.max_client_downstream_delay_ms
            .store(20, Ordering::Relaxed);
        tel.max_client_rtt_us.store(10_000, Ordering::Relaxed);
        let state = Arc::new(AtomicLipsyncState::new());
        let active = Arc::new(AtomicBool::new(false));

        let _ticker = CinemaSyncTicker::spawn(
            Arc::clone(&tel),
            Arc::clone(&state),
            Arc::clone(&active),
            None,
        );

        let mut observed = LipsyncSnapshot::default();
        for _ in 0..30 {
            observed = state.load();
            if observed.streaming && observed.total_latency_ms > 0 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert!(observed.streaming);
        assert_eq!(observed.total_latency_ms, 38); // 20+10 jitter + 3 pkt + 5 rtt/2
    }

    #[test]
    fn test_vlc_bridge_reset_to_zero_succeeds_after_delay_handle_updates() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();

        let captured = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured);
        let srv = thread::spawn(move || {
            for _ in 0..4 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 512];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    captured_srv
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf[..n]).to_string());
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
                }
            }
        });

        {
            let mut bridge = VlcHttpBridge::spawn(port, "audioshare".to_string());
            let handle = bridge.delay_handle();
            // Session 1: ticker sends -180, then host stops and calls set_delay_ms(0).
            handle.send_delay_ms(-180);
            for _ in 0..40 {
                if !captured.lock().unwrap().is_empty() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            bridge.set_delay_ms(0);
            for _ in 0..40 {
                if captured.lock().unwrap().len() >= 2 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            // Session 2: ticker sends -200 via handle; bridge.set_delay_ms(0) MUST still send 0.
            handle.send_delay_ms(-200);
            for _ in 0..40 {
                if captured.lock().unwrap().len() >= 3 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            bridge.set_delay_ms(0);
            for _ in 0..40 {
                if captured.lock().unwrap().len() >= 4 {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        srv.join().expect("server thread");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[0].contains("command=audiodelay&val=-0.180"));
        assert!(reqs[1].contains("command=audiodelay&val=0.000"));
        assert!(reqs[2].contains("command=audiodelay&val=-0.200"));
        assert!(reqs[3].contains("command=audiodelay&val=0.000"));
    }

    #[test]
    fn test_build_lipsync_snapshot_mixed_fleet_non_bt_arms_scan_shield() {
        let tel = HostTelemetry::default();
        tel.max_client_bt_delay_ms.store(140, Ordering::Relaxed);
        tel.max_client_downstream_delay_ms.store(150, Ordering::Relaxed);
        tel.max_client_non_bt_downstream_delay_ms
            .store(150, Ordering::Relaxed);

        let snap = build_lipsync_snapshot(&tel, 2, 0, true);
        assert!(snap.bt_active);
        assert!(
            snap.scan_shield_active,
            "per-client non-BT delay >= 120 ms must arm scan_shield_active even when a BT peer is connected"
        );
    }

    #[test]
    fn test_query_vlc_audiodelay_reads_past_8kb_metadata() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let padding = "x".repeat(10_000);
                let body = format!(
                    "<root><information>{padding}</information><audiodelay>-0.085</audiodelay></root>"
                );
                let resp = format!(
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let parsed = query_vlc_audiodelay_ms_http(port, "audioshare");
        srv.join().expect("server thread");
        assert_eq!(parsed, Some(Some(-85)));
    }

    #[test]
    fn test_query_vlc_audiodelay_returns_none_on_timeout_and_short_status_line() {
        // Case 1: HTTP 200 header arrives, then peer stalls past VLC_IO_TIMEOUT.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let srv = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n<root>");
                thread::sleep(Duration::from_millis(300));
            }
        });
        assert_eq!(query_vlc_audiodelay_ms_http(port, "audioshare"), None);
        srv.join().expect("timeout server");

        // Case 2: Exact 12-byte status line ending with '\n' must not panic.
        let listener2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback 2");
        let port2 = listener2.local_addr().unwrap().port();
        let srv2 = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener2.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.0 20\n");
            }
        });
        assert_eq!(query_vlc_audiodelay_ms_http(port2, "audioshare"), None);
        srv2.join().expect("short status server");
    }
}
