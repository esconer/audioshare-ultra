//! Pure UI state types, policy guards, banner/diagnostics formatters, and
//! 30s WAV snapshot file helpers for `audioshare-desktop-gui`.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use audioshare_host_engine::virtual_mic::PhoneRxRoutingMode;
use audioshare_host_engine::{ConnectedClient, NetworkInterfaceInfo};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::latency::codec_mode_name;
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::sync_and_eq::ChannelRole;

pub(crate) const DEFAULT_GROUP_SYNC_TRIM_MS: u16 = 0;

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(crate) enum WorkspaceTab {
    Broadcast,
    Listen,
    PhoneToPc,
    Network,
}

/// True when Virtual Speaker (Mute PC Speakers) is automatically paused by a
/// conflicting shared virtual audio device:
/// - Windows: Phone Virtual Mic shares the single VB-Cable endpoint.
/// - Linux: Per-App Isolation shares the `AudioShare_Ultra` PipeWire null sink.
pub(crate) fn is_virtual_speaker_paused(
    is_windows: bool,
    is_linux: bool,
    enable_virtual_speaker: bool,
    phone_rx_active: bool,
    phone_rx_mode: PhoneRxRoutingMode,
    app_isolated: bool,
) -> bool {
    if !enable_virtual_speaker {
        return false;
    }
    if is_windows && phone_rx_active && phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls {
        return true;
    }
    if is_linux && app_isolated {
        return true;
    }
    false
}

/// Planned side-effects when toggling Virtual Speaker (`Mute PC` / `Ctrl+M`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VirtualSpeakerToggleAction {
    pub(crate) restore_linux_apps: bool,
    pub(crate) update_os_guard_in_place: bool,
    pub(crate) guard_virtual_speaker: bool,
}

pub(crate) fn plan_virtual_speaker_toggle(
    is_linux: bool,
    enabled: bool,
    app_isolated: bool,
    host_running: bool,
) -> VirtualSpeakerToggleAction {
    VirtualSpeakerToggleAction {
        restore_linux_apps: is_linux && !enabled && app_isolated,
        update_os_guard_in_place: host_running,
        guard_virtual_speaker: enabled,
    }
}

/// Raw global keyboard shortcut triggers captured from `egui::InputState`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GlobalShortcuts {
    pub(crate) esc: bool,
    pub(crate) ctrl_1: bool,
    pub(crate) ctrl_2: bool,
    pub(crate) ctrl_3: bool,
    pub(crate) ctrl_4: bool,
    pub(crate) ctrl_m: bool,
    pub(crate) ctrl_comma: bool,
    pub(crate) toggle_hud: bool,
}

/// Gate global shortcuts against focused text inputs and the quit confirmation
/// modal:
/// - While any text input wants keyboard input, suppress all global shortcuts
///   (including `Esc` so typing/editing in a `TextEdit` does not hijack modals).
/// - While `show_quit_confirm_modal` is open (and no text input has focus),
///   only `Esc` passes through so the user can dismiss the quit modal; all
///   `Ctrl+*` shortcuts and `F12` / `toggle_hud` are blocked.
pub(crate) fn gate_global_shortcuts(
    raw: GlobalShortcuts,
    wants_keyboard_input: bool,
    show_quit_confirm_modal: bool,
) -> GlobalShortcuts {
    if wants_keyboard_input {
        return GlobalShortcuts::default();
    }
    if show_quit_confirm_modal {
        return GlobalShortcuts {
            esc: raw.esc,
            ..GlobalShortcuts::default()
        };
    }
    raw
}

/// Returns `true` only when `phone_rx_status` reports a Windows VB-Cable /
/// virtual-cable missing device or device-open failure, so generic errors
/// (wrong PIN, UDP bind failure, network timeout) do not trigger the VB-Cable
/// fallback banner.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn is_vbcable_missing_or_open_error(status: &str) -> bool {
    let trimmed = status.trim();
    if !trimmed.starts_with("Error:") {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mentions_vbcable = lower.contains("vb-cable")
        || lower.contains("vbcable")
        || lower.contains("vb-audio")
        || lower.contains("virtual cable")
        || lower.contains("cable input")
        || lower.contains("cable in 16 ch");
    let mentions_missing_or_open = lower.contains("not found")
        || lower.contains("missing")
        || lower.contains("failed to open")
        || lower.contains("timed out opening")
        || lower.contains("output device");
    mentions_vbcable && mentions_missing_or_open
}

/// Show the one-click Windows VB-Cable fallback banner whenever the receiver is
/// idle after a VB-Cable missing/open error, even if `phone_rx_mode` reverted
/// to `PlayOnPcSpeakers` from an idle prior state.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn should_show_vbcable_fallback_banner(
    phone_rx_live: bool,
    phone_rx_status: &str,
) -> bool {
    !phone_rx_live && is_vbcable_missing_or_open_error(phone_rx_status)
}

/// Human-readable Host codec label using protocol `codec_mode_name(...)`,
/// distinguishing 24-bit Lossless Studio Master when `mode == 0`.
pub(crate) fn host_codec_display_name(
    codec_mode: u8,
    quality_profile: QualityProfile,
) -> &'static str {
    if codec_mode == 0 && quality_profile == QualityProfile::StudioLossless24Bit {
        "Lossless 24-bit"
    } else {
        codec_mode_name(codec_mode)
    }
}

/// True when Broadcast is capturing All System Audio while Phone -> Speakers is
/// actively playing phone audio on PC speakers (digital/acoustic loopback risk).
pub(crate) fn is_loopback_feedback_risk(
    host_running: bool,
    all_system_audio: bool,
    phone_rx_active: bool,
    phone_rx_mode: PhoneRxRoutingMode,
) -> bool {
    host_running
        && all_system_audio
        && phone_rx_active
        && phone_rx_mode == PhoneRxRoutingMode::PlayOnPcSpeakers
}

/// Acoustic Sonar requires both Broadcast TX and inbound Phone Mic RX (Virtual Mic mode).
pub(crate) fn is_sonar_probe_ready(
    host_running: bool,
    phone_rx_active: bool,
    phone_rx_mode: PhoneRxRoutingMode,
) -> bool {
    host_running && phone_rx_active && phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum ActiveModal {
    Qr,
    Settings,
    LatencyHud,
    QuitConfirm,
}

/// Bluetooth A2DP delay reports arrive in 1 ms steps. Re-running the PipeWire
/// offset helper for every step spawns a `pactl` process and can make the
/// video offset audibly hunt. Apply the first non-zero report, reset when the
/// delay returns to zero, and otherwise ignore changes smaller than 10 ms.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn should_apply_lipsync(new_delay_ms: u16, last_delay_ms: u16) -> bool {
    if new_delay_ms == last_delay_ms {
        return false;
    }
    if new_delay_ms == 0 || last_delay_ms == 0 {
        return true;
    }
    new_delay_ms.abs_diff(last_delay_ms) >= 10
}

/// Offset the GUI must push to PipeWire this frame, or `None` when nothing
/// changed. Turning the feature off must actively clear a previously applied
/// sink offset: otherwise the last Bluetooth delay stays latched into the
/// default sink and every other audio source keeps playing behind the video.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn lipsync_offset_to_apply(
    enabled: bool,
    bt_delay_ms: u16,
    last_applied_ms: u16,
) -> Option<u16> {
    if !enabled {
        return if last_applied_ms == 0 { None } else { Some(0) };
    }
    should_apply_lipsync(bt_delay_ms, last_applied_ms).then_some(bt_delay_ms)
}

/// Format a manual lip-sync hint for Windows hosts when an active Bluetooth
/// peer adds playback delay (Windows lacks PipeWire per-sink negative video
/// offset injection).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn format_windows_bt_lipsync_hint(offset_ms: u32) -> Option<String> {
    if offset_ms == 0 {
        return None;
    }
    Some(format!(
        "VLC/mpv audio delay: -{offset_ms} ms • Enable Earbud Gaming / Low-Latency Mode or LE Audio (LC3) to reduce browser lag to ~40-60 ms."
    ))
}

/// Step-by-step VLC audio track synchronization instructions for Windows hosts
/// when a connected phone is outputting over Bluetooth.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn format_windows_bt_vlc_sync_steps(offset_ms: u32) -> Option<String> {
    if offset_ms == 0 {
        return None;
    }
    Some(format!(
        "Windows does not support automatic system-wide audio sync like Linux/PipeWire. In VLC: Tools → Track Synchronization → Audio track synchronization → set to -{offset_ms} ms (if phone latency shows {offset_ms} ms, enter -{offset_ms})."
    ))
}

/// Show the closeable Windows Bluetooth sync card when a phone reports > 40 ms
/// Bluetooth delay and the user has not dismissed it for this connection.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn should_show_windows_bt_sync_card(bt_delay_ms: u16, dismissed: bool) -> bool {
    bt_delay_ms > 40 && !dismissed
}

/// Show the closeable Windows VB-Cable onboarding card only when the user is
/// trying to use Virtual Microphone with the phone (or hit a VB-Cable error)
/// and has not dismissed the card.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn should_show_vbcable_onboarding_card(
    virtual_mic_mode: bool,
    phone_rx_status: &str,
    dismissed: bool,
) -> bool {
    !dismissed && (virtual_mic_mode || is_vbcable_missing_or_open_error(phone_rx_status))
}

/// Show the closeable no-audio-output banner when the host is live (not using
/// the built-in test tone), the OS reports no active playback/capture endpoint,
/// and the user has not dismissed the banner.
pub(crate) fn should_show_no_audio_output_banner(
    host_live: bool,
    use_test_tone: bool,
    capture_endpoint_missing: bool,
    dismissed: bool,
) -> bool {
    host_live && !use_test_tone && capture_endpoint_missing && !dismissed
}

/// Actionable guidance when a PC has no active audio output endpoint (for
/// example, a Windows desktop with no speakers or headphones plugged in).
pub(crate) fn format_no_audio_output_banner(is_windows: bool) -> &'static str {
    if is_windows {
        "No active Windows audio output device detected (no speakers/headphones plugged in). Plug in an AUX/headphone/HDMI output, or install free VB-Audio Virtual Cable and set 'CABLE Input' as your default playback device."
    } else {
        "No active Linux audio output sink detected. Enable Virtual Speaker in AudioShare Ultra to create a PipeWire/PulseAudio virtual sink with no speakers attached."
    }
}

/// Show the closeable PC-muted warning banner only when the host is live, an
/// endpoint exists, the OS master output is muted, captured audio is currently
/// silent (`host_vu_peak_pct == 0`), and the user has not dismissed the banner.
pub(crate) fn should_show_os_output_muted_banner(
    host_live: bool,
    use_test_tone: bool,
    capture_endpoint_missing: bool,
    os_output_muted: bool,
    host_vu_peak_pct: u8,
    dismissed: bool,
) -> bool {
    host_live
        && !use_test_tone
        && !capture_endpoint_missing
        && os_output_muted
        && host_vu_peak_pct == 0
        && !dismissed
}

/// Actionable guidance when the PC master output is muted while streaming.
pub(crate) fn format_os_output_muted_banner(is_windows: bool) -> &'static str {
    if is_windows {
        "PC audio output is muted — some Windows audio drivers also mute loopback capture. Unmute Windows sound (or route playback to VB-Cable 'CABLE Input') if your phone hears silence."
    } else {
        "PC default audio sink is muted — unmute it or enable Virtual Speaker if your phone hears silence."
    }
}

/// Plain-English host banner distinguishing physical Bluetooth radio or phone
/// Dolby/hardware DSP delay from Wi-Fi network latency.
pub(crate) fn format_host_hardware_delay_banner(
    bt_delay_ms: u16,
    downstream_delay_ms: u16,
    total_lipsync_ms: u16,
    auto_bt_video_lipsync: bool,
    is_linux: bool,
) -> Option<String> {
    if bt_delay_ms > 40 {
        if is_linux {
            if auto_bt_video_lipsync {
                return Some(format!(
                    "Bluetooth headset delay ({bt_delay_ms} ms — physical Bluetooth radio, not Wi-Fi lag) • Auto video lip-sync +{total_lipsync_ms} ms"
                ));
            }
            return Some(format!(
                "Bluetooth headset delay ({bt_delay_ms} ms — physical Bluetooth radio, not Wi-Fi lag)"
            ));
        }
        let bt_mode_label = if bt_delay_ms <= 65 {
            "LE/Low-Latency"
        } else {
            "A2DP"
        };
        return Some(format!(
            "Bluetooth headset delay ({bt_mode_label} {bt_delay_ms} ms — physical Bluetooth radio, not Wi-Fi lag • Total ~{total_lipsync_ms} ms)"
        ));
    }
    if downstream_delay_ms >= 120 {
        if is_linux && auto_bt_video_lipsync && total_lipsync_ms > 0 {
            return Some(format!(
                "High downstream delay ({downstream_delay_ms} ms — may include phone DSP or Wi-Fi buffering) • Auto video lip-sync +{total_lipsync_ms} ms"
            ));
        }
        return Some(format!(
            "High downstream delay ({downstream_delay_ms} ms — may include phone DSP or Wi-Fi buffering)"
        ));
    }
    if downstream_delay_ms > 40 {
        return Some(format!(
            "Phone audio hardware / Dolby DSP delay ({downstream_delay_ms} ms — physical device output, not Wi-Fi lag)"
        ));
    }
    None
}

/// Plain-English host banner for rejected handshakes (PIN/auth mismatch vs.
/// Wi-Fi issues).
pub(crate) fn format_host_rejected_handshake_banner(
    rejected: u64,
    pin_enabled: bool,
) -> Option<String> {
    if rejected == 0 {
        return None;
    }
    if pin_enabled {
        Some(format!(
            "PIN mismatch: blocked {rejected} connection attempt(s) (wrong or missing Pairing PIN — not a Wi-Fi issue). Verify PIN in Settings or re-scan QR."
        ))
    } else {
        Some(format!(
            "Blocked {rejected} connection attempt(s) — receiver may have PIN encryption ON while this PC has PIN OFF (or app version mismatch, not a Wi-Fi issue)."
        ))
    }
}

/// Plain-English host banner when a legacy v1.0.1 (`0xA4` / `ASULCTR2`) client
/// attempts to connect to this wire v3 (`0xA5` / `ASULCTR3`) host.
pub(crate) fn format_legacy_v2_mismatch_banner(mismatch_count: u64) -> Option<String> {
    if mismatch_count == 0 {
        return None;
    }
    if mismatch_count == 1 {
        Some(
            "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5)."
                .to_string(),
        )
    } else {
        Some(format!(
            "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5). ({mismatch_count} packets blocked)"
        ))
    }
}

/// Compact `ASULCTR3` rich client telemetry summary for Connected Receivers
/// and Latency Debug rows.
pub(crate) fn format_client_v3_telemetry(
    true_loss_permille: u16,
    late_drop_permille: u16,
    jitter_p95_us: u16,
    owd_gradient_ms_x10: i16,
) -> String {
    format!(
        "True Loss {:.1}% • Late Drop {:.1}% • Jitter p95 {:.1} ms • OWD {:+.1} ms",
        f32::from(true_loss_permille) / 10.0,
        f32::from(late_drop_permille) / 10.0,
        f32::from(jitter_p95_us) / 1000.0,
        f32::from(owd_gradient_ms_x10) / 10.0,
    )
}

/// Plain-English banner for UDP 65532 Phone Mic PIN/auth mismatches.
pub(crate) fn format_phone_mic_auth_banner(auth_fails: u64, pin_enabled: bool) -> Option<String> {
    if auth_fails == 0 {
        return None;
    }
    if pin_enabled {
        Some(format!(
            "PIN mismatch: {auth_fails} phone mic packet(s) rejected (not a Wi-Fi drop) — enter the same Pairing PIN on your phone."
        ))
    } else {
        Some(format!(
            "PIN mismatch: {auth_fails} encrypted phone mic packet(s) rejected (not a Wi-Fi drop) — enable PIN encryption in Settings or turn PIN off on your phone."
        ))
    }
}

/// Plain-English Receive-tab banner separating PIN/auth rejection from Wi-Fi
/// or USB stream silence.
pub(crate) fn format_client_auth_or_idle_banner(
    auth_err: u64,
    idle_secs: u16,
    pin_enabled: bool,
) -> Option<String> {
    if auth_err > 0 {
        if pin_enabled {
            return Some(format!(
                "PIN mismatch: {auth_err} packet(s) rejected (wrong Pairing PIN — not a Wi-Fi disconnect). Update PIN in Settings to match the Host."
            ));
        }
        return Some(format!(
            "PIN required: {auth_err} encrypted packet(s) rejected (not a Wi-Fi disconnect) — enable PIN encryption in Settings and enter the Host's PIN."
        ));
    }
    if idle_secs >= 3 {
        return Some(format!(
            "No audio packets from Host for {idle_secs}s — check Wi-Fi/USB link or Host broadcast status; waiting to reconnect…"
        ));
    }
    None
}

/// Plain-English Receive-tab banner distinguishing local Bluetooth or
/// Dolby/DAC hardware output delay from Wi-Fi network latency.
pub(crate) fn format_client_hardware_delay_banner(
    bt_delay_ms: u16,
    hardware_delay_ms: u16,
) -> Option<String> {
    if bt_delay_ms > 40 {
        return Some(format!(
            "Bluetooth output delay ({bt_delay_ms} ms) is physical Bluetooth radio latency, not Wi-Fi lag."
        ));
    }
    if hardware_delay_ms > 40 {
        return Some(format!(
            "Hardware / Dolby audio output delay ({hardware_delay_ms} ms) is physical device latency, not Wi-Fi lag."
        ));
    }
    None
}

pub(crate) fn format_phone_mic_listening_status(
    mode: PhoneRxRoutingMode,
    output_device_name: &str,
) -> String {
    if mode == PhoneRxRoutingMode::VirtualMicForCalls {
        #[cfg(target_os = "windows")]
        {
            return format!(
                "Listening (UDP/USB 65532) -> {output_device_name} • In Zoom/Discord/Windows select 'CABLE Output (VB-Audio Virtual Cable)' as Microphone"
            );
        }
    }
    format!("Listening (UDP/USB 65532) -> {output_device_name}")
}

/// Default pairing adapter: the first Wi-Fi/Ethernet interface. The interface
/// list sorts USB tethering first so the Android host page can surface it, but
/// a QR code containing the RNDIS address is unreachable for a phone that is
/// not plugged in.
pub(crate) fn default_qr_iface_index(interfaces: &[NetworkInterfaceInfo]) -> usize {
    interfaces
        .iter()
        .position(|i| !i.is_usb_tethering)
        .unwrap_or(0)
}

/// Refresh `interfaces` while preserving the operator's previously chosen QR
/// adapter by IP address (so plugging in a USB-tethered phone after launch,
/// which inserts at index 0, never silently switches a Wi-Fi QR code to an
/// unreachable USB RNDIS IP).
pub(crate) fn refreshed_qr_iface_index_by_ip(
    interfaces: &[NetworkInterfaceInfo],
    prev_ip: Option<std::net::IpAddr>,
    prev_idx: usize,
) -> usize {
    if let Some(ip) = prev_ip {
        if let Some(pos) = interfaces.iter().position(|i| i.ip == ip) {
            return pos;
        }
    }
    let _ = prev_idx;
    default_qr_iface_index(interfaces)
}

/// Keep the operator's chosen adapter across a refresh, falling back to the
/// Wi-Fi/LAN default only when the old index no longer exists.
#[allow(dead_code)]
pub(crate) fn refreshed_qr_iface_index(
    interfaces: &[NetworkInterfaceInfo],
    selected: usize,
) -> usize {
    if selected < interfaces.len() {
        selected
    } else {
        default_qr_iface_index(interfaces)
    }
}

/// Resolve whether the desktop client should send a pairing PIN to the target
/// host. Discovered open hosts (`use_pin = false`) must connect unencrypted
/// even when this machine's own host PIN encryption is enabled.
pub(crate) fn effective_client_pin(
    use_pin: bool,
    encryption_enabled: bool,
    pin: &str,
) -> Option<&str> {
    let trimmed = pin.trim();
    if use_pin && encryption_enabled && !trimmed.is_empty() {
        Some(trimmed)
    } else {
        None
    }
}

/// Decide whether `apply_pin_now()` should push a live session-key update to
/// `client_engine`. Only clients connected with PIN encryption
/// (`client_connected_with_pin == true`) are updated; clients connected to an
/// unencrypted discovered host keep plaintext decryption intact.
pub(crate) fn live_client_session_key_update(
    client_connected_with_pin: bool,
    key: Option<SessionKey>,
) -> Option<Option<SessionKey>> {
    client_connected_with_pin.then_some(key)
}

/// Compute the adaptive repaint interval in milliseconds (or `None` for 0 Hz idle).
/// Requests `60 ms` only when the visible tab has active meter motion
/// (`current_db > -59.5 || peak_hold_db > -59.5`); otherwise throttles to
/// `500 ms` while streaming (including DTX silence / paused Listen).
#[allow(clippy::too_many_arguments)]
pub(crate) fn adaptive_repaint_interval_ms(
    tab: WorkspaceTab,
    is_minimized: bool,
    host_active: bool,
    client_active: bool,
    phone_active: bool,
    host_meter_moving: bool,
    client_meter_moving: bool,
    phone_meter_moving: bool,
    has_toast_or_bg_task: bool,
) -> Option<u64> {
    let streaming_active = host_active || client_active || phone_active;
    if streaming_active {
        if is_minimized {
            return Some(500);
        }
        let needs_fast_repaint = match tab {
            WorkspaceTab::Broadcast => host_active && host_meter_moving,
            WorkspaceTab::Listen => client_active && client_meter_moving,
            WorkspaceTab::PhoneToPc => phone_active && phone_meter_moving,
            WorkspaceTab::Network => false,
        };
        return Some(if needs_fast_repaint { 60 } else { 500 });
    }
    if tab == WorkspaceTab::Listen && !is_minimized {
        Some(1000)
    } else if has_toast_or_bg_task && !is_minimized {
        Some(250)
    } else {
        None
    }
}

/// Throttle fast foreground meter repaints (`< 250 ms`) down to `250 ms` (4 Hz)
/// when the window is visible but unfocused (e.g. user alt-tabbed to a game or
/// browser), preserving live stats visibility while cutting idle/background
/// GPU and CPU wakeups by ~4x. Minimized/hidden windows already return `>= 500 ms`
/// or `None` from `adaptive_repaint_interval_ms`.
pub(crate) const fn apply_unfocused_repaint_throttle(
    interval_ms: Option<u64>,
    is_focused: bool,
    is_hidden_or_minimized: bool,
) -> Option<u64> {
    match interval_ms {
        Some(ms) if !is_focused && !is_hidden_or_minimized && ms < 250 => Some(250),
        other => other,
    }
}

/// Derive the idle footer repaint indicator directly from `adaptive_repaint_interval_ms()`.
pub(crate) fn format_idle_footer_repaint_label(interval_ms: Option<u64>) -> Cow<'static, str> {
    match interval_ms {
        None => Cow::Borrowed("IDLE · 0 Hz repaint"),
        Some(1000) => Cow::Borrowed("IDLE · 1 Hz scan"),
        Some(250) => Cow::Borrowed("IDLE · 4 Hz"),
        Some(ms) if ms > 0 => {
            let hz = (1000.0 / ms as f64).round().max(1.0) as u64;
            Cow::Owned(format!("IDLE · {hz} Hz"))
        }
        Some(_) => Cow::Borrowed("IDLE · 0 Hz repaint"),
    }
}

/// Format a single connected peer line for the host diagnostics clipboard report.
/// `c.hardware_delay_ms` carries the client's effective unaligned delay on the
/// wire, so display it as `eff_delay={}ms` rather than `hw={}ms`.
/// Format a single connected peer row for the Host Latency HUD.
/// `c.hardware_delay_ms` carries the client's effective unaligned delay on the
/// wire, so display it as `Eff {} ms` (matching `format_host_peer_diagnostics_line`).
pub(crate) fn format_host_peer_hud_line(c: &ConnectedClient) -> String {
    let badge = if c.is_usb { "[USB]" } else { "[Wi-Fi]" };
    format!(
        "{} {} | Loss {:.1}% | BT {} ms | Eff {} ms | Vol {}%{}",
        badge,
        c.addr,
        f32::from(c.fec_rate_permille) / 10.0,
        c.bluetooth_delay_ms,
        c.hardware_delay_ms,
        c.client_volume,
        if c.muted { " | MUTED" } else { "" }
    )
}

/// Returns `true` when Broadcast has 0 peers or Listen discovers 0 hosts for
/// at least 6 seconds, indicating probable router AP-isolation or firewall block.
pub(crate) fn should_show_ap_isolation_hint(zero_since: Option<Instant>, now: Instant) -> bool {
    zero_since
        .map(|since| now.saturating_duration_since(since) >= Duration::from_secs(6))
        .unwrap_or(false)
}

pub(crate) fn format_host_peer_diagnostics_line(c: &ConnectedClient) -> String {
    format!(
        "\nPeer    : {} usb={} loss={:.1}% true_loss={:.1}% late_drop={:.1}% jitter_p95={}us owd_grad={:+.1}ms bt={}ms eff_delay={}ms gaming={} muted={}",
        c.addr,
        c.is_usb,
        c.fec_rate_permille as f32 / 10.0,
        f32::from(c.true_loss_permille) / 10.0,
        f32::from(c.late_drop_permille) / 10.0,
        c.jitter_p95_us,
        f32::from(c.owd_gradient_ms_x10) / 10.0,
        c.bluetooth_delay_ms,
        c.hardware_delay_ms,
        c.gaming_lock,
        c.muted,
    )
}

/// Resolve the preferred output directory for 30s WAV snapshots:
/// `~/Downloads` (or `%USERPROFILE%\Downloads`) when present, falling back to
/// the user's home directory, and finally the OS temporary directory.
pub(crate) fn snapshot_export_dir() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let base = std::path::PathBuf::from(profile);
        let downloads = base.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        if base.is_dir() {
            return base;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let base = std::path::PathBuf::from(home);
        let downloads = base.join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        if base.is_dir() {
            return base;
        }
    }
    std::env::temp_dir()
}

/// Build a sanitized, timestamped `.wav` filename for a 30s audio snapshot.
pub(crate) fn build_snapshot_wav_filename(unix_secs: u64) -> String {
    format!("audioshare-snapshot-{unix_secs}.wav")
}

/// Build a sanitized, timestamped `.wav` filename with an optional collision
/// suffix (`0` => base name, `1..=999` => `-1`, `-2`, ...).
pub(crate) fn build_snapshot_wav_filename_with_suffix(unix_secs: u64, suffix: u32) -> String {
    if suffix == 0 {
        build_snapshot_wav_filename(unix_secs)
    } else {
        format!("audioshare-snapshot-{unix_secs}-{suffix}.wav")
    }
}

/// Validate and atomically write RIFF/WAVE snapshot bytes to a timestamped file
/// in `dir`, appending a bounded collision suffix (`-1`..=`-999`) so back-to-back
/// exports within the same second never silently overwrite an earlier snapshot.
/// Rejects empty or header-only (<= 44 byte) payloads cleanly without writing.
pub(crate) fn write_snapshot_wav_to_dir(
    dir: &std::path::Path,
    wav_bytes: &[u8],
    unix_secs: u64,
) -> Result<std::path::PathBuf, String> {
    use std::io::Write as _;

    const WAV_HEADER_LEN: usize = 44;
    const MAX_COLLISION_SUFFIX: u32 = 999;

    if wav_bytes.len() <= WAV_HEADER_LEN {
        return Err(
            "No audio captured yet — wait for playback before saving a 30s WAV snapshot."
                .to_string(),
        );
    }
    if &wav_bytes[0..4] != b"RIFF" || &wav_bytes[8..12] != b"WAVE" {
        return Err("Invalid WAV snapshot header.".to_string());
    }

    for suffix in 0..=MAX_COLLISION_SUFFIX {
        let path = dir.join(build_snapshot_wav_filename_with_suffix(unix_secs, suffix));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(wav_bytes) {
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("Failed to write WAV snapshot: {e}"));
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to write WAV snapshot: {e}")),
        }
    }

    Err(format!(
        "Failed to write WAV snapshot: too many snapshot files for timestamp {unix_secs}."
    ))
}

/// Status feedback text for the 1 kHz speaker role-identification ping chime.
pub(crate) fn format_ping_chime_status(role: ChannelRole) -> String {
    let role_label = match role {
        ChannelRole::Stereo => "Stereo",
        ChannelRole::LeftMono => "Left Speaker",
        ChannelRole::RightMono => "Right Speaker",
        ChannelRole::CenterDialogue => "Center Dialogue",
        ChannelRole::SurroundAmbient => "Rear Surround",
    };
    format!("1 kHz speaker ping triggered ({role_label}).")
}

/// Status feedback text for a completed or failed 30s WAV snapshot export.
/// Includes the parent directory (`parent/filename`, or full path fallback) so
/// fallback saves to home or temp directories are clearly visible.
pub(crate) fn format_snapshot_export_status(result: &Result<std::path::PathBuf, String>) -> String {
    match result {
        Ok(path) => {
            let display = match (
                path.parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str()),
                path.file_name().and_then(|n| n.to_str()),
            ) {
                (Some(parent), Some(name)) if !parent.is_empty() => format!("{parent}/{name}"),
                _ => path.display().to_string(),
            };
            format!("Saved 30s WAV snapshot: {display}")
        }
        Err(err) => format!("WAV snapshot failed: {err}"),
    }
}

/// Recommend enabling Multi-Room Group Sync whenever 2+ receivers are
/// connected while Group Sync is currently turned off.
#[inline]
pub(crate) fn should_recommend_group_sync(client_count: usize, enable_group_sync: bool) -> bool {
    client_count >= 2 && !enable_group_sync
}

/// Format the LAN/localhost HTTP URL for the zero-install WebAudio Party Listener.
/// Properly wraps bare IPv6 addresses in brackets and trims whitespace.
#[cfg(test)]
pub(crate) fn format_web_listener_url(host_ip: &str, port: u16) -> String {
    let ip = host_ip.trim();
    if ip.contains(':') && !ip.starts_with('[') {
        format!("http://[{ip}]:{port}/")
    } else {
        format!("http://{ip}:{port}/")
    }
}

/// Human-readable active browser listener pill label.
pub(crate) fn format_web_listener_client_count(count: usize) -> String {
    if count == 1 {
        "1 browser".to_string()
    } else {
        format!("{count} browsers")
    }
}

/// Live state for the OS firewall port check (`UDP 65530-65532`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirewallCheckStatus {
    Checking,
    Ok,
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    Blocked,
}

/// Format the live firewall status pill text.
pub(crate) fn format_firewall_status_pill(status: FirewallCheckStatus) -> &'static str {
    match status {
        FirewallCheckStatus::Checking => "Checking…",
        FirewallCheckStatus::Ok => "Firewall OK (UDP 65530–65532)",
        FirewallCheckStatus::Blocked => "Needs Setup / Blocked",
    }
}
