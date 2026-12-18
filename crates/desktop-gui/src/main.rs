#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod os_worker;
mod settings;
mod state;
mod tray;
mod ui_widgets;
mod vbcable;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use audioshare_client_engine::{ClientConfig, ClientEngine, ClientStartupOptions};
use audioshare_host_engine::app_routing::{list_active_audio_apps, AudioAppEntry};
use audioshare_host_engine::bt_optimization::{
    apply_automatic_video_lipsync_offset_ms, LipsyncSessionTracker,
};
use audioshare_host_engine::discovery_and_os::{
    set_os_boot_autostart, AdbUsbWatcher, DiscoveryBeacon, DiscoveryScanner, RadioLowLatencyGuard,
    VirtualSpeakerAndRadioGuard,
};
use audioshare_host_engine::virtual_mic::{PhoneMicReceiver, PhoneRxRoutingMode};
use audioshare_host_engine::{
    is_usb_subnet_ip, list_valid_host_interfaces, ConnectedClient, HostConfig, HostEngine,
    NetworkInterfaceInfo, DEFAULT_PORT, MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS,
};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::AudioSnapshotRing;
use audioshare_protocol::latency::{DESKTOP_OUTPUT_BUFFER_MS, SUBFRAME_MS};
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::sync_and_eq::{build_qr_connect_uri, ChannelRole};
use audioshare_protocol::wire::StreamPreset;
use eframe::egui;
use os_worker::BgTaskResult;
#[cfg_attr(not(test), allow(unused_imports))]
use state::{
    adaptive_repaint_interval_ms, build_snapshot_wav_filename, default_qr_iface_index,
    format_idle_footer_repaint_label,
    effective_client_pin, format_client_auth_or_idle_banner, format_client_hardware_delay_banner,
    format_client_v3_telemetry, format_host_hardware_delay_banner,
    format_host_peer_diagnostics_line, format_host_peer_hud_line,
    format_host_rejected_handshake_banner, format_legacy_v2_mismatch_banner,
    format_phone_mic_auth_banner, format_ping_chime_status, format_snapshot_export_status,
    format_windows_bt_lipsync_hint, gate_global_shortcuts, host_codec_display_name,
    is_loopback_feedback_risk, is_sonar_probe_ready, is_vbcable_missing_or_open_error,
    is_virtual_speaker_paused, lipsync_offset_to_apply, live_client_session_key_update,
    plan_virtual_speaker_toggle, refreshed_qr_iface_index, refreshed_qr_iface_index_by_ip,
    should_apply_lipsync, should_recommend_group_sync, should_show_ap_isolation_hint,
    should_show_vbcable_fallback_banner, write_snapshot_wav_to_dir, ActiveModal, GlobalShortcuts,
    VirtualSpeakerToggleAction, WorkspaceTab, DEFAULT_GROUP_SYNC_TRIM_MS,
};
use tray::{TrayAction, TrayController, TraySnapshot};
use ui_widgets as uw;
#[cfg(target_os = "windows")]
use vbcable::VBCABLE_DOWNLOAD_URL;
#[cfg_attr(not(any(target_os = "windows", test)), allow(unused_imports))]
use vbcable::{classify_vbcable_devices, VbCableOnboardingState, VbCableStatus};

fn main() -> eframe::Result<()> {
    // Write the ring-buffered diagnostics on a fatal panic before panic=abort.
    let crash_path = AudioShareApp::config_file_path().with_file_name("audioshare-ultra-crash.log");
    audioshare_protocol::diagnostics::install_crash_hook(crash_path);
    let window_icon = Arc::new(build_studio_window_icon());
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 740.0])
            .with_min_inner_size([760.0, 560.0])
            .with_icon(Arc::clone(&window_icon))
            .with_title("AudioShare Ultra — Studio Audio Routing Mesh"),
        ..Default::default()
    };

    // On Windows, wgpu's default Backends::PRIMARY includes Vulkan, which loads
    // third-party Vulkan ICDs (e.g. Intel igvk64.dll) that can segfault (0xc0000005)
    // during adapter enumeration before wgpu can fall back to DX12. Prefer native
    // DX12 (+ GL fallback) unless the user explicitly sets WGPU_BACKEND.
    #[cfg(target_os = "windows")]
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::from_env()
            .unwrap_or(eframe::wgpu::Backends::DX12 | eframe::wgpu::Backends::GL);
    }

    eframe::run_native(
        "AudioShare Ultra",
        options,
        Box::new(move |cc| {
            let app = AudioShareApp::new_with_icon(&cc.egui_ctx, Some(&window_icon));
            uw::apply_studio_theme(&cc.egui_ctx, app.dark_mode);
            Ok(Box::new(app))
        }),
    )
}

// ---------------------------------------------------------------------------
// Window / taskbar icon: "Bidirectional Studio Bridge" (Option C)
// ---------------------------------------------------------------------------

/// Brand palette shared by the master artwork, Android adaptive icon, and the
/// zero-dependency desktop window icon.
const ICON_BG_TOP: (u8, u8, u8) = (0x11, 0x18, 0x27);
const ICON_BG_BOTTOM: (u8, u8, u8) = (0x09, 0x0D, 0x16);
const ICON_BORDER: (u8, u8, u8) = (0x24, 0x30, 0x47);
const ICON_CYAN: (u8, u8, u8) = (0x38, 0xBD, 0xF8);
const ICON_BLUE: (u8, u8, u8) = (0x25, 0x63, 0xEB);
const ICON_EMERALD: (u8, u8, u8) = (0x34, 0xD3, 0x99);
const ICON_GREEN: (u8, u8, u8) = (0x05, 0x96, 0x69);
const ICON_WHITE: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);

/// Supersampling factor for the 64x64 window icon.
const ICON_SUPERSAMPLE: usize = 4;

/// Rasterizes the primary "Bidirectional Studio Bridge" mark (PC <-> Phone) as
/// RGBA data for the window and taskbar icon. The 512-unit master artwork is
/// sampled at 4x and box-filtered down, so the arcs and stereo bars stay smooth
/// at 64 px without adding an image or SVG dependency.
fn build_studio_window_icon() -> egui::IconData {
    const SIZE: usize = 64;
    const MASTER: f32 = 512.0;
    const STEP: f32 = MASTER / (SIZE * ICON_SUPERSAMPLE) as f32;

    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (mut sum_r, mut sum_g, mut sum_b, mut covered) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..ICON_SUPERSAMPLE {
                for sx in 0..ICON_SUPERSAMPLE {
                    let mx = (x * ICON_SUPERSAMPLE + sx) as f32 * STEP + STEP * 0.5;
                    let my = (y * ICON_SUPERSAMPLE + sy) as f32 * STEP + STEP * 0.5;
                    if let Some((r, g, b)) = studio_bridge_pixel(mx, my) {
                        sum_r += u32::from(r);
                        sum_g += u32::from(g);
                        sum_b += u32::from(b);
                        covered += 1;
                    }
                }
            }

            if let (Some(r), Some(g), Some(b)) = (
                sum_r.checked_div(covered),
                sum_g.checked_div(covered),
                sum_b.checked_div(covered),
            ) {
                let idx = (y * SIZE + x) * 4;
                rgba[idx] = r as u8;
                rgba[idx + 1] = g as u8;
                rgba[idx + 2] = b as u8;
                rgba[idx + 3] =
                    ((covered * 255) / (ICON_SUPERSAMPLE * ICON_SUPERSAMPLE) as u32) as u8;
            }
        }
    }

    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}

/// Resolves tray icon RGBA bytes from an already-rasterized startup `IconData`
/// when native tray icons are enabled, skipping rasterization/cloning entirely
/// when `needs_tray_icon` is `false` (e.g. Linux without `linux-tray`).
fn resolve_tray_icon_bytes<F>(
    needs_tray_icon: bool,
    shared_icon: Option<&egui::IconData>,
    fallback_rasterize: F,
) -> Option<(Vec<u8>, u32, u32)>
where
    F: FnOnce() -> egui::IconData,
{
    if !needs_tray_icon {
        return None;
    }
    match shared_icon {
        Some(icon) => Some((icon.rgba.clone(), icon.width, icon.height)),
        None => {
            let icon = fallback_rasterize();
            Some((icon.rgba, icon.width, icon.height))
        }
    }
}

/// Samples one point of the 512-unit master artwork. Returns `None` outside the
/// squircle so the icon keeps transparent corners on every desktop.
fn studio_bridge_pixel(x: f32, y: f32) -> Option<(u8, u8, u8)> {
    // Rounded-rect squircle: 16..496 with a 112-unit corner radius.
    let dx = x - 256.0;
    let dy = y - 256.0;
    let qx = dx.abs() - 128.0;
    let qy = dy.abs() - 128.0;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let edge = qx.max(qy).min(0.0) + outside - 112.0;
    if edge > 0.0 {
        return None;
    }

    // Obsidian diagonal gradient plus a 6-unit inner rim.
    let t = ((x + y) / 1024.0).clamp(0.0, 1.0);
    let mut color = lerp_rgb(ICON_BG_TOP, ICON_BG_BOTTOM, t);
    if edge > -6.0 {
        color = ICON_BORDER;
    }

    // Left transmission arc: center (220, 256), radius 140, 28-unit stroke,
    // open to the right. Round caps extend beyond both endpoints.
    let left_dx = x - 220.0;
    let left_dist = (left_dx * left_dx + (y - 256.0).powi(2)).sqrt();
    let left_ring = (left_dist - 140.0).abs() <= 14.0 && left_dx <= 0.0;
    let left_cap = (x - 220.0).powi(2) + (y - 116.0).powi(2) <= 14.0 * 14.0
        || (x - 220.0).powi(2) + (y - 396.0).powi(2) <= 14.0 * 14.0;
    if left_ring || left_cap {
        let g = gradient_t(x, y, 96.0, 128.0, 320.0, 384.0);
        color = lerp_rgb(ICON_CYAN, ICON_BLUE, g);
    }

    // Right receiver arc: center (292, 256), mirror of the left one.
    let right_dx = x - 292.0;
    let right_dist = (right_dx * right_dx + (y - 256.0).powi(2)).sqrt();
    let right_ring = (right_dist - 140.0).abs() <= 14.0 && right_dx >= 0.0;
    let right_cap = (x - 292.0).powi(2) + (y - 116.0).powi(2) <= 14.0 * 14.0
        || (x - 292.0).powi(2) + (y - 396.0).powi(2) <= 14.0 * 14.0;
    if right_ring || right_cap {
        let g = gradient_t(x, y, 192.0, 128.0, 416.0, 384.0);
        color = lerp_rgb(ICON_EMERALD, ICON_GREEN, g);
    }

    // Three stereo lock bars; the middle one is the white lossless reference.
    if inside_rounded_rect(x, y, 192.0, 208.0, 24.0, 96.0, 12.0) {
        color = ICON_CYAN;
    }
    if inside_rounded_rect(x, y, 244.0, 164.0, 24.0, 184.0, 12.0) {
        color = ICON_WHITE;
    }
    if inside_rounded_rect(x, y, 296.0, 208.0, 24.0, 96.0, 12.0) {
        color = ICON_EMERALD;
    }

    Some(color)
}

fn gradient_t(px: f32, py: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let dx = x2 - x1;
    let dy = y2 - y1;
    (((px - x1) * dx + (py - y1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0)
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let mix =
        |from: u8, to: u8| (f32::from(from) + (f32::from(to) - f32::from(from)) * t).round() as u8;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

fn inside_rounded_rect(
    px: f32,
    py: f32,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    radius: f32,
) -> bool {
    let qx = (px - (x + width * 0.5)).abs() - (width * 0.5 - radius);
    let qy = (py - (y + height * 0.5)).abs() - (height * 0.5 - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    qx.max(qy).min(0.0) + outside - radius <= 0.0
}


struct AudioShareApp {
    tab: WorkspaceTab,
    interfaces: Vec<NetworkInterfaceInfo>,
    /// Index into `interfaces` used to build the pairing QR code. Defaults to
    /// the first Wi-Fi/LAN adapter instead of the USB-RNDIS link that
    /// `list_valid_host_interfaces()` sorts first.
    selected_qr_iface_idx: usize,
    show_qr_modal: bool,
    /// QR PNG re-encoding/upload cache, keyed by the connection URI. Without
    /// this the modal re-encodes a QR at every repaint (~16 Hz while streaming).
    qr_cache: uw::QrTextureCache,
    show_settings_modal: bool,
    show_quit_confirm_modal: bool,
    show_source_picker: bool,
    pin_dirty: bool,
    host_ppm: uw::PpmMeterState,
    client_ppm: uw::PpmMeterState,
    phone_ppm: uw::PpmMeterState,
    dsp_bypass: bool,
    eq_drag_band: Option<usize>,
    client_connected_addr: Option<SocketAddr>,
    last_client_addr: Option<(SocketAddr, bool)>,
    last_remote_mode_cmd: Option<u8>,
    last_client_host_state_rev: u16,
    /// Transient banner text plus the instant it was raised. Cleared after 2.5 s.
    toast: Option<(String, Instant)>,
    /// Detached worker results (firewall / hotspot) are marshalled back here
    /// and applied from `logic()` so the UI thread never blocks.
    bg_task_tx: mpsc::Sender<BgTaskResult>,
    bg_task_rx: mpsc::Receiver<BgTaskResult>,
    firewall_task_in_flight: bool,
    firewall_probe_in_flight: bool,
    hotspot_task_in_flight: bool,
    audio_apps_task_in_flight: bool,
    app_route_task_in_flight: bool,
    app_route_session_gen: u64,
    pending_restore_all_apps: bool,
    pending_restore_deferred_module: Option<String>,
    in_flight_restore_deferred_module: Arc<std::sync::Mutex<Option<String>>>,
    phone_mic_task_in_flight: bool,
    snapshot_export_in_flight: bool,
    vbcable_scan_in_flight: bool,
    vbcable_detected_device: Option<String>,
    selected_vbcable_output: Option<String>,
    tray: TrayController,
    window_visible: bool,
    pre_mute_host_volume: u8,
    /// Set once by `shutdown_resources()` (called from `on_exit` and `Drop`) so
    /// in-flight workers tear down any newly created `PhoneMicReceiver` instead
    /// of leaking threads after the UI exits.
    shutdown_requested: Arc<AtomicBool>,
    #[cfg(target_os = "windows")]
    windows_firewall_ok: bool,
    dark_mode: bool,
    minimize_on_close: bool,
    autostart_stream_on_launch: bool,
    os_boot_autostart: bool,
    force_quit: bool,
    #[cfg(test)]
    config_save_count: std::cell::Cell<usize>,

    // Progressive Disclosure Drawer States ("Simple First, Complex When Needed")
    host_pro_codec_open: bool,
    client_manual_ip_open: bool,

    // Host State
    host_engine: Option<HostEngine>,
    beacon: Option<DiscoveryBeacon>,
    /// Shared with the live beacon so a PIN toggle immediately changes the
    /// advertised `enc` bit without restarting the host.
    beacon_encrypted: Arc<AtomicBool>,
    adb_watcher: Option<AdbUsbWatcher>,
    os_guard: Option<VirtualSpeakerAndRadioGuard>,
    radio_guard: Option<RadioLowLatencyGuard>,
    stream_preset: StreamPreset,
    quality_profile: QualityProfile,
    prefer_opus: bool,
    target_bitrate_kbps: u16,
    usb_low_latency_pacing: bool,
    enable_smart_dtx: bool,
    enable_virtual_speaker: bool,
    enable_volume_mirror: bool,
    auto_bt_video_lipsync: bool,
    manual_lipsync_trim_ms: i16,
    enable_group_sync: bool,
    group_sync_trim_ms: u16,
    lipsync_tracker: LipsyncSessionTracker,
    broadcast_zero_peers_since: Option<Instant>,
    listen_zero_hosts_since: Option<Instant>,
    host_master_volume: u8,
    use_test_tone: bool,
    host_status_msg: String,
    last_rate_calc: Instant,
    prev_bytes_sent: u64,
    prev_pkts_sent: u64,
    live_kbps: u32,
    live_pps: u32,

    // 1-Hop Wi-Fi Direct SoftAP State
    direct_hotspot_active: bool,
    hotspot_ssid: String,
    hotspot_pass: String,
    hotspot_config_dirty: bool,
    hotspot_status: String,

    // Security, Per-App & Bidirectional Mic State
    enable_pin_encryption: bool,
    pairing_pin: String,
    audio_apps: Vec<AudioAppEntry>,
    selected_app_idx: Option<usize>,
    app_route_status: String,
    phone_mic_receiver: Option<PhoneMicReceiver>,
    phone_rx_mode: PhoneRxRoutingMode,
    phone_rx_rnnoise: bool,
    phone_rx_ptt_mode: bool,
    phone_rx_ptt_active: bool,
    phone_rx_status: String,

    // Client & Studio DSP State
    /// `None` in the side-effect-free test instance (no UDP bind). Started in
    /// `new()` before the first frame is drawn.
    scanner: Option<DiscoveryScanner>,
    client_engine: Option<ClientEngine>,
    client_connected_with_pin: bool,
    manual_server_ip: String,
    preamp_gain_db: f32,
    eq_bass_db: f32,
    eq_presence_db: f32,
    eq_treble_db: f32,
    channel_role: ChannelRole,
    binaural_crossfeed: bool,
    night_mode_drc: bool,
    measured_sonar_ms: Option<f32>,
    measured_sonar_at: Option<Instant>,
    last_sonar_pair: (u64, u64),
    latency_debug: bool,
    gaming_hard_lock: bool,
    usb_buffer_mode: bool,
    drift_history: VecDeque<f32>,
    /// Fixed-rate (100 ms) oscilloscope sampling clock, driven from `logic()`
    /// rather than from render code (which ran at an arbitrary frame rate).
    last_drift_sample: Instant,
    client_status_msg: String,
}


fn format_channel_check_status(role: ChannelRole) -> String {
    match role {
        ChannelRole::Stereo => "Channel Check: Stereo (dual-pulse 660 -> 880 Hz L+R)".to_string(),
        ChannelRole::LeftMono => "Channel Check: Left (single-pulse 523 Hz L-only)".to_string(),
        ChannelRole::RightMono => "Channel Check: Right (double-pulse 659 Hz R-only)".to_string(),
        ChannelRole::CenterDialogue => {
            "Channel Check: Center (triple-pulse 784 Hz L+R)".to_string()
        }
        ChannelRole::SurroundAmbient => {
            "Channel Check: Surround (alternating L/R 440 -> 554 Hz sweep)".to_string()
        }
    }
}

impl AudioShareApp {
    /// Side-effect-free construction shared by `new()` and the config unit
    /// tests. Deliberately does **not** enumerate NICs, bind the discovery UDP
    /// socket, read the on-disk config, or auto-start the host engine — tests
    /// that call this get a deterministic clean slate.
    fn blank() -> Self {
        let (bg_task_tx, bg_task_rx) = mpsc::channel();
        Self {
            tab: WorkspaceTab::Broadcast,
            interfaces: Vec::new(),
            selected_qr_iface_idx: 0,
            show_qr_modal: false,
            qr_cache: uw::QrTextureCache::default(),
            show_settings_modal: false,
            show_quit_confirm_modal: false,
            show_source_picker: false,
            pin_dirty: false,
            host_ppm: uw::PpmMeterState::default(),
            client_ppm: uw::PpmMeterState::default(),
            phone_ppm: uw::PpmMeterState::default(),
            dsp_bypass: false,
            eq_drag_band: None,
            client_connected_addr: None,
            last_client_addr: None,
            last_remote_mode_cmd: None,
            last_client_host_state_rev: 0,
            toast: None,
            bg_task_tx,
            bg_task_rx,
            firewall_task_in_flight: false,
            firewall_probe_in_flight: false,
            hotspot_task_in_flight: false,
            audio_apps_task_in_flight: false,
            app_route_task_in_flight: false,
            app_route_session_gen: 0,
            pending_restore_all_apps: false,
            pending_restore_deferred_module: None,
            in_flight_restore_deferred_module: Arc::new(std::sync::Mutex::new(None)),
            phone_mic_task_in_flight: false,
            snapshot_export_in_flight: false,
            vbcable_scan_in_flight: false,
            vbcable_detected_device: None,
            selected_vbcable_output: None,
            tray: TrayController::noop(),
            window_visible: true,
            pre_mute_host_volume: 100,
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            #[cfg(target_os = "windows")]
            windows_firewall_ok: true,
            dark_mode: true,
            minimize_on_close: true,
            autostart_stream_on_launch: false,
            os_boot_autostart: false,
            force_quit: false,
            #[cfg(test)]
            config_save_count: std::cell::Cell::new(0),
            host_pro_codec_open: false,
            client_manual_ip_open: true,
            host_engine: None,
            beacon: None,
            adb_watcher: None,
            os_guard: None,
            radio_guard: None,
            stream_preset: StreamPreset::Balanced,
            quality_profile: QualityProfile::SmartAuto,
            prefer_opus: true,
            target_bitrate_kbps: 256,
            usb_low_latency_pacing: false,
            enable_smart_dtx: true,
            enable_virtual_speaker: false,
            enable_volume_mirror: false,
            auto_bt_video_lipsync: true,
            manual_lipsync_trim_ms: 0,
            enable_group_sync: false,
            group_sync_trim_ms: DEFAULT_GROUP_SYNC_TRIM_MS,
            lipsync_tracker: LipsyncSessionTracker::new(),
            broadcast_zero_peers_since: None,
            listen_zero_hosts_since: None,
            host_master_volume: 100,
            use_test_tone: false,
            host_status_msg: "Ready to broadcast 48 kHz studio audio.".into(),
            last_rate_calc: Instant::now(),
            prev_bytes_sent: 0,
            prev_pkts_sent: 0,
            live_kbps: 0,
            live_pps: 0,
            direct_hotspot_active: false,
            hotspot_ssid: "AudioShare_5G".into(),
            hotspot_pass: "audioshare88".into(),
            hotspot_config_dirty: false,
            hotspot_status: "Router LAN Mode (Standard)".into(),
            enable_pin_encryption: false,
            beacon_encrypted: Arc::new(AtomicBool::new(false)),
            pairing_pin: "4829".into(),
            audio_apps: Vec::new(),
            selected_app_idx: None,
            app_route_status: "Capturing Full System Audio".into(),
            phone_mic_receiver: None,
            phone_rx_mode: PhoneRxRoutingMode::VirtualMicForCalls,
            phone_rx_rnnoise: false,
            phone_rx_ptt_mode: false,
            phone_rx_ptt_active: false,
            phone_rx_status: "Stopped — click Start Phone Receiver, then enable Share Phone Microphone on your phone.".into(),
            scanner: None,
            client_engine: None,
            client_connected_with_pin: false,
            manual_server_ip: format!("127.0.0.1:{}", DEFAULT_PORT),
            preamp_gain_db: 0.0,
            eq_bass_db: 0.0,
            eq_presence_db: 0.0,
            eq_treble_db: 0.0,
            channel_role: ChannelRole::Stereo,
            binaural_crossfeed: false,
            night_mode_drc: false,
            measured_sonar_ms: None,
            measured_sonar_at: None,
            last_sonar_pair: (0, 0),
            latency_debug: false,
            gaming_hard_lock: false,
            usb_buffer_mode: false,
            drift_history: VecDeque::from(vec![0.0; 120]),
            last_drift_sample: Instant::now(),
            client_status_msg: "Idle. Select a discovered host or enter IP.".into(),
        }
    }

    fn new_with_icon(ctx: &egui::Context, shared_icon: Option<&egui::IconData>) -> Self {
        let mut app = Self::blank();
        app.interfaces = list_valid_host_interfaces();
        app.selected_qr_iface_idx = default_qr_iface_index(&app.interfaces);
        {
            app.audio_apps_task_in_flight = true;
            let tx = app.bg_task_tx.clone();
            let ctx_clone = ctx.clone();
            std::thread::spawn(move || {
                let apps = list_active_audio_apps();
                let _ = tx.send(BgTaskResult::AudioApps { apps });
                ctx_clone.request_repaint();
            });
        }
        app.scanner = Some(DiscoveryScanner::start());
        app.tray = if let Some((rgba, width, height)) = resolve_tray_icon_bytes(
            TrayController::needs_native_icon(),
            shared_icon,
            build_studio_window_icon,
        ) {
            TrayController::new(ctx, rgba, width, height)
        } else {
            TrayController::noop()
        };
        #[cfg(target_os = "windows")]
        {
            // Probe PowerShell/netsh and VB-Cable off the UI thread so cold launch stays <50 ms.
            app.dispatch_firewall_probe(Some(ctx));
            app.dispatch_vbcable_scan(ctx);
        }
        if Self::config_file_path().exists() {
            app.load_persistent_config();
        } else {
            app.pairing_pin = Self::generate_initial_pairing_pin();
        }
        let launched_via_autostart = std::env::args().any(|a| a == "--autostart");
        if app.autostart_stream_on_launch || launched_via_autostart {
            app.toggle_host(Some(ctx));
        }
        app
    }

    /// Generate a 6-digit OS-CSPRNG-seeded PIN for first-run installs so no
    /// two machines share a static default PIN on public/campus Wi-Fi.
    ///
    /// `RandomState::new()` seeds its SipHash-1-3 keys from the OS random
    /// source (`hashmap_random_keys`); the process ID is the hashed payload.
    fn generate_initial_pairing_pin() -> String {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let mut h = RandomState::new().build_hasher();
        h.write_u64(std::process::id() as u64);
        format!("{:06}", 100_000 + (h.finish() % 900_000))
    }

    #[cfg(test)]
    fn test_instance() -> Self {
        Self::blank()
    }


    fn refresh_interfaces_preserving_qr(&mut self) {
        let prev_ip = self
            .interfaces
            .get(self.selected_qr_iface_idx)
            .map(|i| i.ip);
        self.interfaces = list_valid_host_interfaces();
        self.selected_qr_iface_idx = refreshed_qr_iface_index_by_ip(
            &self.interfaces,
            prev_ip,
            self.selected_qr_iface_idx,
        );
    }

    fn toggle_host(&mut self, ctx: Option<&egui::Context>) {
        if let Some(mut host) = self.host_engine.take() {
            host.stop();
            if self.lipsync_tracker.should_apply(0) {
                apply_automatic_video_lipsync_offset_ms(0);
            }
            self.broadcast_zero_peers_since = None;
            self.app_route_session_gen = self.app_route_session_gen.wrapping_add(1);
            if self.selected_app_idx.is_some() || self.app_route_task_in_flight {
                let deferred_module = self
                    .os_guard
                    .as_mut()
                    .and_then(|g| g.disable_virtual_speaker_deferred_unload());
                self.dispatch_restore_all_apps_then_unload(ctx, deferred_module);
            }
            self.measured_sonar_ms = None;
            self.measured_sonar_at = None;
            self.prev_bytes_sent = 0;
            self.prev_pkts_sent = 0;
            self.live_kbps = 0;
            self.live_pps = 0;
            self.host_ppm.reset();
            self.beacon = None;
            self.adb_watcher = None;
            self.os_guard = None;
            self.host_status_msg = "Host stopped.".into();
        } else {
            if self.pin_dirty {
                self.apply_pin_now();
            }
            self.refresh_interfaces_preserving_qr();
            let cfg = HostConfig {
                bind_port: DEFAULT_PORT,
                subframes_per_packet: if self.usb_low_latency_pacing { 1 } else { 2 },
                use_test_tone: self.use_test_tone,
                enable_smart_dtx: self.enable_smart_dtx,
            };

            let guard = VirtualSpeakerAndRadioGuard::acquire(self.enable_virtual_speaker);
            let effective_pin = if self.enable_pin_encryption && !self.pairing_pin.trim().is_empty()
            {
                Some(self.pairing_pin.trim())
            } else {
                None
            };

            match HostEngine::start_with_pin(cfg, vec![], effective_pin) {
                Ok(engine) => {
                    engine
                        .telemetry
                        .stream_preset
                        .store(self.stream_preset.as_u8(), Ordering::Relaxed);
                    engine
                        .telemetry
                        .host_gaming_lock
                        .store(self.gaming_hard_lock, Ordering::Relaxed);
                    engine
                        .telemetry
                        .quality_profile
                        .store(self.quality_profile as u8, Ordering::Relaxed);
                    engine
                        .telemetry
                        .prefer_opus
                        .store(self.prefer_opus, Ordering::Relaxed);
                    engine
                        .telemetry
                        .target_bitrate_kbps
                        .store(self.target_bitrate_kbps, Ordering::Relaxed);
                    engine
                        .telemetry
                        .effective_bitrate_kbps
                        .store(self.target_bitrate_kbps, Ordering::Relaxed);
                    engine
                        .telemetry
                        .enable_group_sync
                        .store(self.enable_group_sync, Ordering::Relaxed);
                    engine
                        .telemetry
                        .manual_group_sync_trim_ms
                        .store(self.group_sync_trim_ms, Ordering::Relaxed);
                    engine
                        .telemetry
                        .host_volume
                        .store(self.host_master_volume, Ordering::Relaxed);
                    engine
                        .telemetry
                        .set_manual_lipsync_trim_ms(self.manual_lipsync_trim_ms);
                    engine
                        .telemetry
                        .set_volume_mirror_enabled(self.enable_volume_mirror);
                    engine
                        .telemetry
                        .set_virtual_speaker_active(false);
                    self.os_guard = Some(guard);
                    // The beacon reads this atomic on every advertisement, so
                    // apply_pin_now can flip `enc` live without a restart.
                    self.beacon_encrypted.store(
                        effective_pin.is_some(),
                        Ordering::Relaxed,
                    );
                    self.beacon = Some(DiscoveryBeacon::start_with_telemetry(
                        DEFAULT_PORT,
                        "PC-AudioShare-Ultra".into(),
                        Arc::clone(&self.beacon_encrypted),
                        Arc::clone(&engine.telemetry),
                    ));
                    self.adb_watcher = Some(AdbUsbWatcher::start(DEFAULT_PORT));
                    self.host_engine = Some(engine);
                    self.prev_bytes_sent = 0;
                    self.prev_pkts_sent = 0;
                    self.last_rate_calc = Instant::now();
                    self.host_status_msg =
                        "Broadcasting 48 kHz Studio Audio + [N-1]/[N-2] FEC".into();
                    #[cfg(target_os = "windows")]
                    self.dispatch_firewall_probe(ctx);
                    #[cfg(not(target_os = "windows"))]
                    let _ = ctx;
                }
                Err(e) => {
                    self.host_status_msg = format!("Error: {}", e);
                }
            }
        }
    }

    fn disconnect_client(&mut self) {
        if let Some(mut c) = self.client_engine.take() {
            c.stop();
        }
        self.client_connected_with_pin = false;
        self.client_connected_addr = None;
        self.last_remote_mode_cmd = None;
        self.last_client_host_state_rev = 0;
        self.client_ppm.reset();
    }

    fn connect_client(&mut self, addr: SocketAddr, use_pin: bool) {
        if self.pin_dirty {
            self.apply_pin_now();
        }
        self.disconnect_client();
        self.drift_history = VecDeque::from(vec![0.0; 120]);
        let cfg = ClientConfig {
            server_addr: addr,
            target_buffer_subframes: if self.usb_buffer_mode { 2.0 } else { 3.5 },
            preamp_gain_db: if self.dsp_bypass { 0.0 } else { self.preamp_gain_db },
            dolby_effects: false,
        };
        let startup_options = self.build_client_startup_options();
        let pin_opt = effective_client_pin(use_pin, self.enable_pin_encryption, &self.pairing_pin);
        match ClientEngine::connect_with_options(cfg, pin_opt, 0, startup_options) {
            Ok(engine) => {
                self.client_engine = Some(engine);
                self.client_connected_with_pin = pin_opt.is_some();
                self.client_connected_addr = Some(addr);
                self.last_client_addr = Some((addr, use_pin));
                self.client_status_msg = format!("Connected to {} (Zero-Jitter Lock Active)", addr);
            }
            Err(e) => {
                self.client_connected_with_pin = false;
                self.client_connected_addr = None;
                self.client_status_msg = format!("Connection error: {}", e);
            }
        }
    }

    fn build_client_startup_options(&self) -> ClientStartupOptions {
        let (bass, pres, treb) = if self.dsp_bypass {
            (0.0, 0.0, 0.0)
        } else {
            (self.eq_bass_db, self.eq_presence_db, self.eq_treble_db)
        };
        // Connect host-authoritatively: never push stale local stream_preset,
        // quality_profile, bitrate, or gaming_hard_lock onto a remote host on
        // join. The host immediately sends ASULHST3 and any explicit mid-session
        // UI change still updates the host live.
        ClientStartupOptions {
            eq_bass_db_tenths: (bass * 10.0).round() as i32,
            eq_presence_db_tenths: (pres * 10.0).round() as i32,
            eq_treble_db_tenths: (treb * 10.0).round() as i32,
            channel_role: self.channel_role as u8,
            enable_binaural_crossfeed: !self.dsp_bypass && self.binaural_crossfeed,
            enable_night_mode: !self.dsp_bypass && self.night_mode_drc,
            gaming_mode_hard_lock: false,
            latency_preset: StreamPreset::Balanced,
            ..ClientStartupOptions::default()
        }
    }

    #[inline]
    fn quality_profile_to_remote_mode_cmd(profile: QualityProfile) -> u8 {
        (profile as u8).saturating_add(1)
    }

    fn apply_client_host_synced_state(&mut self, packed: u64) -> bool {
        self.apply_client_host_synced_state_with_host_active(packed, self.host_engine.is_some())
    }

    fn apply_client_host_synced_state_with_host_active(
        &mut self,
        packed: u64,
        host_active: bool,
    ) -> bool {
        if host_active {
            return false;
        }
        if packed == 0 {
            if self.last_client_host_state_rev != 0 {
                self.last_client_host_state_rev = 0;
                self.last_remote_mode_cmd = None;
            }
            return false;
        }
        let rev = ((packed >> 16) & 0xFFFF) as u16;
        if rev == 0 || rev == self.last_client_host_state_rev {
            return false;
        }
        self.last_client_host_state_rev = rev;
        let preset = StreamPreset::from_u8((packed & 0x0F) as u8);
        let profile = QualityProfile::from_u8(((packed >> 4) & 0x0F) as u8);
        let gaming_lock = ((packed >> 12) & 1) != 0;
        self.stream_preset = preset;
        self.quality_profile = profile;
        self.gaming_hard_lock = gaming_lock;
        self.usb_low_latency_pacing = matches!(preset, StreamPreset::Gaming);
        self.last_remote_mode_cmd = Some(Self::quality_profile_to_remote_mode_cmd(profile));
        true
    }

    /// Synchronize local GUI host controls from `HostTelemetry`, updating
    /// `usb_low_latency_pacing` / `configured_subframes_per_packet` ONLY on
    /// actual `StreamPreset` transitions (never on `QualityProfile` changes alone).
    fn sync_host_telemetry_controls(&mut self, telemetry: &audioshare_host_engine::HostTelemetry) {
        let telemetry_profile =
            QualityProfile::from_u8(telemetry.quality_profile.load(Ordering::Relaxed));
        let telemetry_preset =
            StreamPreset::from_u8(telemetry.stream_preset.load(Ordering::Relaxed));
        let telemetry_gaming_lock = telemetry.host_gaming_lock.load(Ordering::Relaxed);
        let preset_changed = telemetry_preset != self.stream_preset;
        if telemetry_profile != self.quality_profile
            || preset_changed
            || telemetry_gaming_lock != self.gaming_hard_lock
        {
            self.quality_profile = telemetry_profile;
            self.stream_preset = telemetry_preset;
            self.gaming_hard_lock = telemetry_gaming_lock;
            if preset_changed {
                let next_usb_ll = matches!(telemetry_preset, StreamPreset::Gaming);
                if self.usb_low_latency_pacing != next_usb_ll {
                    self.usb_low_latency_pacing = next_usb_ll;
                    telemetry
                        .configured_subframes_per_packet
                        .store(if next_usb_ll { 1 } else { 2 }, Ordering::Relaxed);
                }
            }
        }
    }

    fn sync_client_dsp_atomics(&self, c: &ClientEngine) {
        self.sync_client_dsp_atomics_to_telemetry(&c.telemetry);
    }

    fn sync_client_dsp_atomics_to_telemetry(
        &self,
        telemetry: &audioshare_client_engine::ClientTelemetry,
    ) {
        let (pre, bass, pres, treb) = if self.dsp_bypass {
            (0.0, 0.0, 0.0, 0.0)
        } else {
            (
                self.preamp_gain_db,
                self.eq_bass_db,
                self.eq_presence_db,
                self.eq_treble_db,
            )
        };
        telemetry
            .preamp_gain_db_tenths
            .store((pre * 10.0).round() as i32, Ordering::Relaxed);
        telemetry
            .eq_bass_db_tenths
            .store((bass * 10.0).round() as i32, Ordering::Relaxed);
        telemetry
            .eq_presence_db_tenths
            .store((pres * 10.0).round() as i32, Ordering::Relaxed);
        telemetry
            .eq_treble_db_tenths
            .store((treb * 10.0).round() as i32, Ordering::Relaxed);
        telemetry
            .channel_role
            .store(self.channel_role as u8, Ordering::Relaxed);
        telemetry
            .enable_binaural_crossfeed
            .store(!self.dsp_bypass && self.binaural_crossfeed, Ordering::Relaxed);
        telemetry
            .enable_night_mode
            .store(!self.dsp_bypass && self.night_mode_drc, Ordering::Relaxed);
        telemetry
            .gaming_mode_hard_lock
            .store(self.gaming_hard_lock, Ordering::Relaxed);
    }

    /// Apply a 1-click [`StreamPreset`] across Host, Client, and persisted UI state.
    fn apply_stream_preset(&mut self, preset: StreamPreset) {
        self.stream_preset = preset;
        self.quality_profile = preset.default_quality_profile();
        self.gaming_hard_lock = preset.enables_gaming_lock();
        self.usb_low_latency_pacing = matches!(preset, StreamPreset::Gaming);

        if let Some(ref host) = self.host_engine {
            host.telemetry
                .stream_preset
                .store(self.stream_preset.as_u8(), Ordering::Relaxed);
            host.telemetry
                .host_gaming_lock
                .store(self.gaming_hard_lock, Ordering::Relaxed);
            host.telemetry
                .quality_profile
                .store(self.quality_profile as u8, Ordering::Relaxed);
            host.telemetry.configured_subframes_per_packet.store(
                if self.usb_low_latency_pacing { 1 } else { 2 },
                Ordering::Relaxed,
            );
        }
        if let Some(ref client) = self.client_engine {
            client.set_stream_preset(preset);
            self.last_remote_mode_cmd = Some(Self::quality_profile_to_remote_mode_cmd(
                preset.default_quality_profile(),
            ));
        }
    }

    /// Keep `stream_preset` (and 1-subframe pacing / gaming lock) synchronized
    /// when `QualityProfile` changes locally or via remote host telemetry.
    fn sync_stream_preset_from_quality_profile(&mut self, profile: QualityProfile) {
        let prev = self.stream_preset;
        let next = match profile {
            QualityProfile::SmartAuto | QualityProfile::MaxStability24Ghz => StreamPreset::Balanced,
            QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => {
                StreamPreset::Audiophile
            }
            QualityProfile::LowLatencyCompressed => {
                if self.gaming_hard_lock {
                    StreamPreset::Gaming
                } else {
                    StreamPreset::Balanced
                }
            }
        };
        self.stream_preset = next;
        if prev == StreamPreset::Gaming && next != StreamPreset::Gaming {
            self.gaming_hard_lock = false;
            self.usb_low_latency_pacing = false;
            if let Some(ref host) = self.host_engine {
                host.telemetry
                    .configured_subframes_per_packet
                    .store(2, Ordering::Relaxed);
            }
        }
        if let Some(ref host) = self.host_engine {
            host.telemetry
                .stream_preset
                .store(self.stream_preset.as_u8(), Ordering::Relaxed);
            host.telemetry
                .host_gaming_lock
                .store(self.gaming_hard_lock, Ordering::Relaxed);
        }
    }

    /// Synchronize `host.telemetry.host_gaming_lock` on every toggle, and demote
    /// `StreamPreset::Gaming` when the user explicitly toggles Gaming Hard Lock
    /// OFF so reconnecting does not silently re-enable it.
    fn on_gaming_hard_lock_toggled(&mut self) {
        let host_tel = self.host_engine.as_ref().map(|h| Arc::clone(&h.telemetry));
        self.apply_gaming_hard_lock_toggle_with_host(host_tel.as_deref());
    }

    fn apply_gaming_hard_lock_toggle_with_host(
        &mut self,
        host_telemetry: Option<&audioshare_host_engine::HostTelemetry>,
    ) {
        let demote_gaming = !self.gaming_hard_lock && self.stream_preset == StreamPreset::Gaming;
        if demote_gaming {
            self.stream_preset = StreamPreset::Balanced;
            self.usb_low_latency_pacing = false;
        }
        if let Some(host_tel) = host_telemetry {
            host_tel
                .host_gaming_lock
                .store(self.gaming_hard_lock, Ordering::Relaxed);
            if demote_gaming {
                host_tel
                    .stream_preset
                    .store(self.stream_preset.as_u8(), Ordering::Relaxed);
                host_tel
                    .configured_subframes_per_packet
                    .store(2, Ordering::Relaxed);
            }
        }
        if demote_gaming {
            if let Some(ref client) = self.client_engine {
                client.set_stream_preset(StreamPreset::Balanced);
                self.last_remote_mode_cmd = Some(Self::quality_profile_to_remote_mode_cmd(
                    StreamPreset::Balanced.default_quality_profile(),
                ));
            }
        }
    }

    /// Render the compact 3-button Balanced / Gaming / Audiophile preset strip.
    fn render_stream_preset_strip(&mut self, ui: &mut egui::Ui, id_salt: &str) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Preset")
                    .size(11.5)
                    .strong()
                    .color(p.muted_text),
            );
            ui.label(
                egui::RichText::new(match self.stream_preset {
                    StreamPreset::Balanced => "Adaptive Wi-Fi · Smart Auto",
                    StreamPreset::Gaming => "Ultra-Low Latency · 5 ms Lock",
                    StreamPreset::Audiophile => "Bit-Exact Studio Lossless",
                })
                .size(11.0)
                .color(p.muted_text),
            );
        });
        ui.add_space(4.0);
        let presets = [
            ("Balanced", "Smart Auto"),
            ("Gaming", "Low Latency"),
            ("Audiophile", "Lossless"),
        ];
        if let Some(chosen) = uw::segmented_mode_bar(
            ui,
            dark,
            usize::from(self.stream_preset.as_u8()),
            &presets,
            egui::Id::unique(id_salt),
        ) {
            let next = StreamPreset::from_u8(chosen as u8);
            self.apply_stream_preset(next);
            self.save_persistent_config();
            self.show_toast(format!("Preset switched to {}", next.label()));
        }
    }

    // ---------------------------------------------------------------------
    // Transient feedback + PIN plumbing (widget primitives live in
    // `ui_widgets`).
    // ---------------------------------------------------------------------

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn trigger_client_ping_chime(&mut self) -> bool {
        let Some(ref client) = self.client_engine else {
            return false;
        };
        client.trigger_ping_chime();
        let msg = format_ping_chime_status(self.channel_role);
        self.client_status_msg = msg.clone();
        self.show_toast(msg);
        true
    }

    fn trigger_client_channel_check(&mut self) -> bool {
        let Some(ref client) = self.client_engine else {
            return false;
        };
        client.trigger_channel_check();
        let msg = format_channel_check_status(self.channel_role);
        self.client_status_msg = msg.clone();
        self.show_toast(msg);
        true
    }


    /// Push the current PIN setting into every live engine at once.
    fn apply_pin_now(&mut self) {
        self.pairing_pin = self.pairing_pin.trim().to_string();
        if self.pairing_pin.is_empty() {
            // Keep the UI switch truthful: an empty PIN disables encryption.
            self.enable_pin_encryption = false;
        }
        let pin = if self.enable_pin_encryption && !self.pairing_pin.is_empty() {
            Some(self.pairing_pin.as_str())
        } else {
            None
        };

        // Derive the expensive PBKDF2 key exactly ONCE on this UI thread and
        // share the resulting pre-keyed SessionKey (Clone) with all three engines.
        // The old path called set_encryption_pin() three times, re-running 65,536
        // PBKDF2 rounds per engine (~3x) on every PIN apply.
        let key = pin.map(|p| {
            let mut derived = SessionKey::from_pin(p);
            // Fresh nonce salt so a live re-apply never reuses a keystream.
            derived.rotate_session_salt();
            derived
        });
        if let Some(ref host) = self.host_engine {
            host.set_session_key(key.clone());
        }
        if let Some(ref client) = self.client_engine {
            if let Some(client_key) =
                live_client_session_key_update(self.client_connected_with_pin, key.clone())
            {
                client.set_session_key(client_key);
            }
        }
        if let Some(ref mic) = self.phone_mic_receiver {
            mic.set_session_key(key);
        }
        // Advertise the new state on the very next beacon without restarting
        // the host/beacon thread.
        self.beacon_encrypted.store(pin.is_some(), Ordering::Relaxed);
        self.pin_dirty = false;
        self.save_persistent_config();
        self.show_toast(if pin.is_some() {
            "PIN encryption active"
        } else {
            "PIN encryption disabled"
        });
    }
}

impl eframe::App for AudioShareApp {
    /// Runs every frame AND while the window is hidden in the tray (no GPU pass).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Apply results from detached firewall / hotspot workers. This must run
        // in logic() (not in a render closure) so a background UAC prompt never
        // blocks the UI and its toast shows up on the very next frame.
        self.drain_bg_tasks(ctx);

        // Drain native system tray actions and mirror them into the main app state.
        let tray_actions = self.tray.poll_actions();
        for action in tray_actions {
            self.apply_tray_action(action, Some(ctx));
        }

        // Expire the transient toast banner after 2.5 seconds.
        if let Some((_, created)) = &self.toast {
            if created.elapsed() >= Duration::from_millis(2500) {
                self.toast = None;
            }
        }

        let is_minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        // Only intercept close-to-minimize while the window is visible; if the
        // window is already hidden in the tray or minimized, let OS/session or
        // taskbar close requests exit cleanly instead of swallowing the close.
        if ctx.input(|i| i.viewport().close_requested())
            && self.should_intercept_close_to_background(is_minimized)
        {
            self.release_ptt_if_active();
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.tray.is_native_active() {
                self.window_visible = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        // Surface asynchronous Windows per-app process-loopback failures or
        // isolated-process exits immediately instead of claiming isolation.
        if let Some(err) = audioshare_host_engine::app_routing::take_windows_app_isolation_error() {
            self.selected_app_idx = None;
            self.app_route_status = err.clone();
            self.show_toast(err);
        }

        let is_hidden_or_minimized = self.is_hidden_or_minimized(is_minimized);
        if self.should_release_ptt_in_logic(is_hidden_or_minimized, ctx.input(|i| i.focused)) {
            self.release_ptt_if_active();
        }

        // Event-driven repaint: 0 Hz on the idle Host tab (no GPU/CPU burn),
        // ~16 Hz while streaming for smooth VU/oscilloscope, 1 Hz while the
        // Receive tab scans LAN beacons, 2 Hz while hidden/minimized, and
        // 4 Hz while a toast is visible so it expires promptly.
        // Only scan LAN/USB beacons while the Receive tab is visible.
        if let Some(ref scanner) = self.scanner {
            scanner.set_paused(self.tab != WorkspaceTab::Listen || is_hidden_or_minimized);
            let listen_idle_empty = self.tab == WorkspaceTab::Listen
                && !is_hidden_or_minimized
                && self.client_engine.is_none()
                && scanner.discovered_hosts().is_empty();
            if listen_idle_empty {
                self.listen_zero_hosts_since.get_or_insert_with(Instant::now);
            } else {
                self.listen_zero_hosts_since = None;
            }
        } else {
            self.listen_zero_hosts_since = None;
        }
        // Hold low-latency Wi-Fi radio guard during Listen / Phone -> PC when
        // Host `os_guard` is not already holding it; release when idle.
        let need_radio_guard = self.os_guard.is_none()
            && (self.client_engine.is_some() || self.phone_mic_receiver.is_some());
        if need_radio_guard {
            if self.radio_guard.is_none() {
                self.radio_guard = Some(RadioLowLatencyGuard::acquire());
            }
        } else {
            self.radio_guard = None;
        }

        // Drive all 3 calibrated PPM meters from live engine VU atomics
        // (zero fake telemetry; decays/resets cleanly when streams are stopped).
        let dt_secs = ctx.input(|i| i.stable_dt).clamp(0.001, 0.25);
        if let Some(ref host) = self.host_engine {
            let vu = host.telemetry.host_vu_peak_pct.load(Ordering::Relaxed);
            self.host_ppm.update(vu, true, dt_secs);
        } else {
            self.host_ppm.update(0, false, dt_secs);
        }
        if let Some(ref client) = self.client_engine {
            let vu = client.telemetry.client_vu_peak_pct.load(Ordering::Relaxed);
            self.client_ppm.update(vu, true, dt_secs);
        } else {
            self.client_ppm.update(0, false, dt_secs);
        }
        if let Some(ref mic) = self.phone_mic_receiver {
            let vu = mic.mic_peak_level_pct.load(Ordering::Relaxed).min(100) as u8;
            self.phone_ppm.update(vu, true, dt_secs);
        } else {
            self.phone_ppm.update(0, false, dt_secs);
        }

        if let Some(interval_ms) = self.current_repaint_interval_ms(is_minimized) {
            ctx.request_repaint_after(Duration::from_millis(interval_ms));
        }

        // Sample the clock-drift scope on a fixed 100 ms cadence in logic()
        // instead of at the arbitrary (frame-rate dependent) render rate.
        let client_host_packed = if let Some(ref client) = self.client_engine {
            if self.last_drift_sample.elapsed() >= Duration::from_millis(100) {
                let drift_now = client.telemetry.clock_drift_ppm.load(Ordering::Relaxed);
                self.drift_history.pop_front();
                self.drift_history.push_back(drift_now as f32);
                self.last_drift_sample = Instant::now();
            }
            Some(
                client
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            )
        } else {
            None
        };
        if let Some(packed) = client_host_packed {
            self.apply_client_host_synced_state(packed);
        }

        if let Some(host_telemetry) = self.host_engine.as_ref().map(|h| Arc::clone(&h.telemetry)) {
            self.sync_host_telemetry_controls(&host_telemetry);
        }

        if let Some(ref host) = self.host_engine {
            if let Some(ref mic) = self.phone_mic_receiver {
                let tx_us = host
                    .telemetry
                    .sonar_tx_timestamp_us
                    .load(Ordering::Relaxed);
                let rx_us = mic.last_chirp_rx_timestamp_us.load(Ordering::Relaxed);
                if (tx_us, rx_us) != self.last_sonar_pair
                    && rx_us > tx_us
                    && (rx_us - tx_us) < 500_000
                {
                    self.last_sonar_pair = (tx_us, rx_us);
                    self.measured_sonar_ms = Some(((rx_us - tx_us) as f32) / 2000.0);
                    self.measured_sonar_at = Some(Instant::now());
                }
            }

            let client_count = host.telemetry.active_clients_count.load(Ordering::Relaxed);
            self.host_master_volume = host.telemetry.host_volume.load(Ordering::Relaxed);
            self.target_bitrate_kbps = host
                .telemetry
                .target_bitrate_kbps
                .load(Ordering::Relaxed)
                .clamp(96, 510);

            let pkts = host.telemetry.packets_sent.load(Ordering::Relaxed);
            let bytes_now = host.telemetry.bytes_sent.load(Ordering::Relaxed);
            // Include Wi-Fi FIFO and packetization, not just the raw A2DP
            // estimate, so video lands in sync with the audible stream.
            let total_lipsync_ms = host.telemetry.video_lipsync_offset_ms();

            if self.last_rate_calc.elapsed() >= Duration::from_secs(1) {
                let dt = self.last_rate_calc.elapsed().as_secs_f32().max(0.1);
                self.live_kbps = (((bytes_now.saturating_sub(self.prev_bytes_sent)) as f32 * 8.0)
                    / (dt * 1000.0)) as u32;
                self.live_pps = ((pkts.saturating_sub(self.prev_pkts_sent)) as f32 / dt) as u32;
                self.prev_bytes_sent = bytes_now;
                self.prev_pkts_sent = pkts;
                self.last_rate_calc = Instant::now();
            }

            if client_count == 0 {
                self.broadcast_zero_peers_since
                    .get_or_insert_with(Instant::now);
            } else {
                self.broadcast_zero_peers_since = None;
            }

            let target_lipsync = if self.auto_bt_video_lipsync {
                total_lipsync_ms
            } else {
                0
            };
            if self.lipsync_tracker.should_apply(target_lipsync) {
                apply_automatic_video_lipsync_offset_ms(target_lipsync);
            }

            if let Some(ref mut guard) = self.os_guard {
                // On Linux, Virtual Speaker and Per-App Capture share
                // `AudioShare_Ultra`: do not overwrite `@DEFAULT_SINK@` /
                // `@DEFAULT_SOURCE@` while a single app is isolated.
                // On Windows, Virtual Speaker and Phone Virtual Mic share the
                // single VB-Cable endpoint: pause Virtual Speaker while Phone
                // Virtual Mic is active so call audio cannot feed back into
                // VB-Cable in a howling loop.
                let virtual_speaker_blocked = is_virtual_speaker_paused(
                    cfg!(target_os = "windows"),
                    cfg!(target_os = "linux"),
                    self.enable_virtual_speaker,
                    self.phone_mic_receiver.is_some() || self.phone_mic_task_in_flight,
                    self.phone_rx_mode,
                    self.selected_app_idx.is_some() || self.app_route_task_in_flight,
                );

                if client_count > 0 && !virtual_speaker_blocked {
                    guard.activate();
                    host.telemetry
                        .set_virtual_speaker_active(guard.is_virtual_speaker_available());
                } else {
                    guard.deactivate();
                    host.telemetry.set_virtual_speaker_active(false);
                }
            }
        }

        let tray_snapshot = self.current_tray_snapshot();
        self.tray.sync_snapshot(tray_snapshot);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // -----------------------------------------------------------------
        // Global Keyboard Shortcuts
        // -----------------------------------------------------------------
        let raw_shortcuts = ctx.input(|i| {
            let cmd = i.modifiers.command || i.modifiers.ctrl;
            GlobalShortcuts {
                esc: i.key_pressed(egui::Key::Escape),
                ctrl_1: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Num1),
                ctrl_2: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Num2),
                ctrl_3: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Num3),
                ctrl_4: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Num4),
                ctrl_m: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::M),
                ctrl_comma: cmd && !i.modifiers.shift && i.key_pressed(egui::Key::Comma),
                toggle_hud: i.key_pressed(egui::Key::F12)
                    || (cmd && i.modifiers.shift && i.key_pressed(egui::Key::L)),
            }
        });
        let shortcuts = gate_global_shortcuts(
            raw_shortcuts,
            ctx.egui_wants_keyboard_input(),
            self.show_quit_confirm_modal,
        );

        if shortcuts.esc {
            if self.show_quit_confirm_modal {
                self.show_quit_confirm_modal = false;
            } else if self.show_settings_modal {
                self.close_settings_modal();
            } else if self.show_qr_modal {
                self.show_qr_modal = false;
            } else if self.latency_debug {
                self.latency_debug = false;
            } else if self.show_source_picker {
                self.show_source_picker = false;
            }
        }
        if shortcuts.ctrl_1 {
            self.switch_tab(WorkspaceTab::Broadcast);
        } else if shortcuts.ctrl_2 {
            self.switch_tab(WorkspaceTab::Listen);
        } else if shortcuts.ctrl_3 {
            self.switch_tab(WorkspaceTab::PhoneToPc);
        } else if shortcuts.ctrl_4 {
            self.switch_tab(WorkspaceTab::Network);
        }
        if shortcuts.ctrl_m {
            self.set_virtual_speaker_enabled(!self.enable_virtual_speaker, Some(&ctx));
        }
        if shortcuts.ctrl_comma {
            if self.show_settings_modal {
                self.close_settings_modal();
            } else {
                self.open_exclusive_modal(ActiveModal::Settings);
            }
        }
        if shortcuts.toggle_hud {
            if self.latency_debug {
                self.latency_debug = false;
            } else {
                self.open_exclusive_modal(ActiveModal::LatencyHud);
            }
        }

        // -----------------------------------------------------------------
        // 1. FULL-WIDTH TOP TRANSPORT BAR (44px) ABOVE LEFT RAIL
        // -----------------------------------------------------------------
        egui::Panel::top("studio_transport_bar")
            .exact_size(44.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_deck)
                    .stroke(egui::Stroke::new(1.0, p.card_stroke))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ui, |ui| {
                self.render_top_transport_bar(ui, &ctx);
            });

        // -----------------------------------------------------------------
        // 2. BOTTOM MULTI-STREAM TELEMETRY FOOTER (26px)
        // -----------------------------------------------------------------
        egui::Panel::bottom("studio_status_footer")
            .exact_size(26.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_well)
                    .stroke(egui::Stroke::new(1.0, p.card_stroke))
                    .inner_margin(egui::Margin::symmetric(12, 3)),
            )
            .show(ui, |ui| {
                self.render_bottom_footer(ui);
            });

        // -----------------------------------------------------------------
        // 3. COMPACT 56px LEFT NAVIGATION RAIL
        // -----------------------------------------------------------------
        egui::Panel::left("studio_nav_rail")
            .exact_size(56.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_deck)
                    .stroke(egui::Stroke::new(1.0, p.card_stroke))
                    .inner_margin(egui::Margin::symmetric(4, 8)),
            )
            .show(ui, |ui| {
                self.render_left_nav_rail(ui);
            });

        // -----------------------------------------------------------------
        // 4. CENTRAL WORKSPACE DECK
        // -----------------------------------------------------------------
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_well)
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        WorkspaceTab::Broadcast => self.render_broadcast_workspace(ui),
                        WorkspaceTab::Listen => self.render_listen_workspace(ui),
                        WorkspaceTab::PhoneToPc => self.render_phone_to_pc_workspace(ui),
                        WorkspaceTab::Network => self.render_network_workspace(ui),
                    });
            });

        // -----------------------------------------------------------------
        // 5. NON-STACKING MODALS
        // -----------------------------------------------------------------
        if self.show_qr_modal {
            self.render_qr_modal(&ctx);
        } else if self.show_settings_modal {
            self.render_settings_modal(&ctx);
        } else if self.latency_debug {
            self.render_latency_hud_modal(&ctx);
        } else if self.show_quit_confirm_modal {
            self.render_quit_confirm_modal(&ctx);
        }

        // -----------------------------------------------------------------
        // 6. TRANSIENT TOAST OVERLAY
        // -----------------------------------------------------------------
        if let Some((ref msg, _)) = self.toast {
            egui::Area::new(egui::Id::unique("studio_toast"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -36.0))
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::new()
                        .fill(p.card_fill)
                        .stroke(egui::Stroke::new(1.0, p.sig_cyan))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(14, 7))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(msg)
                                    .size(12.0)
                                    .strong()
                                    .color(p.ink_primary),
                            );
                        });
                });
        }
    }

    fn on_exit(&mut self) {
        self.shutdown_resources();
    }
}

impl Drop for AudioShareApp {
    fn drop(&mut self) {
        self.shutdown_resources();
    }
}


impl AudioShareApp {
    fn flush_pin_if_dirty(&mut self) {
        if self.pin_dirty {
            self.apply_pin_now();
        }
    }

    pub(crate) fn flush_hotspot_config_if_dirty(&mut self) -> bool {
        if self.hotspot_config_dirty {
            self.hotspot_config_dirty = false;
            self.save_persistent_config();
            true
        } else {
            false
        }
    }

    fn apply_hotspot_input_events(
        &mut self,
        changed: bool,
        lost_focus: bool,
        enter_pressed: bool,
    ) -> bool {
        if changed {
            self.hotspot_config_dirty = true;
        }
        if self.hotspot_config_dirty && (lost_focus || enter_pressed) {
            self.flush_hotspot_config_if_dirty()
        } else {
            false
        }
    }

    fn release_ptt_if_active(&mut self) {
        if self.phone_rx_ptt_active {
            self.phone_rx_ptt_active = false;
            if let Some(ref mic) = self.phone_mic_receiver {
                mic.set_ptt_active(false);
            }
        }
    }

    fn should_release_ptt_in_logic(&self, is_hidden_or_minimized: bool, is_focused: bool) -> bool {
        self.phone_rx_ptt_active
            && (self.tab != WorkspaceTab::PhoneToPc || is_hidden_or_minimized || !is_focused)
    }

    fn switch_tab(&mut self, next: WorkspaceTab) {
        if self.tab != next {
            self.release_ptt_if_active();
            self.flush_pin_if_dirty();
            self.flush_hotspot_config_if_dirty();
            self.show_source_picker = false;
            self.tab = next;
        }
    }

    fn open_exclusive_modal(&mut self, modal: ActiveModal) {
        self.release_ptt_if_active();
        self.flush_pin_if_dirty();
        self.flush_hotspot_config_if_dirty();
        self.show_qr_modal = modal == ActiveModal::Qr;
        self.show_settings_modal = modal == ActiveModal::Settings;
        self.latency_debug = modal == ActiveModal::LatencyHud;
        self.show_quit_confirm_modal = modal == ActiveModal::QuitConfirm;
    }

    fn close_settings_modal(&mut self) {
        self.hotspot_config_dirty = false;
        if self.pin_dirty {
            self.apply_pin_now();
        } else {
            self.save_persistent_config();
        }
        self.show_settings_modal = false;
    }

    fn any_stream_active(&self) -> bool {
        self.host_engine.is_some()
            || self.client_engine.is_some()
            || self.phone_mic_receiver.is_some()
            || self.direct_hotspot_active
    }

    fn toggle_host_mute(&mut self) {
        if self.host_master_volume == 0 {
            let restored = self.pre_mute_host_volume.clamp(1, 100);
            self.host_master_volume = restored;
            if let Some(ref host) = self.host_engine {
                host.telemetry
                    .host_volume
                    .store(restored, Ordering::Relaxed);
            }
            self.save_persistent_config();
            self.show_toast(format!("Broadcast unmuted ({restored}%)"));
        } else {
            self.pre_mute_host_volume = self.host_master_volume;
            self.host_master_volume = 0;
            if let Some(ref host) = self.host_engine {
                host.telemetry.host_volume.store(0, Ordering::Relaxed);
            }
            self.save_persistent_config();
            self.show_toast("Broadcast muted");
        }
    }

    fn current_tray_snapshot(&self) -> TraySnapshot {
        let connected_peers = self
            .host_engine
            .as_ref()
            .map(|h| usize::from(h.telemetry.active_clients_count.load(Ordering::Relaxed)))
            .unwrap_or(0);
        TraySnapshot {
            host_running: self.host_engine.is_some(),
            muted: self.host_master_volume == 0,
            virtual_speaker_active: self.enable_virtual_speaker,
            active_preset: self.stream_preset,
            connected_peers,
        }
    }

    fn apply_tray_action(&mut self, action: TrayAction, ctx: Option<&egui::Context>) {
        match action {
            TrayAction::ShowWindow => {
                self.window_visible = true;
                if let Some(c) = ctx {
                    c.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    c.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    c.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
            TrayAction::HideWindow => {
                self.release_ptt_if_active();
                self.window_visible = false;
                if let Some(c) = ctx {
                    c.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            }
            TrayAction::ToggleMute => {
                self.toggle_host_mute();
            }
            TrayAction::ToggleVirtualSpeaker => {
                self.set_virtual_speaker_enabled(!self.enable_virtual_speaker, ctx);
            }
            TrayAction::SetPreset(preset) => {
                self.apply_stream_preset(preset);
                self.save_persistent_config();
            }
            TrayAction::Quit => {
                self.save_persistent_config();
                self.force_quit = true;
                if let Some(c) = ctx {
                    c.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn is_hidden_or_minimized(&self, is_minimized: bool) -> bool {
        is_minimized || !self.window_visible
    }

    fn should_intercept_close_to_background_for_state(
        &self,
        is_minimized: bool,
        has_active_stream: bool,
    ) -> bool {
        !self.force_quit
            && !self.is_hidden_or_minimized(is_minimized)
            && self.minimize_on_close
            && has_active_stream
    }

    fn should_intercept_close_to_background(&self, is_minimized: bool) -> bool {
        let has_active_stream = self.host_engine.is_some()
            || self.client_engine.is_some()
            || self.phone_mic_receiver.is_some();
        self.should_intercept_close_to_background_for_state(is_minimized, has_active_stream)
    }

    fn current_repaint_interval_ms(&self, is_minimized: bool) -> Option<u64> {
        let is_hidden_or_minimized = self.is_hidden_or_minimized(is_minimized);
        adaptive_repaint_interval_ms(
            self.tab,
            is_hidden_or_minimized,
            self.host_engine.is_some(),
            self.client_engine.is_some(),
            self.phone_mic_receiver.is_some(),
            self.host_ppm.has_motion(),
            self.client_ppm.has_motion(),
            self.phone_ppm.has_motion(),
            self.toast.is_some() || self.has_bg_task_in_flight(),
        )
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn vbcable_status_for_state(
        tab: WorkspaceTab,
        detected_device: Option<&str>,
        selected_output: Option<&str>,
        enable_virtual_speaker: bool,
        phone_mic_active: bool,
        phone_rx_mode: PhoneRxRoutingMode,
    ) -> VbCableStatus {
        let devices: Vec<&str> = detected_device.into_iter().collect();
        let selected = match tab {
            WorkspaceTab::PhoneToPc => {
                if phone_mic_active && phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls {
                    detected_device
                } else {
                    None
                }
            }
            _ => {
                if enable_virtual_speaker {
                    selected_output.or(detected_device)
                } else {
                    None
                }
            }
        };
        classify_vbcable_devices(&devices, selected)
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn vbcable_status_for_tab(&self, tab: WorkspaceTab) -> VbCableStatus {
        Self::vbcable_status_for_state(
            tab,
            self.vbcable_detected_device.as_deref(),
            self.selected_vbcable_output.as_deref(),
            self.enable_virtual_speaker,
            self.phone_mic_receiver.is_some(),
            self.phone_rx_mode,
        )
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn current_vbcable_status(&self) -> VbCableStatus {
        self.vbcable_status_for_tab(self.tab)
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn vbcable_card_allows_virtual_speaker_select(tab: WorkspaceTab) -> bool {
        tab != WorkspaceTab::PhoneToPc
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn is_vbcable_initial_scan_pending(&self) -> bool {
        self.vbcable_scan_in_flight && self.vbcable_detected_device.is_none()
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn select_vbcable_output(&mut self, device_name: String, ctx: Option<&egui::Context>) {
        self.selected_vbcable_output = Some(device_name.clone());
        self.set_virtual_speaker_enabled(true, ctx);
        self.show_toast(format!("Selected VB-Cable output: {device_name}"));
    }

    #[cfg(target_os = "windows")]
    fn render_vbcable_onboarding_card(&mut self, ui: &mut egui::Ui, tab: WorkspaceTab) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        ui.add_space(6.0);
        if self.is_vbcable_initial_scan_pending() {
            ui.horizontal_wrapped(|ui| {
                uw::status_pill(
                    ui,
                    "Scanning for VB-Cable…",
                    uw::with_alpha(p.sig_cyan, 28),
                    p.sig_cyan,
                );
            });
            return;
        }

        let status = self.vbcable_status_for_tab(tab);
        let pill_label = status.status_pill_label();

        match status.state {
            VbCableOnboardingState::InstalledAndSelected => {
                ui.horizontal_wrapped(|ui| {
                    uw::status_pill(ui, &pill_label, p.ok_bg, p.ok_fg);
                    let scan_lbl = if self.vbcable_scan_in_flight {
                        "Scanning…"
                    } else {
                        "Re-scan Audio Devices"
                    };
                    if ui
                        .add_enabled(
                            !self.vbcable_scan_in_flight,
                            egui::Button::new(egui::RichText::new(scan_lbl).size(11.0)),
                        )
                        .clicked()
                    {
                        self.dispatch_vbcable_scan(&ctx);
                    }
                });
            }
            VbCableOnboardingState::InstalledNotSelected { device_name } => {
                uw::studio_card(ui, dark, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let allow_vs_select = Self::vbcable_card_allows_virtual_speaker_select(tab);
                        let (badge_label, badge_bg, badge_fg) = if allow_vs_select {
                            (
                                pill_label.clone(),
                                uw::with_alpha(p.sig_cyan, 28),
                                p.sig_cyan,
                            )
                        } else {
                            (
                                format!("VB-Cable Ready · {device_name}"),
                                p.ok_bg,
                                p.ok_fg,
                            )
                        };
                        uw::status_pill(ui, &badge_label, badge_bg, badge_fg);
                        if allow_vs_select
                            && ui
                                .button(
                                    egui::RichText::new("Select VB-Cable Output")
                                        .size(11.5)
                                        .strong()
                                        .color(p.ink_primary),
                                )
                                .on_hover_text(
                                    "Enable Virtual Speaker routing using the highest-priority VB-Cable endpoint",
                                )
                                .clicked()
                        {
                            self.select_vbcable_output(device_name, Some(&ctx));
                        }
                        let scan_lbl = if self.vbcable_scan_in_flight {
                            "Scanning…"
                        } else {
                            "Re-scan Audio Devices"
                        };
                        if ui
                            .add_enabled(
                                !self.vbcable_scan_in_flight,
                                egui::Button::new(egui::RichText::new(scan_lbl).size(11.0)),
                            )
                            .clicked()
                        {
                            self.dispatch_vbcable_scan(&ctx);
                        }
                    });
                });
            }
            VbCableOnboardingState::NotDetected => {
                uw::studio_card(ui, dark, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        uw::status_pill(ui, &pill_label, p.warn_bg, p.warn_fg);
                        ui.label(
                            egui::RichText::new(
                                "Install free VB-Cable to mute PC speakers automatically or enable Phone Virtual Mic.",
                            )
                            .size(11.5)
                            .color(p.muted_text),
                        );
                    });
                    ui.add_space(4.0);
                    for step in VbCableStatus::onboarding_steps() {
                        ui.label(
                            egui::RichText::new(step)
                                .size(11.0)
                                .color(p.ink_primary),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button(
                                egui::RichText::new("Open VB-Cable Download Page")
                                    .size(11.5)
                                    .strong()
                                    .color(p.sig_cyan),
                            )
                            .on_hover_text(VBCABLE_DOWNLOAD_URL)
                            .clicked()
                        {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(VBCABLE_DOWNLOAD_URL));
                        }
                        let scan_lbl = if self.vbcable_scan_in_flight {
                            "Scanning…"
                        } else {
                            "Re-scan Audio Devices"
                        };
                        if ui
                            .add_enabled(
                                !self.vbcable_scan_in_flight,
                                egui::Button::new(egui::RichText::new(scan_lbl).size(11.5)),
                            )
                            .clicked()
                        {
                            self.dispatch_vbcable_scan(&ctx);
                        }
                    });
                });
            }
        }
    }

    fn set_virtual_speaker_enabled(&mut self, enabled: bool, ctx: Option<&egui::Context>) {
        if self.enable_virtual_speaker == enabled {
            return;
        }
        self.enable_virtual_speaker = enabled;
        let action = plan_virtual_speaker_toggle(
            cfg!(target_os = "linux"),
            self.enable_virtual_speaker,
            self.selected_app_idx.is_some(),
            self.host_engine.is_some(),
        );
        if action.restore_linux_apps {
            let deferred_module = if action.update_os_guard_in_place {
                self.os_guard
                    .as_mut()
                    .and_then(|g| g.disable_virtual_speaker_deferred_unload())
            } else {
                None
            };
            self.dispatch_restore_all_apps_then_unload(ctx, deferred_module);
        } else if action.update_os_guard_in_place {
            if let Some(ref mut guard) = self.os_guard {
                guard.set_virtual_speaker_enabled(action.guard_virtual_speaker);
            }
        }
        if !self.enable_virtual_speaker {
            if let Some(ref host) = self.host_engine {
                host.telemetry.set_virtual_speaker_active(false);
            }
        }
        self.save_persistent_config();
    }

    fn virtual_speaker_paused_now(&self) -> bool {
        is_virtual_speaker_paused(
            cfg!(target_os = "windows"),
            cfg!(target_os = "linux"),
            self.enable_virtual_speaker,
            self.phone_mic_receiver.is_some() || self.phone_mic_task_in_flight,
            self.phone_rx_mode,
            self.selected_app_idx.is_some() || self.app_route_task_in_flight,
        )
    }

    fn loopback_risk_now(&self) -> bool {
        is_loopback_feedback_risk(
            self.host_engine.is_some(),
            self.selected_app_idx.is_none(),
            self.phone_mic_receiver.is_some(),
            self.phone_rx_mode,
        )
    }

    fn toggle_phone_rx_mode(&mut self, target: PhoneRxRoutingMode, ctx: &egui::Context) {
        if self.phone_mic_task_in_flight {
            return;
        }
        self.flush_pin_if_dirty();
        if self.phone_mic_receiver.is_some() && self.phone_rx_mode == target {
            self.dispatch_phone_mic_stop(ctx);
        } else {
            let prev = self.phone_rx_mode;
            self.phone_rx_mode = target;
            let existing = self.phone_mic_receiver.take();
            self.dispatch_phone_mic_start(target, prev, existing, ctx);
        }
    }

    // ---------------------------------------------------------------------
    // Top Transport Bar (44px)
    // ---------------------------------------------------------------------
    fn render_top_transport_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let host_live = self.host_engine.is_some();
        let client_live = self.client_engine.is_some();
        let phone_live = self.phone_mic_receiver.is_some();
        let vs_paused = self.virtual_speaker_paused_now();
        let pin_active = self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
        let narrow = ui.available_width() < 860.0;

        ui.horizontal_centered(|ui| {
            // Brand mark
            let (brand_rect, _) =
                ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
            uw::paint_brand_mark(ui.painter(), brand_rect, &p);
            if !narrow {
                ui.label(
                    egui::RichText::new("AudioShare Ultra")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
            }

            ui.add_space(4.0);

            // Latching ON AIR button (cached static labels avoid per-frame format!)
            static ON_AIR_LIVE_LABEL: OnceLock<String> = OnceLock::new();
            static ON_AIR_IDLE_LABEL: OnceLock<String> = OnceLock::new();
            let on_air_text: &str = if host_live {
                ON_AIR_LIVE_LABEL.get_or_init(|| format!("ON AIR · {DEFAULT_PORT}"))
            } else {
                ON_AIR_IDLE_LABEL.get_or_init(|| format!("START TX · {DEFAULT_PORT}"))
            };
            let on_air_fill = if host_live { p.ok_bg } else { p.ctrl_fill };
            let on_air_stroke = if host_live {
                p.sig_emerald
            } else {
                p.seam_strong
            };
            let on_air_fg = if host_live {
                p.sig_emerald
            } else {
                p.ink_primary
            };
            let on_air_btn = egui::Button::new(
                egui::RichText::new(on_air_text)
                    .size(11.5)
                    .strong()
                    .monospace()
                    .color(on_air_fg),
            )
            .fill(on_air_fill)
            .stroke(egui::Stroke::new(1.0, on_air_stroke))
            .corner_radius(egui::CornerRadius::same(4));
            if ui
                .add(on_air_btn)
                .on_hover_text("Toggle Host Broadcast Server (UDP 65530)")
                .clicked()
            {
                self.toggle_host(Some(ctx));
            }

            // Mute PC Speakers button (Amber state-truth when paused!)
            let (mute_lbl, mute_bg, mute_stroke, mute_fg, mute_tip) = if vs_paused {
                (
                    "PC Mute Paused",
                    p.warn_bg,
                    p.sig_amber,
                    p.warn_fg,
                    "Virtual Speaker is paused while Phone Mic (Windows VB-Cable) or Per-App Isolation (Linux) is active",
                )
            } else if self.enable_virtual_speaker {
                (
                    "PC Muted",
                    uw::with_alpha(p.sig_cyan, 32),
                    p.sig_cyan,
                    p.sig_cyan,
                    "Virtual Speaker active — PC speakers muted while receivers are connected (Ctrl+M)",
                )
            } else {
                (
                    "Mute PC",
                    p.ctrl_fill,
                    p.seam_strong,
                    p.muted_text,
                    "Mute PC speakers when receivers connect (Ctrl+M)",
                )
            };
            let mute_btn = egui::Button::new(
                egui::RichText::new(mute_lbl)
                    .size(11.0)
                    .strong()
                    .color(mute_fg),
            )
            .fill(mute_bg)
            .stroke(egui::Stroke::new(1.0, mute_stroke))
            .corner_radius(egui::CornerRadius::same(4));
            if ui.add(mute_btn).on_hover_text(mute_tip).clicked() {
                self.set_virtual_speaker_enabled(!self.enable_virtual_speaker, Some(ctx));
            }

            // Compact RX pill when Listen client is connected
            if client_live {
                let rx_btn = egui::Button::new(
                    egui::RichText::new("RX LIVE")
                        .size(10.5)
                        .strong()
                        .monospace()
                        .color(p.sig_cyan),
                )
                .fill(uw::with_alpha(p.sig_cyan, 28))
                .stroke(egui::Stroke::new(1.0, p.sig_cyan))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(rx_btn)
                    .on_hover_text("Connected to remote Host — click to open Listen workspace")
                    .clicked()
                {
                    self.switch_tab(WorkspaceTab::Listen);
                }
            }

            // Right-aligned controls: Pair QR | PIN | Split [Phone Mic | Phone -> Spk]
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Single Pair QR modal button
                let qr_btn = egui::Button::new(
                    egui::RichText::new("Pair QR")
                        .size(11.0)
                        .strong()
                        .color(p.ink_primary),
                )
                .fill(p.ctrl_fill)
                .stroke(egui::Stroke::new(1.0, p.seam_strong))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(qr_btn)
                    .on_hover_text("Show Android Pairing QR Code")
                    .clicked()
                {
                    self.open_exclusive_modal(ActiveModal::Qr);
                }

                // PIN status pill -> jumps to Network workspace
                let (pin_lbl, pin_bg, pin_stroke, pin_fg) = if pin_active {
                    (
                        "PIN ON",
                        p.ok_bg,
                        p.sig_emerald,
                        p.ok_fg,
                    )
                } else {
                    (
                        "PIN OFF",
                        p.ctrl_fill,
                        p.seam_strong,
                        p.muted_text,
                    )
                };
                let pin_btn = egui::Button::new(
                    egui::RichText::new(pin_lbl)
                        .size(10.5)
                        .strong()
                        .monospace()
                        .color(pin_fg),
                )
                .fill(pin_bg)
                .stroke(egui::Stroke::new(1.0, pin_stroke))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(pin_btn)
                    .on_hover_text("Configure Pairing PIN Encryption in Network workspace")
                    .clicked()
                {
                    self.switch_tab(WorkspaceTab::Network);
                }

                // Split 1-click [Phone Mic | Phone -> Spk] inbound toggle
                let spk_active =
                    phone_live && self.phone_rx_mode == PhoneRxRoutingMode::PlayOnPcSpeakers;
                let mic_active =
                    phone_live && self.phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls;

                ui.add_enabled_ui(!self.phone_mic_task_in_flight, |ui| {
                    let spk_lbl = if narrow { "→ Spk" } else { "Phone → Spk" };
                    if uw::toggle_pill(ui, spk_lbl, spk_active, p.sig_violet, &p)
                        .on_hover_text("Play inbound phone audio on PC speakers (UDP 65532)")
                        .clicked()
                    {
                        self.toggle_phone_rx_mode(PhoneRxRoutingMode::PlayOnPcSpeakers, ctx);
                    }

                    let mic_lbl = if narrow { "Mic" } else { "Phone Mic" };
                    if uw::toggle_pill(ui, mic_lbl, mic_active, p.sig_violet, &p)
                        .on_hover_text("Route phone microphone into PC Virtual Mic for calls (UDP 65532)")
                        .clicked()
                    {
                        self.toggle_phone_rx_mode(PhoneRxRoutingMode::VirtualMicForCalls, ctx);
                    }
                });
            });
        });
    }

    // ---------------------------------------------------------------------
    // Left Navigation Rail (56px)
    // ---------------------------------------------------------------------
    fn render_left_nav_rail(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        let nav_items: [(WorkspaceTab, &str, &str, bool); 4] = [
            (
                WorkspaceTab::Broadcast,
                "TX",
                "Broadcast Host (Ctrl+1)",
                self.host_engine.is_some(),
            ),
            (
                WorkspaceTab::Listen,
                "RX",
                "Listen / Studio DSP (Ctrl+2)",
                self.client_engine.is_some(),
            ),
            (
                WorkspaceTab::PhoneToPc,
                "Mic",
                "Phone → PC Inbound (Ctrl+3)",
                self.phone_mic_receiver.is_some(),
            ),
            (
                WorkspaceTab::Network,
                "Net",
                "Network & PIN Security (Ctrl+4)",
                self.direct_hotspot_active,
            ),
        ];

        ui.vertical_centered(|ui| {
            for (tab, short_lbl, tip, live_dot) in nav_items {
                let selected = self.tab == tab;
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(46.0, 44.0), egui::Sense::click());
                let painter = ui.painter();
                let bg = if selected {
                    p.ctrl_fill
                } else if resp.hovered() {
                    p.ctrl_hover
                } else {
                    egui::Color32::TRANSPARENT
                };
                painter.rect_filled(rect, egui::CornerRadius::same(5), bg);
                if selected {
                    let accent_bar = egui::Rect::from_min_max(
                        egui::pos2(rect.left(), rect.top() + 8.0),
                        egui::pos2(rect.left() + 2.5, rect.bottom() - 8.0),
                    );
                    painter.rect_filled(accent_bar, egui::CornerRadius::same(2), p.sig_cyan);
                }
                let icon_col = if selected {
                    p.ink_primary
                } else {
                    p.muted_text
                };
                let icon_center = egui::pos2(rect.center().x, rect.top() + 16.0);
                match tab {
                    WorkspaceTab::Broadcast => uw::paint_broadcast_icon(painter, icon_center, icon_col),
                    WorkspaceTab::Listen => uw::paint_listen_icon(painter, icon_center, icon_col),
                    WorkspaceTab::PhoneToPc => uw::paint_phone_mic_icon(painter, icon_center, icon_col),
                    WorkspaceTab::Network => uw::paint_network_icon(painter, icon_center, icon_col),
                }
                painter.text(
                    egui::pos2(rect.center().x, rect.bottom() - 10.0),
                    egui::Align2::CENTER_CENTER,
                    short_lbl,
                    egui::FontId::proportional(9.5),
                    icon_col,
                );
                if live_dot {
                    let dot_col = match tab {
                        WorkspaceTab::Broadcast => p.sig_emerald,
                        WorkspaceTab::Listen => p.sig_cyan,
                        WorkspaceTab::PhoneToPc => p.sig_violet,
                        WorkspaceTab::Network => p.sig_amber,
                    };
                    painter.circle_filled(
                        egui::pos2(rect.right() - 7.0, rect.top() + 7.0),
                        3.0,
                        dot_col,
                    );
                }
                if resp.on_hover_text(tip).clicked() {
                    self.switch_tab(tab);
                }
                ui.add_space(4.0);
            }

            // Push Prefs + separated Quit power button to bottom of rail
            let remaining = (ui.available_height() - 92.0).max(4.0);
            ui.add_space(remaining);

            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(46.0, 42.0), egui::Sense::click());
            let painter = ui.painter();
            let bg = if self.show_settings_modal {
                p.ctrl_fill
            } else if resp.hovered() {
                p.ctrl_hover
            } else {
                egui::Color32::TRANSPARENT
            };
            painter.rect_filled(rect, egui::CornerRadius::same(5), bg);
            let icon_col = if self.show_settings_modal {
                p.sig_cyan
            } else {
                p.muted_text
            };
            uw::paint_prefs_icon(
                painter,
                egui::pos2(rect.center().x, rect.top() + 15.0),
                icon_col,
            );
            painter.text(
                egui::pos2(rect.center().x, rect.bottom() - 9.0),
                egui::Align2::CENTER_CENTER,
                "Prefs",
                egui::FontId::proportional(9.5),
                icon_col,
            );
            if resp
                .on_hover_text("Preferences, Theme & Diagnostics (Ctrl+,)")
                .clicked()
            {
                if self.show_settings_modal {
                    self.close_settings_modal();
                } else {
                    self.open_exclusive_modal(ActiveModal::Settings);
                }
            }

            // Subtle divider separating non-destructive Prefs from Quit
            ui.add_space(4.0);
            let (sep_rect, _) =
                ui.allocate_exact_size(egui::vec2(28.0, 1.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(sep_rect, egui::CornerRadius::ZERO, p.card_stroke);
            ui.add_space(4.0);

            let (quit_rect, quit_resp) =
                ui.allocate_exact_size(egui::vec2(46.0, 34.0), egui::Sense::click());
            let quit_painter = ui.painter();
            let quit_hovered = quit_resp.hovered();
            let quit_bg = if quit_hovered {
                p.danger.gamma_multiply(0.16)
            } else {
                egui::Color32::TRANSPARENT
            };
            quit_painter.rect_filled(quit_rect, egui::CornerRadius::same(5), quit_bg);
            let quit_col = if quit_hovered {
                p.danger
            } else {
                p.muted_text
            };
            uw::paint_power_icon(quit_painter, quit_rect.center(), quit_col);
            if quit_resp.on_hover_text("Quit AudioShare Ultra").clicked() {
                self.save_persistent_config();
                if self.any_stream_active() {
                    self.open_exclusive_modal(ActiveModal::QuitConfirm);
                } else {
                    self.force_quit = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        });
    }

    // ---------------------------------------------------------------------
    // Bottom Multi-Stream Telemetry Footer (26px)
    // ---------------------------------------------------------------------
    fn render_bottom_footer(&mut self, ui: &mut egui::Ui) {
        let p = uw::Palette::for_mode(self.dark_mode);
        let narrow = ui.available_width() < 860.0;
        let mut streams: Vec<(Option<String>, String, egui::Color32)> = Vec::new();
        let mut host_dtx_sleeping = false;

        if let Some(ref host) = self.host_engine {
            let peers = host.telemetry.active_clients_count.load(Ordering::Relaxed);
            let dtx = host.telemetry.dtx_silent_mode.load(Ordering::Relaxed);
            let mode_id = host.telemetry.active_codec_mode.load(Ordering::Relaxed);
            let kb = host.telemetry.bytes_sent.load(Ordering::Relaxed) / 1024;
            let display_kbps = host
                .telemetry
                .effective_bitrate_kbps
                .load(Ordering::Relaxed);
            host_dtx_sleeping = dtx;
            let codec_label = if dtx {
                "0.6 kbps".to_string()
            } else if mode_id == 4 {
                format!("Opus RLD ({display_kbps} kbps)")
            } else if mode_id == 2 {
                format!("Rust VBR ({display_kbps} kbps)")
            } else {
                host_codec_display_name(mode_id, self.quality_profile).to_string()
            };
            let full = format!(
                "TX {} {} · {} · {} kbps · {} pps · Sent {} KB",
                peers,
                if peers == 1 { "peer" } else { "peers" },
                codec_label,
                self.live_kbps,
                self.live_pps,
                kb
            );
            let compact = if narrow {
                let short_codec: Cow<'static, str> = if dtx {
                    Cow::Borrowed("0.6k")
                } else if mode_id == 4 {
                    Cow::Owned(format!("Opus {display_kbps}k"))
                } else if mode_id == 2 {
                    Cow::Owned(format!("VBR {display_kbps}k"))
                } else {
                    Cow::Borrowed(host_codec_display_name(mode_id, self.quality_profile))
                };
                Some(format!(
                    "TX {peers}p · {short_codec} · {}k · {}pps · {kb}KB",
                    self.live_kbps, self.live_pps
                ))
            } else {
                None
            };
            streams.push((compact, full, p.sig_emerald));
        }
        if let Some(ref client) = self.client_engine {
            let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);
            let full = format!(
                "RX ~{:.0} ms ({})",
                snap.estimated_one_way_ms(),
                snap.codec_name()
            );
            let compact = narrow.then(|| format!("RX ~{:.0}ms", snap.estimated_one_way_ms()));
            streams.push((compact, full, p.sig_cyan));
        }
        if let Some(ref mic) = self.phone_mic_receiver {
            let pkts = mic.mic_packets_received.load(Ordering::Relaxed);
            let full = match self.phone_rx_mode {
                PhoneRxRoutingMode::VirtualMicForCalls => format!("Phone Mic · {pkts} pkts"),
                PhoneRxRoutingMode::PlayOnPcSpeakers => format!("Phone → Spk · {pkts} pkts"),
            };
            let compact = narrow.then(|| match self.phone_rx_mode {
                PhoneRxRoutingMode::VirtualMicForCalls => format!("Mic {pkts}p"),
                PhoneRxRoutingMode::PlayOnPcSpeakers => format!("Spk {pkts}p"),
            });
            streams.push((compact, full, p.sig_violet));
        }

        // Allocate the right-hand HUD toggle FIRST so it never clips at 760px,
        // then budget the remaining width on the left for telemetry streams.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = if narrow { 5.0 } else { 6.0 };
            let hud_lbl = match (self.latency_debug, narrow) {
                (true, true) => "HUD · ON",
                (true, false) => "Latency HUD · ON",
                (false, true) => "HUD · F12",
                (false, false) => "Latency HUD · F12",
            };
            let hud_col = if self.latency_debug {
                p.sig_cyan
            } else {
                p.muted_text
            };
            if ui
                .add(
                    egui::Button::new(
                        egui::RichText::new(hud_lbl)
                            .size(10.5)
                            .monospace()
                            .color(hud_col),
                    )
                    .frame(false),
                )
                .on_hover_text("Toggle Latency HUD (F12)")
                .clicked()
            {
                if self.latency_debug {
                    self.latency_debug = false;
                } else {
                    self.open_exclusive_modal(ActiveModal::LatencyHud);
                }
            }

            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = if narrow { 4.0 } else { 6.0 };
                if streams.is_empty() {
                    let idle_label = format_idle_footer_repaint_label(
                        self.current_repaint_interval_ms(false),
                    );
                    ui.label(
                        egui::RichText::new(idle_label.as_ref())
                            .size(10.5)
                            .monospace()
                            .color(p.ink_meta),
                    );
                } else {
                    if host_dtx_sleeping {
                        let dtx_lbl = if narrow { "DTX" } else { "Smart DTX Sleep" };
                        uw::status_pill(ui, dtx_lbl, p.ok_bg, p.ok_fg);
                    }
                    let count = streams.len();
                    let sep_reserve = (count.saturating_sub(1) as f32) * 16.0;
                    let avail = (ui.available_width() - sep_reserve).max(60.0);
                    let total_chars = ((avail / 6.3).floor() as usize).max(12);
                    let per_stream_budget = (total_chars / count.max(1)).max(8);
                    for (idx, (compact, full, col)) in streams.iter().enumerate() {
                        if idx > 0 {
                            ui.label(egui::RichText::new("│").size(10.5).color(p.seam_strong));
                        }
                        let text = compact.as_deref().unwrap_or(full.as_str());
                        let shown = uw::truncate_schematic_label_cow(text, per_stream_budget);
                        let resp = ui.label(
                            egui::RichText::new(shown.as_ref())
                                .size(10.5)
                                .monospace()
                                .strong()
                                .color(*col),
                        );
                        if narrow || compact.is_some() || shown.as_ref() != full.as_str() {
                            resp.on_hover_text(full);
                        }
                    }
                }
            });
        });
    }

    // =====================================================================
    // WORKSPACE 1: BROADCAST (HOST TX)
    // =====================================================================
    fn render_broadcast_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let host_live = self.host_engine.is_some();
        let clients = self
            .host_engine
            .as_ref()
            .map(|h| h.connected_clients())
            .unwrap_or_default();
        let peer_count = clients.len();

        let source_label: Cow<'static, str> = self
            .selected_app_idx
            .and_then(|i| self.audio_apps.get(i))
            .map(|a| Cow::Owned(format!("App: {}", a.name)))
            .unwrap_or(Cow::Borrowed("All System Audio"));

        let codec_label: Cow<'static, str> = match self.quality_profile {
            QualityProfile::SmartAuto => Cow::Borrowed("Smart Auto"),
            QualityProfile::StudioLossless => Cow::Borrowed("PCM 16-bit"),
            QualityProfile::StudioLossless24Bit => Cow::Borrowed("PCM 24-bit"),
            QualityProfile::LowLatencyCompressed => {
                Cow::Owned(format!("Smooth · {}k", self.target_bitrate_kbps))
            }
            QualityProfile::MaxStability24Ghz => {
                let eff = self.target_bitrate_kbps.clamp(96, 160);
                Cow::Owned(format!("Max Range · {eff}k"))
            }
        };

        // 1. Signal-Flow Micro-Schematic + Source Picker Trigger
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                let src_btn_lbl: Cow<'static, str> = match &source_label {
                    Cow::Borrowed("All System Audio") => Cow::Borrowed("Source: All System Audio ▾"),
                    other => Cow::Owned(format!("Source: {other} ▾")),
                };
                if uw::pill_choice_colored(
                    ui,
                    dark,
                    self.show_source_picker || self.selected_app_idx.is_some(),
                    &src_btn_lbl,
                    Some(p.sig_cyan),
                ) {
                    self.show_source_picker = !self.show_source_picker;
                    if self.show_source_picker && self.audio_apps.is_empty() {
                        self.dispatch_refresh_audio_apps(ui.ctx());
                    }
                }
                ui.add_space(6.0);
                uw::draw_signal_flow_schematic(
                    ui,
                    dark,
                    host_live,
                    &source_label,
                    &codec_label,
                    DEFAULT_PORT,
                    peer_count,
                    self.loopback_risk_now(),
                );
            });

            if self.show_source_picker {
                ui.add_space(6.0);
                ui.separator();
                let mut restore_clicked = false;
                let mut route_app_clicked: Option<AudioAppEntry> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Per-App Isolation:")
                            .size(11.5)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.add_enabled_ui(!self.app_route_task_in_flight, |ui| {
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.selected_app_idx.is_none(),
                            "All System Audio",
                        ) {
                            restore_clicked = true;
                        }
                    });
                    let refresh_lbl = if self.audio_apps_task_in_flight {
                        "Scanning…"
                    } else {
                        "Refresh Apps"
                    };
                    if ui
                        .add_enabled(
                            !self.audio_apps_task_in_flight,
                            egui::Button::new(refresh_lbl),
                        )
                        .clicked()
                    {
                        self.dispatch_refresh_audio_apps(ui.ctx());
                    }
                    if ui.small_button("Close").clicked() {
                        self.show_source_picker = false;
                    }
                });
                if !self.audio_apps.is_empty() {
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!self.app_route_task_in_flight, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for (idx, app) in self.audio_apps.iter().enumerate() {
                                let selected = self.selected_app_idx == Some(idx);
                                if uw::pill_choice(
                                    ui,
                                    dark,
                                    selected,
                                    &format!("{} ({})", app.name, app.pid),
                                ) {
                                    route_app_clicked = Some(app.clone());
                                }
                            }
                        });
                    });
                }
                if restore_clicked {
                    self.dispatch_restore_all_apps(Some(ui.ctx()));
                } else if let Some(app) = route_app_clicked {
                    self.dispatch_route_single_app(app, ui.ctx());
                }
                if !self.app_route_status.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.app_route_status)
                            .size(11.0)
                            .color(p.muted_text),
                    );
                }
            }
        });

        // 2. Real Warning & Safety Banners (Loopback Guard, BT/HW Delay, Win Firewall, V2 Mismatch)
        self.render_broadcast_banners(ui);

        ui.add_space(8.0);

        // 3. Responsive 2-column -> 1-column deck (< 860px collapses)
        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_broadcast_left_column(&mut cols[0], host_live);
                self.render_broadcast_right_column(&mut cols[1], &clients);
            });
        } else {
            self.render_broadcast_left_column(ui, host_live);
            ui.add_space(8.0);
            self.render_broadcast_right_column(ui, &clients);
        }
    }

    fn render_broadcast_banners(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // Loopback Feedback Guard (Broadcast All System Audio + Phone -> Speakers)
        if self.loopback_risk_now() {
            ui.add_space(6.0);
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "Loopback Feedback Risk: Broadcasting All System Audio while Phone → Speakers is active can create an echo loop.",
                            )
                            .size(11.5)
                            .strong()
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Stop Phone → Spk"),
                            )
                            .clicked()
                        {
                            let ctx = ui.ctx().clone();
                            self.dispatch_phone_mic_stop(&ctx);
                        }
            });
        }

        // Hardware / Bluetooth delay banner (reads host telemetry so Wi-Fi FIFO
        // and packetization match what `logic()` actually applies).
        let bt_delay = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed))
            .unwrap_or(0);
        let downstream_delay = self
            .host_engine
            .as_ref()
            .map(|h| {
                h.telemetry
                    .max_client_downstream_delay_ms
                    .load(Ordering::Relaxed)
            })
            .unwrap_or(0);
        let total_lipsync = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.video_lipsync_offset_ms())
            .unwrap_or(0);
        let bt_10ms_gate_active = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.bt_10ms_gate_active.load(Ordering::Relaxed))
            .unwrap_or(false);
        let usb_cable_ready = self
            .adb_watcher
            .as_ref()
            .map(|w| w.usb_device_connected.load(Ordering::Relaxed))
            .unwrap_or(false);

        if bt_10ms_gate_active || usb_cable_ready {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if bt_10ms_gate_active {
                    uw::status_pill(
                        ui,
                        "BT 10ms Gate Active — smooth 10 ms Opus framing for Bluetooth earbuds",
                        p.ok_bg,
                        p.ok_fg,
                    );
                }
                if usb_cable_ready {
                    uw::status_pill(
                        ui,
                        "USB Cable Ready (ADB) — zero-jitter USB link detected",
                        uw::with_alpha(p.sig_cyan, 30),
                        p.sig_cyan,
                    );
                }
            });
        }

        if self.host_engine.is_some()
            && should_show_ap_isolation_hint(self.broadcast_zero_peers_since, Instant::now())
        {
            ui.add_space(6.0);
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "No receivers connected after 6s — router AP Isolation or Firewall may be blocking UDP 65530-65532.",
                            )
                            .size(11.5)
                            .color(p.warn_fg),
                        );
                        if ui.small_button("Direct Hotspot").clicked() {
                            let ctx = ui.ctx().clone();
                            self.switch_tab(WorkspaceTab::Network);
                            if !self.direct_hotspot_active && !self.hotspot_task_in_flight {
                                self.dispatch_hotspot_start(&ctx);
                            }
                        }
                        if ui.small_button("USB ADB").clicked() {
                            self.usb_low_latency_pacing = true;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry
                                    .configured_subframes_per_packet
                                    .store(1, Ordering::Relaxed);
                            }
                            self.save_persistent_config();
                            self.show_toast(
                                "USB ADB ready: connect phone via USB with USB Debugging enabled and tap USB ADB in the phone app (or use USB Tethering with no ADB).",
                            );
                        }
            });
        }

        if let Some(hw_banner) = format_host_hardware_delay_banner(
            bt_delay,
            downstream_delay,
            total_lipsync,
            self.auto_bt_video_lipsync,
            cfg!(target_os = "linux"),
        ) {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                uw::status_pill(ui, &hw_banner, p.warn_bg, p.warn_fg);
                #[cfg(target_os = "linux")]
                if bt_delay > 40
                    && !self.auto_bt_video_lipsync
                    && ui.small_button("Enable Video Lip-Sync").clicked()
                {
                    self.auto_bt_video_lipsync = true;
                    self.save_persistent_config();
                }
                #[cfg(target_os = "windows")]
                if bt_delay > 40 {
                    if let Some(hint) = format_windows_bt_lipsync_hint(u32::from(
                        if total_lipsync > 0 {
                            total_lipsync
                        } else {
                            bt_delay
                        },
                    )) {
                        ui.label(
                            egui::RichText::new(hint)
                                .size(11.0)
                                .color(p.muted_text),
                        );
                    }
                }
            });
        }

        // Windows Firewall & Virtual Speaker banners
        #[cfg(target_os = "windows")]
        {
            if !self.windows_firewall_ok {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    uw::status_pill(
                        ui,
                        "Windows Firewall may block phone connections (especially on Public/Hotspot)",
                        p.warn_bg,
                        p.warn_fg,
                    );
                    let fw_lbl = if self.firewall_task_in_flight {
                        "Opening Firewall…"
                    } else {
                        "Allow Through Firewall (UAC)"
                    };
                    if ui
                        .add_enabled(!self.firewall_task_in_flight, egui::Button::new(fw_lbl))
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.dispatch_open_firewall(&ctx);
                    }
                });
            }
            self.render_vbcable_onboarding_card(ui, WorkspaceTab::Broadcast);
        }

        // Rejected Handshakes & Legacy v2 mismatch banner
        let (rejected, v2_mismatch) = self
            .host_engine
            .as_ref()
            .map(|h| {
                (
                    h.telemetry.rejected_handshakes.load(Ordering::Relaxed),
                    h.legacy_v2_mismatch_count(),
                )
            })
            .unwrap_or((0, 0));
        let pin_active = self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
        if v2_mismatch == 0 || rejected > v2_mismatch {
            if let Some(rej_banner) =
                format_host_rejected_handshake_banner(rejected.saturating_sub(v2_mismatch), pin_active)
            {
                ui.add_space(6.0);
                uw::status_pill(ui, &rej_banner, p.warn_bg, p.warn_fg);
            }
        }
        if let Some(v2_banner) = format_legacy_v2_mismatch_banner(v2_mismatch) {
            ui.add_space(6.0);
            if uw::dismissible_warning_banner(ui, dark, &v2_banner) {
                if let Some(ref host) = self.host_engine {
                    host.clear_legacy_v2_mismatch();
                }
            }
        }
    }

    fn render_broadcast_left_column(&mut self, ui: &mut egui::Ui, host_live: bool) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Hero Broadcast Stage: Macro 30px dBFS + Tactile Switch + PPM Meter + Master Fader
        let host_dbfs = self.host_ppm.formatted_dbfs(host_live);
        uw::hero_stage_card(ui, dark, host_live, 0, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("BROADCAST OUTPUT LEVEL")
                            .size(10.0)
                            .strong()
                            .color(p.ink_meta),
                    );
                    ui.label(
                        egui::RichText::new(host_dbfs.as_ref())
                            .size(30.0)
                            .strong()
                            .monospace()
                            .color(if host_live {
                                p.ink_primary
                            } else {
                                p.ink_meta
                            }),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if uw::hardware_on_air_switch(
                        ui,
                        dark,
                        host_live,
                        "START BROADCAST",
                        "STOP BROADCAST",
                    ) {
                        let ctx = ui.ctx().clone();
                        self.toggle_host(Some(&ctx));
                    }
                });
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                // Explicit 440 Hz Diagnostic Tone button next to PPM meter
                let tone_btn = egui::Button::new(
                    egui::RichText::new(if self.use_test_tone {
                        "440 Hz Tone · ON"
                    } else {
                        "440 Hz Tone"
                    })
                    .size(10.5)
                    .strong()
                    .color(if self.use_test_tone {
                        p.sig_amber
                    } else {
                        p.muted_text
                    }),
                )
                .fill(if self.use_test_tone {
                    p.warn_bg
                } else {
                    p.ctrl_fill
                })
                .stroke(egui::Stroke::new(
                    1.0,
                    if self.use_test_tone {
                        p.sig_amber
                    } else {
                        p.seam_strong
                    },
                ))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(tone_btn)
                    .on_hover_text("Inject a 440 Hz sine diagnostic test tone into the broadcast")
                    .clicked()
                {
                    self.use_test_tone = !self.use_test_tone;
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .use_test_tone
                            .store(self.use_test_tone, Ordering::Relaxed);
                    }
                }
                ui.label(
                    egui::RichText::new(&self.host_status_msg)
                        .size(11.0)
                        .color(if host_live { p.ok_fg } else { p.muted_text }),
                );
            });

            ui.add_space(6.0);
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.host_ppm, host_live, &host_dbfs);

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Master Gain")
                        .size(11.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{}%", self.host_master_volume))
                            .size(11.5)
                            .monospace()
                            .strong()
                            .color(p.sig_emerald),
                    );
                });
            });
            let mut vol_f = f32::from(self.host_master_volume);
            let vol_resp =
                uw::machined_fader(ui, dark, &mut vol_f, 0.0..=100.0, 100.0, p.sig_emerald);
            if vol_resp.changed {
                self.host_master_volume = vol_f.round().clamp(0.0, 100.0) as u8;
                if let Some(ref host) = self.host_engine {
                    host.telemetry
                        .host_volume
                        .store(self.host_master_volume, Ordering::Relaxed);
                }
            }
            if vol_resp.committed {
                self.save_persistent_config();
            }
        });

        ui.add_space(8.0);

        // 2. Quality Engine Card
        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("Quality Engine")
                    .size(13.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(4.0);
            self.render_stream_preset_strip(ui, "broadcast_stream_presets");
            ui.add_space(6.0);

            let mode_idx = match self.quality_profile {
                QualityProfile::SmartAuto => 0,
                QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => 1,
                QualityProfile::LowLatencyCompressed => 2,
                QualityProfile::MaxStability24Ghz => 3,
            };
            let modes = [
                ("Smart Auto", "Adaptive"),
                ("Lossless", "PCM"),
                ("Smooth Wi-Fi", "Opus"),
                ("Max Range", "2.4G FEC"),
            ];
            if let Some(chosen) = uw::segmented_mode_bar(
                ui,
                dark,
                mode_idx,
                &modes,
                egui::Id::unique("broadcast_quality_modes"),
            ) {
                let next_profile = match chosen {
                    0 => QualityProfile::SmartAuto,
                    1 => {
                        if self.quality_profile == QualityProfile::StudioLossless24Bit {
                            QualityProfile::StudioLossless24Bit
                        } else {
                            QualityProfile::StudioLossless
                        }
                    }
                    2 => QualityProfile::LowLatencyCompressed,
                    _ => QualityProfile::MaxStability24Ghz,
                };
                self.quality_profile = next_profile;
                self.sync_stream_preset_from_quality_profile(next_profile);
                if let Some(ref host) = self.host_engine {
                    host.telemetry
                        .quality_profile
                        .store(next_profile as u8, Ordering::Relaxed);
                }
                self.save_persistent_config();
            }

            // Profile-specific sub-controls (hide bitrate sub-chips in Smart Auto!)
            match self.quality_profile {
                QualityProfile::SmartAuto => {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Automatically adapts codec & bitrate to real-time Wi-Fi/USB telemetry.",
                        )
                        .size(11.0)
                        .color(p.muted_text),
                    );
                }
                QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("PCM Bit Depth:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.quality_profile == QualityProfile::StudioLossless,
                            "16-bit (1.54 Mbps)",
                        ) {
                            self.quality_profile = QualityProfile::StudioLossless;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.quality_profile.store(
                                    QualityProfile::StudioLossless as u8,
                                    Ordering::Relaxed,
                                );
                            }
                            self.save_persistent_config();
                        }
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.quality_profile == QualityProfile::StudioLossless24Bit,
                            "24-bit Hi-Res (2.30 Mbps)",
                        ) {
                            self.quality_profile = QualityProfile::StudioLossless24Bit;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.quality_profile.store(
                                    QualityProfile::StudioLossless24Bit as u8,
                                    Ordering::Relaxed,
                                );
                            }
                            self.save_persistent_config();
                        }
                    });
                }
                QualityProfile::LowLatencyCompressed => {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Opus Bitrate:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        for kbps in [128u16, 192, 256, 320, 510] {
                            if uw::pill_choice(
                                ui,
                                dark,
                                self.target_bitrate_kbps == kbps,
                                &format!("{kbps} kbps"),
                            ) {
                                self.target_bitrate_kbps = kbps;
                                if let Some(ref host) = self.host_engine {
                                    host.telemetry
                                        .target_bitrate_kbps
                                        .store(kbps, Ordering::Relaxed);
                                }
                                self.save_persistent_config();
                            }
                        }
                    });
                }
                QualityProfile::MaxStability24Ghz => {
                    ui.add_space(6.0);
                    let eff = self.target_bitrate_kbps.clamp(96, 160);
                    ui.label(
                        egui::RichText::new(format!(
                            "Max Range active: effective Opus bitrate clamped to {eff} kbps (saved {} kbps preserved) with 200‰ redundant FEC for congested 2.4 GHz Wi-Fi.",
                            self.target_bitrate_kbps
                        ))
                        .size(11.0)
                        .color(p.muted_text),
                    );
                }
            }
        });

        ui.add_space(8.0);

        // 3. Collapsible Pro Studio Switches Drawer (closed by default)
        uw::studio_card(ui, dark, |ui| {
            let mut summary: Vec<&str> = Vec::new();
            if self.enable_smart_dtx {
                summary.push("DTX");
            }
            if self.usb_low_latency_pacing {
                summary.push("USB-LL");
            }
            if self.enable_group_sync {
                summary.push("Group");
            }
            #[cfg(target_os = "windows")]
            if self.enable_volume_mirror {
                summary.push("Vol-Mirror");
            }
            uw::drawer_header(
                ui,
                dark,
                &mut self.host_pro_codec_open,
                "Pro Studio Switches",
                &summary,
            );
            if self.host_pro_codec_open {
                ui.add_space(6.0);
                ui.separator();
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Smart DTX Silence Suppression",
                    "Pause Wi-Fi packets during pure digital silence to save phone battery",
                    &mut self.enable_smart_dtx,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .enable_smart_dtx
                            .store(self.enable_smart_dtx, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "USB Ultra-Low-Latency Pacing",
                    "Use 1-subframe USB pacing (~2.5 ms) when Android is tethered via USB",
                    &mut self.usb_low_latency_pacing,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .configured_subframes_per_packet
                            .store(if self.usb_low_latency_pacing { 1 } else { 2 }, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                #[cfg(target_os = "linux")]
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Auto Bluetooth Video Lip-Sync (PipeWire)",
                    "Offset desktop video playback to match connected Bluetooth headset delay",
                    &mut self.auto_bt_video_lipsync,
                ) {
                    self.save_persistent_config();
                }
                #[cfg(target_os = "windows")]
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Windows OS Volume Mirror (Virtual Speaker)",
                    "Opt-in: mirror Windows master volume slider to receivers while Virtual Speaker is active",
                    &mut self.enable_volume_mirror,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .set_volume_mirror_enabled(self.enable_volume_mirror);
                    }
                    self.save_persistent_config();
                }
                {
                    let mut trim_f = f32::from(self.manual_lipsync_trim_ms);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Manual Lip-Sync Trim:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        ui.label(
                            egui::RichText::new(format!("{:+} ms", self.manual_lipsync_trim_ms))
                                .size(11.5)
                                .monospace()
                                .color(p.sig_cyan),
                        );
                        if self.manual_lipsync_trim_ms != 0 && ui.small_button("Reset 0").clicked() {
                            self.manual_lipsync_trim_ms = 0;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.set_manual_lipsync_trim_ms(0);
                            }
                            self.save_persistent_config();
                        }
                    });
                    let lipsync_resp = uw::machined_fader(
                        ui,
                        dark,
                        &mut trim_f,
                        f32::from(MANUAL_LIPSYNC_TRIM_MIN_MS)..=f32::from(MANUAL_LIPSYNC_TRIM_MAX_MS),
                        0.0,
                        p.sig_cyan,
                    );
                    if lipsync_resp.changed {
                        self.manual_lipsync_trim_ms = (trim_f.round() as i16)
                            .clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);
                        if let Some(ref host) = self.host_engine {
                            host.telemetry
                                .set_manual_lipsync_trim_ms(self.manual_lipsync_trim_ms);
                        }
                    }
                    if lipsync_resp.committed {
                        self.save_persistent_config();
                    }
                }
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Multi-Room Group Sync",
                    "Add shared jitter alignment window so multiple phones stay phase-locked",
                    &mut self.enable_group_sync,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .enable_group_sync
                            .store(self.enable_group_sync, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                if self.enable_group_sync {
                    let mut trim_f = f32::from(self.group_sync_trim_ms);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Group Sync Trim:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        ui.label(
                            egui::RichText::new(format!("{} ms", self.group_sync_trim_ms))
                                .size(11.5)
                                .monospace()
                                .color(p.sig_cyan),
                        );
                    });
                    let trim_resp = uw::machined_fader(
                        ui,
                        dark,
                        &mut trim_f,
                        0.0..=120.0,
                        f32::from(DEFAULT_GROUP_SYNC_TRIM_MS),
                        p.sig_cyan,
                    );
                    if trim_resp.changed {
                        self.group_sync_trim_ms = trim_f.round().clamp(0.0, 120.0) as u16;
                        if let Some(ref host) = self.host_engine {
                            host.telemetry
                                .manual_group_sync_trim_ms
                                .store(self.group_sync_trim_ms, Ordering::Relaxed);
                        }
                    }
                    if trim_resp.committed {
                        self.save_persistent_config();
                    }
                }
            }
        });
    }

    fn render_broadcast_right_column(&mut self, ui: &mut egui::Ui, clients: &[ConnectedClient]) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Per-Receiver Channel Strips
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Connected Receivers")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                uw::status_pill(
                    ui,
                    &format!("{}", clients.len()),
                    if clients.is_empty() {
                        p.ctrl_fill
                    } else {
                        p.ok_bg
                    },
                    if clients.is_empty() {
                        p.muted_text
                    } else {
                        p.ok_fg
                    },
                );
            });
            ui.add_space(4.0);

            if clients.is_empty() {
                ui.label(
                    egui::RichText::new(if self.host_engine.is_some() {
                        "Waiting for receivers on UDP 65530. Scan the QR code below or tap this PC in the Android app."
                    } else {
                        "Press START BROADCAST to advertise this PC on LAN & USB."
                    })
                    .size(11.5)
                    .color(p.muted_text),
                );
            } else {
                let mut mute_toggle: Option<(SocketAddr, bool)> = None;
                let mut kick_addr: Option<SocketAddr> = None;

                for c in clients {
                    ui.push_id(c.addr, |ui| {
                        egui::Frame::new()
                            .fill(p.bg_deck)
                            .stroke(egui::Stroke::new(1.0, p.card_stroke))
                            .corner_radius(egui::CornerRadius::same(5))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                let eff_loss = c.fec_rate_permille.max(
                                    c.true_loss_permille
                                        .saturating_add(c.late_drop_permille),
                                );
                                let health_col = if eff_loss < 10 {
                                    egui::Color32::from_rgb(16, 185, 129)
                                } else if eff_loss < 50 {
                                    egui::Color32::from_rgb(245, 158, 11)
                                } else {
                                    egui::Color32::from_rgb(239, 68, 68)
                                };
                                let badge = if c.is_usb { "USB" } else { "Wi-Fi" };
                                let badge_bg = uw::with_alpha(p.sig_cyan, 30);
                                let m_lbl = if c.muted { "M · MUTED" } else { "M" };
                                let tight_strip = ui.available_width() < 360.0;

                                if tight_strip {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(10.0, 10.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter()
                                            .circle_filled(dot_rect.center(), 4.0, health_col);
                                        uw::status_pill(ui, badge, badge_bg, p.sig_cyan);
                                        ui.label(
                                            egui::RichText::new(c.addr.to_string())
                                                .size(11.5)
                                                .monospace()
                                                .strong()
                                                .color(p.ink_primary),
                                        );
                                    });
                                    ui.add_space(3.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Vol {}%",
                                                c.client_volume
                                            ))
                                            .size(10.5)
                                            .monospace()
                                            .color(p.muted_text),
                                        );
                                        if uw::pill_choice_colored(
                                            ui,
                                            dark,
                                            c.muted,
                                            m_lbl,
                                            Some(p.sig_amber),
                                        ) {
                                            mute_toggle = Some((c.addr, !c.muted));
                                        }
                                        if ui
                                            .small_button(
                                                egui::RichText::new("×").color(p.danger),
                                            )
                                            .on_hover_text("Disconnect receiver")
                                            .clicked()
                                        {
                                            kick_addr = Some(c.addr);
                                        }
                                    });
                                } else {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        // Link-health dot: green (<1% loss), amber (1-5%), red (>5%).
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(10.0, 10.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter()
                                            .circle_filled(dot_rect.center(), 4.0, health_col);
                                        uw::status_pill(ui, badge, badge_bg, p.sig_cyan);
                                        ui.label(
                                            egui::RichText::new(c.addr.to_string())
                                                .size(12.0)
                                                .monospace()
                                                .strong()
                                                .color(p.ink_primary),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button(
                                                        egui::RichText::new("×").color(p.danger),
                                                    )
                                                    .on_hover_text("Disconnect receiver")
                                                    .clicked()
                                                {
                                                    kick_addr = Some(c.addr);
                                                }
                                                if uw::pill_choice_colored(
                                                    ui,
                                                    dark,
                                                    c.muted,
                                                    m_lbl,
                                                    Some(p.sig_amber),
                                                ) {
                                                    mute_toggle = Some((c.addr, !c.muted));
                                                }
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "Vol {}%",
                                                        c.client_volume
                                                    ))
                                                    .size(10.5)
                                                    .monospace()
                                                    .color(p.muted_text),
                                                );
                                            },
                                        );
                                    });
                                }
                                ui.add_space(3.0);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Loss {:.1}% · BT {} ms · {}",
                                        f32::from(c.fec_rate_permille) / 10.0,
                                        c.bluetooth_delay_ms,
                                        format_client_v3_telemetry(
                                            c.true_loss_permille,
                                            c.late_drop_permille,
                                            c.jitter_p95_us,
                                            c.owd_gradient_ms_x10,
                                        )
                                    ))
                                    .size(10.5)
                                    .monospace()
                                    .color(p.muted_text),
                                );
                            });
                    });
                    ui.add_space(4.0);
                }

                if let Some(ref host) = self.host_engine {
                    if let Some((addr, muted)) = mute_toggle {
                        host.set_client_muted(addr, muted);
                    }
                    if let Some(addr) = kick_addr {
                        host.kick_client(addr);
                    }
                }

                if should_recommend_group_sync(clients.len(), self.enable_group_sync) {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(p.warn_bg)
                        .stroke(egui::Stroke::new(1.0, p.sig_amber))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    egui::RichText::new(
                                        "2+ receivers connected — turn on Multi-Room Group Sync to keep playback in sync.",
                                    )
                                    .size(11.0)
                                    .color(p.warn_fg),
                                );
                                if ui
                                    .small_button(
                                        egui::RichText::new("Enable Group Sync")
                                            .size(11.0)
                                            .strong()
                                            .color(p.ink_primary),
                                    )
                                    .clicked()
                                {
                                    self.enable_group_sync = true;
                                    if let Some(ref host) = self.host_engine {
                                        host.telemetry
                                            .enable_group_sync
                                            .store(true, Ordering::Relaxed);
                                    }
                                    self.save_persistent_config();
                                    self.show_toast("Multi-Room Group Sync enabled".to_string());
                                }
                            });
                        });
                }
            }
        });

        // 2. Empty-state-only inline QR card (0 peers)
        if clients.is_empty() {
            ui.add_space(8.0);
            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Quick Pair Android Phone")
                            .size(13.0)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Enlarge QR").clicked() {
                            self.open_exclusive_modal(ActiveModal::Qr);
                        }
                    });
                });
                ui.add_space(6.0);
                let pin = self.pairing_pin.trim();
                let pin_opt = if self.enable_pin_encryption && !pin.is_empty() {
                    Some(pin)
                } else {
                    None
                };
                if let Some(primary_ip) = self
                    .interfaces
                    .get(self.selected_qr_iface_idx)
                    .or_else(|| self.interfaces.first())
                    .map(|i| i.ip.to_string())
                {
                    let uri = build_qr_connect_uri(&primary_ip, DEFAULT_PORT, pin_opt);
                    ui.horizontal(|ui| {
                        uw::draw_qr_code(ui, &uri, &mut self.qr_cache, 136.0);
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Scan with AudioShare Ultra on Android")
                                    .size(12.0)
                                    .strong()
                                    .color(p.ink_primary),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(format!("{primary_ip}:{DEFAULT_PORT}"))
                                    .size(11.5)
                                    .monospace()
                                    .color(p.sig_cyan),
                            );
                            ui.add_space(4.0);
                            if ui.small_button("Copy URI").clicked() {
                                ui.ctx().copy_text(uri.clone());
                                self.toast =
                                    Some(("Copied Connection URI".into(), Instant::now()));
                            }
                        });
                    });
                } else {
                    ui.label(
                        egui::RichText::new("No active LAN/USB interface detected.")
                            .size(11.5)
                            .color(p.warn_fg),
                    );
                }
            });
        }
    }

    // =====================================================================
    // WORKSPACE 2: LISTEN & STUDIO DSP (CLIENT RX)
    // =====================================================================
    fn render_listen_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let client_live = self.client_engine.is_some();

        // 1. Header Strip: Connection status, Disconnect / Reconnect, PPM Meter & Client Tools
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Listen Receiver & Studio DSP")
                        .size(14.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if client_live {
                        let disc_btn = egui::Button::new(
                            egui::RichText::new("Disconnect")
                                .size(11.5)
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(p.danger)
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui.add(disc_btn).clicked() {
                            self.disconnect_client();
                            self.drift_history = VecDeque::from(vec![0.0; 120]);
                            self.client_status_msg = "Disconnected.".into();
                        }
                    } else if let Some((addr, use_pin)) = self.last_client_addr {
                        let rec_btn = egui::Button::new(
                            egui::RichText::new(format!("Reconnect {addr}"))
                                .size(11.5)
                                .strong()
                                .color(p.sig_cyan),
                        )
                        .fill(p.ctrl_fill)
                        .stroke(egui::Stroke::new(1.0, p.sig_cyan))
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui.add(rec_btn).clicked() {
                            self.usb_buffer_mode = is_usb_subnet_ip(addr.ip());
                            self.connect_client(addr, use_pin);
                        }
                    }
                });
            });

            ui.label(
                egui::RichText::new(&self.client_status_msg)
                    .size(11.5)
                    .color(if client_live { p.ok_fg } else { p.muted_text }),
            );

            // Real Client Auth/Idle (>= 3s) & Hardware Delay Banners
            if let Some(ref client) = self.client_engine {
                let auth_err = client.telemetry.auth_failures.load(Ordering::Relaxed);
                let idle_secs = client
                    .telemetry
                    .seconds_since_last_packet
                    .load(Ordering::Relaxed);
                let pin_active =
                    self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
                if let Some(banner) =
                    format_client_auth_or_idle_banner(auth_err, idle_secs, pin_active)
                {
                    ui.add_space(4.0);
                    uw::status_pill(ui, &banner, p.warn_bg, p.warn_fg);
                }
                let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);
                if let Some(hw_banner) = format_client_hardware_delay_banner(
                    snap.bluetooth_delay_ms,
                    snap.hardware_delay_ms,
                ) {
                    ui.add_space(4.0);
                    uw::status_pill(ui, &hw_banner, p.warn_bg, p.warn_fg);
                }
            }

            let client_dbfs = self.client_ppm.formatted_dbfs(client_live);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("RECEIVE OUTPUT LEVEL")
                        .size(10.0)
                        .strong()
                        .color(p.ink_meta),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(client_dbfs.as_ref())
                            .size(13.0)
                            .strong()
                            .monospace()
                            .color(if client_live { p.ink_primary } else { p.ink_meta }),
                    );
                });
            });
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.client_ppm, client_live, &client_dbfs);

            ui.add_space(6.0);
            let mut ping_clicked = false;
            let mut channel_check_clicked = false;
            let mut snapshot_ring: Option<Arc<Mutex<AudioSnapshotRing>>> = None;

            ui.add_enabled_ui(client_live, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Remote Host:")
                            .size(11.5)
                            .strong()
                            .color(p.muted_text),
                    );
                    if ui.small_button("Prev").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(12, Ordering::Relaxed);
                        }
                    }
                    if ui.small_button("Play / Pause").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(10, Ordering::Relaxed);
                        }
                    }
                    if ui.small_button("Next").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(11, Ordering::Relaxed);
                        }
                    }
                    ui.separator();
                    for (cmd, lbl) in [
                        (1u8, "Auto"),
                        (2, "16-Bit"),
                        (5, "24-Bit"),
                        (3, "Smooth"),
                        (4, "Max Range"),
                    ] {
                        if uw::pill_choice(ui, dark, self.last_remote_mode_cmd == Some(cmd), lbl) {
                            if let Some(ref c) = self.client_engine {
                                c.telemetry
                                    .pending_media_command
                                    .store(cmd, Ordering::Relaxed);
                            }
                            self.last_remote_mode_cmd = Some(cmd);
                            self.toast =
                                Some((format!("Requested host mode: {lbl}"), Instant::now()));
                        }
                    }
                    ui.separator();
                    if ui
                        .small_button("Ping 1 kHz")
                        .on_hover_text("Play 180 ms 1 kHz chime on active speaker role")
                        .clicked()
                    {
                        ping_clicked = true;
                    }
                    if ui
                        .small_button("Channel Check")
                        .on_hover_text(
                            "Play per-role room calibration tonal cadence on active speaker role",
                        )
                        .clicked()
                    {
                        channel_check_clicked = true;
                    }
                    let save_lbl = if self.snapshot_export_in_flight {
                        "Saving WAV…"
                    } else {
                        "Save 30s WAV"
                    };
                    if ui
                        .add_enabled(
                            client_live && !self.snapshot_export_in_flight,
                            egui::Button::new(save_lbl).small(),
                        )
                        .clicked()
                    {
                        if let Some(ref c) = self.client_engine {
                            snapshot_ring = Some(c.snapshot_ring_handle());
                        }
                    }
                });
            });

            if ping_clicked {
                self.trigger_client_ping_chime();
            }
            if channel_check_clicked {
                self.trigger_client_channel_check();
            }
            if let Some(ring) = snapshot_ring {
                self.dispatch_snapshot_wav_export(ring, ui.ctx());
            }
        });

        ui.add_space(8.0);

        // 2. Responsive 2-col -> 1-col (< 920px collapses on Listen)
        let two_col = ui.available_width() >= 920.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_listen_left_column(&mut cols[0]);
                self.render_listen_right_column(&mut cols[1]);
            });
        } else {
            self.render_listen_left_column(ui);
            ui.add_space(8.0);
            self.render_listen_right_column(ui);
        }
    }

    fn render_listen_left_column(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Discovered Hosts + Manual IP / USB
        uw::studio_card(ui, dark, |ui| {
            let discovered = self
                .scanner
                .as_ref()
                .map(|s| s.discovered_hosts())
                .unwrap_or_default();

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Discovered Hosts")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if self.client_manual_ip_open {
                        "Hide Manual IP"
                    } else {
                        "Manual IP / USB"
                    };
                    if uw::pill_choice(ui, dark, self.client_manual_ip_open, lbl) {
                        self.client_manual_ip_open = !self.client_manual_ip_open;
                    }
                });
            });

            ui.add_space(4.0);
            self.render_stream_preset_strip(ui, "listen_stream_presets");
            ui.add_space(4.0);

            if discovered.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Scanning LAN & USB for AudioShare Ultra beacons… Use 'Manual IP / USB' to connect directly.",
                    )
                    .size(11.5)
                    .color(p.muted_text),
                );
                if self.client_engine.is_none()
                    && should_show_ap_isolation_hint(self.listen_zero_hosts_since, Instant::now())
                {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(p.warn_bg)
                        .stroke(egui::Stroke::new(1.0, p.sig_amber))
                        .corner_radius(egui::CornerRadius::same(5))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "No hosts found after 6s — router AP Isolation or Firewall may block discovery.",
                                    )
                                    .size(11.0)
                                    .color(p.warn_fg),
                                );
                                if ui.small_button("Direct Hotspot").clicked() {
                                    self.switch_tab(WorkspaceTab::Network);
                                }
                                if ui.small_button("USB ADB").clicked() {
                                    self.client_manual_ip_open = true;
                                    self.usb_buffer_mode = true;
                                    self.manual_server_ip = format!("127.0.0.1:{}", DEFAULT_PORT);
                                    self.show_toast(
                                        "USB ADB target pre-filled (127.0.0.1) — click Connect.",
                                    );
                                }
                            });
                        });
                }
            } else {
                ui.add_space(4.0);
                for host in &discovered {
                    let is_current = self.client_connected_addr == Some(host.addr)
                        && self.client_engine.is_some();
                    ui.horizontal(|ui| {
                        let badge = if host.is_usb { "USB" } else { "Wi-Fi" };
                        uw::status_pill(
                            ui,
                            badge,
                            uw::with_alpha(p.sig_cyan, 30),
                            p.sig_cyan,
                        );
                        if host.encrypted {
                            let (lock_rect, _) = ui.allocate_exact_size(
                                egui::vec2(10.0, 12.0),
                                egui::Sense::hover(),
                            );
                            uw::paint_lock_icon(ui.painter(), lock_rect.center(), p.ok_fg);
                        }
                        ui.label(
                            egui::RichText::new(format!("{} ({})", host.hostname, host.addr))
                                .size(11.5)
                                .monospace()
                                .color(p.ink_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if is_current {
                                uw::status_pill(ui, "Connected", p.ctrl_fill, p.muted_text);
                            } else if ui.small_button("Connect").clicked() {
                                // Encrypted Host pre-connect PIN guard
                                if host.encrypted
                                    && !(self.enable_pin_encryption
                                        && !self.pairing_pin.trim().is_empty())
                                {
                                    self.show_toast(
                                        "Encrypted host — enable PIN encryption in Network and enter the host's PIN",
                                    );
                                    self.client_status_msg =
                                        "PIN required: enable PIN encryption in Network to connect to this host."
                                            .into();
                                    self.switch_tab(WorkspaceTab::Network);
                                    return;
                                }
                                self.usb_buffer_mode = host.is_usb;
                                self.connect_client(host.addr, host.encrypted);
                            }
                        });
                    });
                    ui.add_space(3.0);
                }
            }

            if self.client_manual_ip_open {
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Host IP:Port").size(11.5).color(p.muted_text));
                    let ip_resp = ui.add_sized(
                        [180.0, 24.0],
                        egui::TextEdit::singleline(&mut self.manual_server_ip),
                    );
                    let enter_connect = ip_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.small_button("Connect").clicked() || enter_connect {
                        match parse_manual_server_addr(&self.manual_server_ip) {
                            Ok(addr) => {
                                self.usb_buffer_mode = is_usb_subnet_ip(addr.ip());
                                self.save_persistent_config();
                                self.connect_client(addr, self.enable_pin_encryption);
                            }
                            Err(msg) => {
                                self.client_status_msg = msg;
                            }
                        }
                    }
                    if ui.small_button("USB Localhost").clicked() {
                        self.manual_server_ip = format!("127.0.0.1:{DEFAULT_PORT}");
                    }
                });
            }
        });

        ui.add_space(8.0);

        // 2. FabFilter-Grade Calibrated Parametric EQ + DSP Switches
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("3-Band Parametric EQ")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Reset Flat").clicked() {
                        self.eq_bass_db = 0.0;
                        self.eq_presence_db = 0.0;
                        self.eq_treble_db = 0.0;
                        self.preamp_gain_db = 0.0;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                        self.save_persistent_config();
                    }
                    if uw::pill_choice_colored(
                        ui,
                        dark,
                        self.dsp_bypass,
                        if self.dsp_bypass {
                            "DSP Bypass · ON"
                        } else {
                            "DSP Bypass"
                        },
                        Some(p.sig_amber),
                    ) {
                        self.dsp_bypass = !self.dsp_bypass;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                    }
                });
            });

            ui.add_space(6.0);
            let eq_resp = uw::draw_parametric_eq(
                ui,
                dark,
                &mut self.eq_bass_db,
                &mut self.eq_presence_db,
                &mut self.eq_treble_db,
                self.preamp_gain_db,
                self.dsp_bypass,
                &mut self.eq_drag_band,
            );
            if eq_resp.changed {
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
            }
            if eq_resp.committed {
                self.save_persistent_config();
            }

            ui.add_space(6.0);
            let mut dsp_changed = false;
            let mut dsp_committed = false;
            // 5 Sound Profile presets (100% parity with v1.1 Studio DSP)
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Sound Profile:")
                        .size(11.5)
                        .strong()
                        .color(p.muted_text),
                );
                for (name, b, pr, t) in [
                    ("Flat (Studio)", 0.0_f32, 0.0_f32, 0.0_f32),
                    ("Bass Boost", 6.5, 0.0, 1.5),
                    ("Vocal / Podcast", -2.0, 5.5, 2.0),
                    ("FPS Footsteps", -3.0, 6.0, 4.5),
                    ("Harman Target", 4.5, 1.5, 3.0),
                ] {
                    let is_preset = (self.eq_bass_db - b).abs() < 0.05
                        && (self.eq_presence_db - pr).abs() < 0.05
                        && (self.eq_treble_db - t).abs() < 0.05;
                    if uw::pill_choice(ui, dark, is_preset, name) {
                        self.eq_bass_db = b;
                        self.eq_presence_db = pr;
                        self.eq_treble_db = t;
                        dsp_changed = true;
                        dsp_committed = true;
                    }
                }
            });

            ui.add_space(6.0);
            let preamp_resp = uw::studio_fader_row(
                ui,
                dark,
                "Pre-Amp Gain",
                "True-Peak Limited",
                &mut self.preamp_gain_db,
                -12.0..=24.0,
            );
            dsp_changed |= preamp_resp.changed;
            dsp_committed |= preamp_resp.committed;
            if self.preamp_gain_db > 6.0 {
                uw::status_pill(
                    ui,
                    "True-Peak Limiter active (> +6 dB Pre-Amp prevents digital clipping)",
                    p.warn_bg,
                    p.warn_fg,
                );
                ui.add_space(4.0);
            }
            let bass_resp = uw::studio_fader_row(
                ui,
                dark,
                "Sub-Bass",
                "90 Hz",
                &mut self.eq_bass_db,
                -12.0..=12.0,
            );
            dsp_changed |= bass_resp.changed;
            dsp_committed |= bass_resp.committed;
            let pres_resp = uw::studio_fader_row(
                ui,
                dark,
                "Vocal Presence",
                "2.5 kHz",
                &mut self.eq_presence_db,
                -12.0..=12.0,
            );
            dsp_changed |= pres_resp.changed;
            dsp_committed |= pres_resp.committed;
            let treb_resp = uw::studio_fader_row(
                ui,
                dark,
                "Treble Air",
                "10 kHz",
                &mut self.eq_treble_db,
                -12.0..=12.0,
            );
            dsp_changed |= treb_resp.changed;
            dsp_committed |= treb_resp.committed;
            if uw::setting_switch_row(
                ui,
                dark,
                "Binaural Crossfeed",
                "Natural speaker-like stereo imaging on headphones",
                &mut self.binaural_crossfeed,
            ) {
                dsp_changed = true;
                dsp_committed = true;
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Night Mode DRC",
                "Compress loud peaks so quiet dialogue stays clear late at night",
                &mut self.night_mode_drc,
            ) {
                dsp_changed = true;
                dsp_committed = true;
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Gaming Hard Lock",
                "Pin jitter cushion to minimum for competitive play (requires clean Wi-Fi/USB)",
                &mut self.gaming_hard_lock,
            ) {
                self.on_gaming_hard_lock_toggled();
                dsp_changed = true;
                dsp_committed = true;
            }
            if dsp_changed {
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
            }
            if dsp_committed {
                self.save_persistent_config();
            }
        });
    }

    fn render_listen_right_column(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Speaker Channel Role Diagram + 5 Accessible Role Buttons
        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("Speaker Channel Role")
                    .size(13.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(6.0);
            if let Some(new_role) =
                uw::draw_speaker_role_diagram(ui, dark, self.channel_role, self.binaural_crossfeed)
            {
                self.channel_role = new_role;
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
                self.save_persistent_config();
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for (role, lbl) in [
                    (ChannelRole::Stereo, "Stereo"),
                    (ChannelRole::LeftMono, "Left"),
                    (ChannelRole::RightMono, "Right"),
                    (ChannelRole::CenterDialogue, "Center"),
                    (ChannelRole::SurroundAmbient, "Surround"),
                ] {
                    if uw::pill_choice(ui, dark, self.channel_role == role, lbl) {
                        self.channel_role = role;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                        self.save_persistent_config();
                    }
                }
            });
        });

        ui.add_space(8.0);

        // 2. Real-Time WSOLA Sequencer Telemetry (4 Tiles) & ASRC Drift Scope (±500 ppm)
        let (pkts, prim, fec, plc, auth_err, drift, dtx, host_vol, group_ms) =
            if let Some(ref client) = self.client_engine {
                (
                    client.telemetry.packets_received.load(Ordering::Relaxed),
                    client
                        .telemetry
                        .primary_frames_played
                        .load(Ordering::Relaxed),
                    client.telemetry.fec_healed_frames.load(Ordering::Relaxed),
                    client
                        .telemetry
                        .plc_extrapolated_frames
                        .load(Ordering::Relaxed),
                    client.telemetry.auth_failures.load(Ordering::Relaxed),
                    client.telemetry.clock_drift_ppm.load(Ordering::Relaxed),
                    client.telemetry.server_dtx_silent.load(Ordering::Relaxed),
                    client.telemetry.host_volume.load(Ordering::Relaxed),
                    client.telemetry.max_group_delay_ms.load(Ordering::Relaxed),
                )
            } else {
                (0, 0, 0, 0, 0, 0, false, 100, 0)
            };

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("WSOLA Sequencer & ASRC Drift Scope")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{:+} ppm", drift))
                            .size(11.5)
                            .monospace()
                            .color(p.sig_cyan),
                    );
                });
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                uw::metric_tile(
                    &mut cols[0],
                    dark,
                    "RX Packets / Lossless",
                    &format!("{pkts} / {prim}"),
                );
                uw::metric_tile(
                    &mut cols[1],
                    dark,
                    "FEC Healed / WSOLA PLC",
                    &format!("{fec} / {plc}"),
                );
            });
            ui.add_space(4.0);
            let state_str = if self.client_engine.is_none() {
                "STANDBY"
            } else if dtx {
                "DTX SLEEP"
            } else {
                "LIVE"
            };
            ui.columns(2, |cols| {
                uw::metric_tile(
                    &mut cols[0],
                    dark,
                    "Clock Lock / Auth Err",
                    &format!("{drift:+4} ppm / {auth_err}"),
                );
                uw::metric_tile(
                    &mut cols[1],
                    dark,
                    "Host Vol / Group Sync",
                    &format!("{host_vol}% / +{group_ms} ms ({state_str})"),
                );
            });
            ui.add_space(6.0);
            uw::draw_drift_oscilloscope(ui, dark, &self.drift_history);
        });
    }

    // =====================================================================
    // WORKSPACE 3: PHONE -> PC (STRICTLY INBOUND)
    // =====================================================================
    fn render_phone_to_pc_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();
        let phone_live = self.phone_mic_receiver.is_some();

        // Stacked non-mutually-exclusive warnings
        if self.loopback_risk_now() {
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "Loopback Feedback Risk: Broadcast (All System Audio) + Phone → Speakers are both active.",
                            )
                            .size(11.5)
                            .strong()
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Stop Phone → Spk"),
                            )
                            .clicked()
                        {
                            self.dispatch_phone_mic_stop(&ctx);
                        }
            });
            ui.add_space(6.0);
        }

        if let Some(ref mic) = self.phone_mic_receiver {
            let auth_fails = mic.auth_failures.load(Ordering::Relaxed);
            let pin_active = self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
            if let Some(auth_banner) = format_phone_mic_auth_banner(auth_fails, pin_active) {
                uw::status_pill(ui, &auth_banner, p.warn_bg, p.warn_fg);
                ui.add_space(6.0);
            }
        }

        #[cfg(target_os = "windows")]
        if phone_live && !self.windows_firewall_ok {
            ui.horizontal_wrapped(|ui| {
                uw::status_pill(
                    ui,
                    "Firewall not open for Wi-Fi mic (UDP 65532) — allow firewall or use USB",
                    p.warn_bg,
                    p.warn_fg,
                );
                if ui
                    .add_enabled(
                        !self.firewall_task_in_flight,
                        egui::Button::new("Allow Firewall (UAC)"),
                    )
                    .clicked()
                {
                    self.dispatch_open_firewall(&ctx);
                }
            });
            ui.add_space(6.0);
        }

        // Windows VB-Cable status & onboarding helper
        #[cfg(target_os = "windows")]
        {
            self.render_vbcable_onboarding_card(ui, WorkspaceTab::PhoneToPc);
            ui.add_space(6.0);
        }

        // Windows VB-Cable missing CTA to switch to Phone -> Speakers
        #[cfg(target_os = "windows")]
        if should_show_vbcable_fallback_banner(
            self.phone_mic_receiver.is_some(),
            &self.phone_rx_status,
        ) {
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "VB-Cable not detected for Virtual Mic — you can still play phone audio on PC speakers.",
                            )
                            .size(11.5)
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Switch to Phone → Speakers"),
                            )
                            .clicked()
                        {
                            self.toggle_phone_rx_mode(PhoneRxRoutingMode::PlayOnPcSpeakers, &ctx);
                        }
            });
            ui.add_space(6.0);
        }

        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_phone_mode_card(
                    &mut cols[0],
                    PhoneRxRoutingMode::VirtualMicForCalls,
                    "Phone Mic (Calls)",
                    "Route phone microphone into PC Virtual Mic for Zoom, Discord & Meet (UDP 65532).",
                    &ctx,
                );
                self.render_phone_mode_card(
                    &mut cols[1],
                    PhoneRxRoutingMode::PlayOnPcSpeakers,
                    "Phone → PC Speakers",
                    "Play phone music, podcasts, or calls directly through your PC speakers (UDP 65532).",
                    &ctx,
                );
            });
        } else {
            self.render_phone_mode_card(
                ui,
                PhoneRxRoutingMode::VirtualMicForCalls,
                "Phone Mic (Calls)",
                "Route phone microphone into PC Virtual Mic for Zoom, Discord & Meet (UDP 65532).",
                &ctx,
            );
            ui.add_space(8.0);
            self.render_phone_mode_card(
                ui,
                PhoneRxRoutingMode::PlayOnPcSpeakers,
                "Phone → PC Speakers",
                "Play phone music, podcasts, or calls directly through your PC speakers (UDP 65532).",
                &ctx,
            );
        }

        ui.add_space(8.0);

        // Live Inbound Meter + Status + Acoustic Sonar Card
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Inbound Phone Audio Level")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(ref mic) = self.phone_mic_receiver {
                        let pkts = mic.mic_packets_received.load(Ordering::Relaxed);
                        uw::status_pill(ui, &format!("RX {pkts} pkts"), p.ok_bg, p.ok_fg);
                    } else {
                        uw::status_pill(ui, "STANDBY", p.ctrl_fill, p.muted_text);
                    }
                });
            });
            let phone_dbfs = self.phone_ppm.formatted_dbfs(phone_live);
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(phone_dbfs.as_ref())
                    .size(22.0)
                    .strong()
                    .monospace()
                    .color(if phone_live { p.ink_primary } else { p.ink_meta }),
            );
            ui.add_space(4.0);
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.phone_ppm, phone_live, &phone_dbfs);
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(&self.phone_rx_status)
                    .size(11.5)
                    .color(if self.phone_rx_status.starts_with("Error:") {
                        p.warn_fg
                    } else {
                        p.muted_text
                    }),
            );

            #[cfg(target_os = "windows")]
            {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Windows Virtual Mic tip: select 'CABLE Output (VB-Audio Virtual Cable)' as your microphone in Discord/Zoom/Windows.",
                    )
                    .size(11.0)
                    .color(p.ink_meta),
                );
            }

            ui.add_space(8.0);
            ui.separator();

            // Voice Processing (RNNoise Denoiser) & Push-To-Talk (PTT) Gate
            if uw::setting_switch_row(
                ui,
                dark,
                "RNNoise AI Voice Denoiser",
                "Suppress fan, keyboard, and room noise on inbound Phone Mic audio",
                &mut self.phone_rx_rnnoise,
            ) {
                if let Some(ref mic) = self.phone_mic_receiver {
                    mic.set_rnnoise_enabled(self.phone_rx_rnnoise);
                }
                self.save_persistent_config();
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Push-To-Talk (PTT) Gate",
                "Mute inbound Phone Mic until the Hold-to-Talk button is pressed",
                &mut self.phone_rx_ptt_mode,
            ) {
                if !self.phone_rx_ptt_mode {
                    self.phone_rx_ptt_active = false;
                }
                if let Some(ref mic) = self.phone_mic_receiver {
                    mic.set_ptt_mode(self.phone_rx_ptt_mode);
                    mic.set_ptt_active(self.phone_rx_ptt_active);
                }
                self.save_persistent_config();
            }
            if self.phone_rx_ptt_mode {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let ptt_btn = egui::Button::new(
                        egui::RichText::new(if self.phone_rx_ptt_active {
                            "PTT LIVE — Release to Mute"
                        } else {
                            "Hold to Talk (PTT)"
                        })
                        .size(12.0)
                        .strong()
                        .color(if self.phone_rx_ptt_active {
                            p.ok_fg
                        } else {
                            p.ink_primary
                        }),
                    )
                    .fill(if self.phone_rx_ptt_active {
                        p.ok_bg
                    } else {
                        p.ctrl_fill
                    });
                    let resp = ui.add_enabled(phone_live, ptt_btn);
                    let next_active = phone_live && resp.is_pointer_button_down_on();
                    if next_active != self.phone_rx_ptt_active {
                        self.phone_rx_ptt_active = next_active;
                        if let Some(ref mic) = self.phone_mic_receiver {
                            mic.set_ptt_active(next_active);
                        }
                    }
                    if !phone_live {
                        ui.label(
                            egui::RichText::new("Start Phone Receiver to use Push-To-Talk.")
                                .size(11.0)
                                .color(p.muted_text),
                        );
                    }
                });
            }

            ui.add_space(8.0);
            ui.separator();

            // One-Way Acoustic Sonar (gated on Host TX + Phone Virtual Mic RX)
            let sonar_ready = is_sonar_probe_ready(
                self.host_engine.is_some(),
                phone_live,
                self.phone_rx_mode,
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("One-Way Acoustic Sonar")
                        .size(12.5)
                        .strong()
                        .color(p.ink_primary),
                );
                if ui
                    .add_enabled(
                        sonar_ready,
                        egui::Button::new("Ping Acoustic Latency (Sonar)"),
                    )
                    .on_hover_text(
                        "Requires Broadcast TX + Phone Mic (Calls) both active. Hold phone near speakers to measure true acoustic one-way latency.",
                    )
                    .clicked()
                {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .trigger_sonar_ping
                            .store(true, Ordering::Relaxed);
                    }
                }
                if let Some(ms) = self.measured_sonar_ms {
                    let age_s = self
                        .measured_sonar_at
                        .map(|t| t.elapsed().as_secs())
                        .unwrap_or(0);
                    uw::status_pill(
                        ui,
                        &format!("Measured One-Way: {:.1} ms ({}s ago)", ms, age_s),
                        p.ok_bg,
                        p.ok_fg,
                    );
                } else if !sonar_ready {
                    ui.label(
                        egui::RichText::new("Start Broadcast TX + Phone Mic to enable Sonar.")
                            .size(11.0)
                            .color(p.muted_text),
                    );
                }
            });
        });
    }

    fn render_phone_mode_card(
        &mut self,
        ui: &mut egui::Ui,
        mode: PhoneRxRoutingMode,
        title: &str,
        desc: &str,
        ctx: &egui::Context,
    ) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let active = self.phone_mic_receiver.is_some() && self.phone_rx_mode == mode;

        egui::Frame::new()
            .fill(p.card_fill)
            .stroke(egui::Stroke::new(
                1.0,
                if active { p.sig_violet } else { p.card_stroke },
            ))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(title)
                            .size(13.5)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_lbl = if self.phone_mic_task_in_flight {
                            "Working…"
                        } else if active {
                            "Stop"
                        } else {
                            "Start"
                        };
                        let btn = egui::Button::new(
                            egui::RichText::new(btn_lbl)
                                .size(11.5)
                                .strong()
                                .color(if active {
                                    egui::Color32::WHITE
                                } else {
                                    p.sig_violet
                                }),
                        )
                        .fill(if active { p.sig_violet } else { p.ctrl_fill })
                        .stroke(egui::Stroke::new(1.0, p.sig_violet))
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui
                            .add_enabled(!self.phone_mic_task_in_flight, btn)
                            .clicked()
                        {
                            self.toggle_phone_rx_mode(mode, ctx);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new(desc).size(11.5).color(p.muted_text));
            });
    }

    // =====================================================================
    // WORKSPACE 4: NETWORK & PIN SECURITY
    // =====================================================================
    fn render_network_workspace(&mut self, ui: &mut egui::Ui) {
        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_network_pin_card(&mut cols[0]);
                cols[0].add_space(8.0);
                self.render_network_hotspot_card(&mut cols[0]);
                self.render_network_adapters_card(&mut cols[1]);
            });
        } else {
            self.render_network_pin_card(ui);
            ui.add_space(8.0);
            self.render_network_adapters_card(ui);
            ui.add_space(8.0);
            self.render_network_hotspot_card(ui);
        }
    }

    fn render_network_pin_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("ChaCha20-Poly1305 PIN Encryption")
                    .size(13.5)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(4.0);

            if uw::setting_switch_row(
                ui,
                dark,
                "Require Pairing PIN",
                "Encrypt Host TX, Client RX, and Phone Mic UDP streams with a shared PIN",
                &mut self.enable_pin_encryption,
            ) {
                self.apply_pin_now();
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Pairing PIN:").size(12.0).color(p.muted_text));
                let resp = ui.add_sized(
                    [130.0, 26.0],
                    egui::TextEdit::singleline(&mut self.pairing_pin).hint_text("e.g. 482910"),
                );
                if resp.changed() {
                    self.pin_dirty = true;
                }
                let enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let lbl = if self.pin_dirty {
                    "Save & Apply PIN *"
                } else {
                    "Apply PIN"
                };
                if ui.button(lbl).clicked() || enter_pressed {
                    self.apply_pin_now();
                }
                if ui.button("New PIN").clicked() {
                    self.pairing_pin = Self::generate_initial_pairing_pin();
                    self.enable_pin_encryption = true;
                    self.apply_pin_now();
                }
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Clearing the PIN and applying automatically disables encryption so PC & Android never disagree.",
                )
                .size(11.0)
                .color(p.muted_text),
            );
        });
    }

    fn render_network_hotspot_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("1-Hop Direct Wi-Fi Hotspot")
                        .size(13.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if self.hotspot_task_in_flight {
                        "Working…"
                    } else if self.direct_hotspot_active {
                        "Stop Hotspot"
                    } else {
                        "Start Hotspot"
                    };
                    if ui
                        .add_enabled(!self.hotspot_task_in_flight, egui::Button::new(lbl))
                        .clicked()
                    {
                        if self.direct_hotspot_active {
                            self.dispatch_hotspot_stop(&ctx);
                        } else {
                            self.dispatch_hotspot_start(&ctx);
                        }
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("SSID:").size(11.5).color(p.muted_text));
                let ssid_resp = ui.add_sized(
                    [150.0, 24.0],
                    egui::TextEdit::singleline(&mut self.hotspot_ssid),
                );
                ui.label(egui::RichText::new("Pass:").size(11.5).color(p.muted_text));
                let pass_resp = ui.add_sized(
                    [130.0, 24.0],
                    egui::TextEdit::singleline(&mut self.hotspot_pass),
                );
                let changed = ssid_resp.changed() || pass_resp.changed();
                let lost_focus = ssid_resp.lost_focus() || pass_resp.lost_focus();
                let enter_pressed = (ssid_resp.has_focus()
                    || pass_resp.has_focus()
                    || lost_focus)
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                self.apply_hotspot_input_events(changed, lost_focus, enter_pressed);
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&self.hotspot_status)
                    .size(11.0)
                    .color(p.muted_text),
            );
        });
    }

    fn render_network_adapters_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Network Interfaces & Firewall")
                        .size(13.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Refresh").clicked() {
                        self.refresh_interfaces_preserving_qr();
                    }
                    if ui.small_button("Pair QR").clicked() {
                        self.open_exclusive_modal(ActiveModal::Qr);
                    }
                });
            });
            ui.add_space(6.0);
            if self.interfaces.is_empty() {
                ui.label(
                    egui::RichText::new("No active LAN or USB adapters found.")
                        .size(11.5)
                        .color(p.warn_fg),
                );
            } else {
                let mut copied_ep: Option<String> = None;
                for (idx, iface) in self.interfaces.iter().enumerate() {
                    let tag = if iface.is_usb_tethering {
                        "[USB]"
                    } else {
                        "[LAN]"
                    };
                    let ep = format!("{}:{}", iface.ip, DEFAULT_PORT);
                    ui.horizontal(|ui| {
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.selected_qr_iface_idx == idx,
                            &format!("{tag} {} · {}", iface.name, ep),
                        ) {
                            self.selected_qr_iface_idx = idx;
                        }
                        if ui.small_button("Copy IP").clicked() {
                            ui.ctx().copy_text(ep.clone());
                            copied_ep = Some(ep);
                        }
                    });
                    ui.add_space(3.0);
                }
                if let Some(ep) = copied_ep {
                    self.show_toast(format!("Copied {ep}"));
                }
            }

            ui.add_space(8.0);
            ui.separator();
            let fw_lbl = if self.firewall_task_in_flight {
                "Configuring Firewall…"
            } else {
                "Configure OS Firewall (UDP 65530–65532)"
            };
            if ui
                .add_enabled(!self.firewall_task_in_flight, egui::Button::new(fw_lbl))
                .clicked()
            {
                self.dispatch_open_firewall(&ctx);
            }
        });
    }

    // =====================================================================
    // NON-STACKING MODALS (Pair QR, Prefs, Latency HUD, Quit Confirm)
    // =====================================================================
    fn render_qr_modal(&mut self, ctx: &egui::Context) {
        self.flush_pin_if_dirty();
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        let modal = egui::Modal::new(egui::Id::unique("studio_qr_modal")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Pair Android Phone via QR Code")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.show_qr_modal = false;
                    }
                });
            });
            ui.add_space(8.0);

            let pin = self.pairing_pin.trim();
            let pin_opt = if self.enable_pin_encryption && !pin.is_empty() {
                Some(pin)
            } else {
                None
            };

            ui.vertical_centered(|ui| {
                if self.interfaces.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, iface) in self.interfaces.iter().enumerate() {
                            let tag = if iface.is_usb_tethering {
                                "[USB]"
                            } else {
                                "[LAN]"
                            };
                            if uw::pill_choice(
                                ui,
                                dark,
                                self.selected_qr_iface_idx == idx,
                                &format!("{tag} {} ({})", iface.name, iface.ip),
                            ) {
                                self.selected_qr_iface_idx = idx;
                            }
                        }
                    });
                    ui.add_space(8.0);
                }

                if let Some(primary_ip) = self
                    .interfaces
                    .get(self.selected_qr_iface_idx)
                    .or_else(|| self.interfaces.first())
                    .map(|i| i.ip.to_string())
                {
                    let uri = build_qr_connect_uri(&primary_ip, DEFAULT_PORT, pin_opt);
                    ui.label("Scan with AudioShare Ultra on Android:");
                    ui.add_space(8.0);
                    uw::draw_qr_code(ui, &uri, &mut self.qr_cache, 220.0);
                    ui.add_space(8.0);
                    uw::status_pill(ui, &uri, p.bg_well, p.sig_cyan);
                    ui.add_space(8.0);
                    if ui.button("Copy Connection URI").clicked() {
                        ui.ctx().copy_text(uri.clone());
                        self.toast = Some(("Copied Connection URI".into(), Instant::now()));
                    }
                } else {
                    ui.label(
                        egui::RichText::new("No active LAN or USB adapter found.")
                            .size(12.0)
                            .color(p.warn_fg),
                    );
                }
            });
        });

        if modal.should_close() {
            self.show_qr_modal = false;
        }
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        let modal = egui::Modal::new(egui::Id::unique("studio_prefs_modal")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Preferences & Diagnostics")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.close_settings_modal();
                    }
                });
            });
            ui.add_space(8.0);

            if uw::setting_switch_row(
                ui,
                dark,
                "Auto-Start Broadcast on Launch",
                "Immediately start Host Server when AudioShare Ultra opens",
                &mut self.autostart_stream_on_launch,
            ) {
                self.save_persistent_config();
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Start App on OS Login",
                "Register AudioShare Ultra in desktop session startup",
                &mut self.os_boot_autostart,
            ) {
                let msg = set_os_boot_autostart(self.os_boot_autostart);
                self.save_persistent_config();
                self.show_toast(msg);
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Minimize on Window Close",
                "Keep active audio stream running in background when closing window",
                &mut self.minimize_on_close,
            ) {
                self.save_persistent_config();
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Carbon-Obsidian Dark Theme",
                "Off = Braun Warm Aluminum daylight console with recessed dark instrument wells",
                &mut self.dark_mode,
            ) {
                uw::apply_studio_theme(ctx, self.dark_mode);
                self.save_persistent_config();
            }

            ui.add_space(8.0);
            ui.separator();
            ui.label(
                egui::RichText::new(format!(
                    "AudioShare Ultra v{} ({}/{})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                ))
                .size(11.5)
                .color(p.muted_text),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copy Diagnostics Report").clicked() {
                    self.copy_diagnostics_report(ctx);
                }
                if self.client_engine.is_some() && ui.button("Copy Wi-Fi Trace CSV").clicked() {
                    self.copy_wifi_trace_csv(ctx);
                }
            });

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                let quit_btn = egui::Button::new(
                    egui::RichText::new("Quit AudioShare Ultra")
                        .size(11.5)
                        .strong()
                        .color(egui::Color32::WHITE),
                )
                .fill(p.danger)
                .corner_radius(egui::CornerRadius::same(4));
                if ui.add(quit_btn).clicked() {
                    self.save_persistent_config();
                    if self.any_stream_active() {
                        self.open_exclusive_modal(ActiveModal::QuitConfirm);
                    } else {
                        self.force_quit = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
        });

        if modal.should_close() {
            self.close_settings_modal();
        }
    }

    fn render_quit_confirm_modal(&mut self, ctx: &egui::Context) {
        let p = uw::Palette::for_mode(self.dark_mode);
        let modal = egui::Modal::new(egui::Id::unique("studio_quit_confirm_modal")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(
                egui::RichText::new("Active Audio Streams Running")
                    .size(14.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Quitting now will stop active broadcast, receive, or phone mic streams.",
                )
                .size(12.0)
                .color(p.muted_text),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    self.show_quit_confirm_modal = false;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let quit_btn = egui::Button::new(
                        egui::RichText::new("Stop Streams & Quit")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(p.danger);
                    if ui.add(quit_btn).clicked() {
                        self.save_persistent_config();
                        self.force_quit = true;
                        self.show_quit_confirm_modal = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });
        if modal.should_close() {
            self.show_quit_confirm_modal = false;
        }
    }

    fn copy_diagnostics_report(&mut self, ctx: &egui::Context) {
        let mut summary = format!(
            "HostMsg : {}\nClientMg: {}",
            self.host_status_msg, self.client_status_msg
        );
        if let Some(ref host) = self.host_engine {
            summary.push('\n');
            summary.push_str(&host.telemetry.diagnostics_summary());
            for c in host.connected_clients() {
                summary.push_str(&format_host_peer_diagnostics_line(&c));
            }
        }
        if let Some(ref client) = self.client_engine {
            summary.push('\n');
            summary.push_str(
                &client
                    .telemetry
                    .diagnostics_summary(DESKTOP_OUTPUT_BUFFER_MS),
            );
        }
        if let Some(ref mic) = self.phone_mic_receiver {
            summary.push_str(&format!(
                "\nPhoneRx : mode={:?} out={} rx_pkts={} peak={}% auth_fail={}",
                self.phone_rx_mode,
                mic.output_device_name,
                mic.mic_packets_received.load(Ordering::Relaxed),
                mic.mic_peak_level_pct.load(Ordering::Relaxed),
                mic.auth_failures.load(Ordering::Relaxed),
            ));
        }
        #[cfg(target_os = "windows")]
        summary.push_str(&format!(
            "\nWinFW   : configured={}",
            self.windows_firewall_ok
        ));
        ctx.copy_text(audioshare_protocol::diagnostics::export_report(&summary));
        self.show_toast("Diagnostics copied to clipboard");
    }

    fn copy_wifi_trace_csv(&mut self, ctx: &egui::Context) {
        if let Some(ref client) = self.client_engine {
            let csv = client.export_trace_csv();
            ctx.copy_text(csv);
            self.show_toast("Packet trace CSV copied");
        }
    }

    fn render_latency_hud_modal(&mut self, ctx: &egui::Context) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let max_h = (ctx.content_rect().height() - 80.0).max(260.0);

        let modal = egui::Modal::new(egui::Id::unique("studio_latency_hud_modal")).show(ctx, |ui| {
            ui.set_width(640.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Latency Breakdown HUD (F12)")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.latency_debug = false;
                    }
                    if self.client_engine.is_some()
                        && ui.small_button("Copy Wi-Fi Trace CSV").clicked()
                    {
                        self.copy_wifi_trace_csv(ctx);
                    }
                    if ui.small_button("Copy Diagnostics").clicked() {
                        self.copy_diagnostics_report(ctx);
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(max_h)
                .show(ui, |ui| {
                    self.render_latency_debug(ui);
                });
        });

        if modal.should_close() {
            self.latency_debug = false;
        }
    }

    fn render_latency_debug(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let mut any_engine = false;

        if let Some(ref host) = self.host_engine {
            any_engine = true;
            let cap_ms = host.telemetry.capture_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let pkt_ms =
                host.telemetry.tx_packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let subframes = host
                .telemetry
                .tx_subframes_per_packet
                .load(Ordering::Relaxed);
            let codec_mode = host.telemetry.active_codec_mode.load(Ordering::Relaxed);
            let codec_name = host_codec_display_name(codec_mode, self.quality_profile);
            let bt_max = host
                .telemetry
                .max_client_bt_delay_ms
                .load(Ordering::Relaxed);
            let downstream_max = host
                .telemetry
                .max_client_downstream_delay_ms
                .load(Ordering::Relaxed);
            let room_trim = host
                .telemetry
                .manual_group_sync_trim_ms
                .load(Ordering::Relaxed);
            let rebinds = host.telemetry.hotplug_rebinds.load(Ordering::Relaxed);
            let max_true_loss = host
                .telemetry
                .max_client_true_loss_permille
                .load(Ordering::Relaxed);
            let max_late_drop = host
                .telemetry
                .max_client_late_drop_permille
                .load(Ordering::Relaxed);
            let max_jitter_p95 = host
                .telemetry
                .max_client_jitter_p95_us
                .load(Ordering::Relaxed);
            let max_owd_grad = host
                .telemetry
                .max_client_owd_gradient_ms_x10
                .load(Ordering::Relaxed);
            let sonar_label = match (
                self.measured_sonar_ms,
                self.measured_sonar_at.map(|t| t.elapsed().as_secs()),
            ) {
                (Some(ms), Some(age)) => format!("{ms:.1} ms ({age}s ago)"),
                (Some(ms), None) => format!("{ms:.1} ms"),
                _ => "not measured".to_string(),
            };

            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Host Pipeline: Capture -> UDP TX")
                            .size(13.5)
                            .strong(),
                    );
                    uw::status_pill(ui, "wire v3 (0xA5)", p.ok_bg, p.ok_fg);
                    uw::status_pill(ui, codec_name, p.ok_bg, p.ok_fg);
                    if host.telemetry.bt_10ms_gate_active.load(Ordering::Relaxed) {
                        uw::status_pill(ui, "BT 10ms Gate", p.warn_bg, p.warn_fg);
                    }
                });
                ui.add_space(4.0);
                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Packetization",
                        &format!("{pkt_ms:.1} ms ({subframes} x {SUBFRAME_MS:.1} ms)"),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Capture Backlog",
                        &format!("{cap_ms:.1} ms"),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Host Pipeline Total",
                        &format!("{:.1} ms ({codec_name})", cap_ms + pkt_ms),
                    );
                });
                ui.add_space(4.0);
                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Downstream Max",
                        &format!("{downstream_max} ms (BT max {bt_max} ms)"),
                    );
                    uw::metric_tile(&mut cols[1], dark, "Room Trim", &format!("+{room_trim} ms"));
                    uw::metric_tile(&mut cols[2], dark, "Acoustic Sonar", &sonar_label);
                    uw::metric_tile(&mut cols[3], dark, "Hotplug Rebinds", &format!("{rebinds}"));
                });
                ui.add_space(4.0);
                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "True Loss (Max)",
                        &format!("{:.1}%", f32::from(max_true_loss) / 10.0),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Late Drop (Max)",
                        &format!("{:.1}%", f32::from(max_late_drop) / 10.0),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Jitter p95 (Max)",
                        &format!("{:.1} ms", f32::from(max_jitter_p95) / 1000.0),
                    );
                    uw::metric_tile(
                        &mut cols[3],
                        dark,
                        "OWD Gradient",
                        &format!("{:+.1} ms", f32::from(max_owd_grad) / 10.0),
                    );
                });
                let clients = host.connected_clients();
                if clients.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("No receivers connected.")
                            .size(11.0)
                            .color(p.muted_text),
                    );
                } else {
                    ui.add_space(6.0);
                    ui.separator();
                    for c in &clients {
                        ui.label(
                            egui::RichText::new(format_host_peer_hud_line(c))
                                .monospace()
                                .size(10.5)
                                .color(p.ink_primary),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "    ASULCTR3: {}",
                                format_client_v3_telemetry(
                                    c.true_loss_permille,
                                    c.late_drop_permille,
                                    c.jitter_p95_us,
                                    c.owd_gradient_ms_x10,
                                )
                            ))
                            .monospace()
                            .size(10.5)
                            .color(p.muted_text),
                        );
                    }
                }
            });
        }

        if any_engine {
            ui.add_space(6.0);
        }

        if let Some(ref client) = self.client_engine {
            any_engine = true;
            let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);

            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Client Pipeline: Ingress -> Speaker")
                            .size(13.5)
                            .strong(),
                    );
                    uw::status_pill(
                        ui,
                        &format!("Estimated One-Way: {:.1} ms", snap.estimated_one_way_ms()),
                        p.ok_bg,
                        p.ok_fg,
                    );
                    uw::status_pill(
                        ui,
                        if snap.prebuffer_ready {
                            "READY"
                        } else {
                            "FILLING"
                        },
                        p.ctrl_fill,
                        p.ink_primary,
                    );
                });
                ui.separator();

                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Sender Packetization",
                        &format!("{:.1} ms ({})", snap.packet_interval_ms, snap.codec_name()),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Network Jitter",
                        &format!("{:.1} ms", snap.network_jitter_ms),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Adaptive Cushion",
                        &format!("{:.1} ms", snap.adaptive_buffer_ms),
                    );
                });

                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Target FIFO",
                        &format!(
                            "{:.1} ms (Group +{:.1} ms)",
                            snap.target_buffer_ms, snap.group_sync_extra_ms
                        ),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Buffered Now",
                        &format!("{:.1} ms", snap.buffered_audio_ms),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Downstream + Lookahead",
                        &format!(
                            "{:.1} ms + {:.1} ms",
                            snap.downstream_stage_ms(),
                            snap.codec_lookahead_ms
                        ),
                    );
                });

                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "DAC Queue",
                        &if snap.hardware_delay_ms > 0 {
                            format!("{} ms (measured)", snap.hardware_delay_ms)
                        } else {
                            "not measured".to_string()
                        },
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Bluetooth Estimate",
                        &if snap.bluetooth_delay_ms > 0 {
                            format!("{} ms (A2DP)", snap.bluetooth_delay_ms)
                        } else {
                            "not routed".to_string()
                        },
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Desktop Output Buffer",
                        &format!("{:.1} ms", snap.output_buffer_ms),
                    );
                    uw::metric_tile(
                        &mut cols[3],
                        dark,
                        "Prebuffer / Codec",
                        &format!(
                            "{} • {}",
                            if snap.prebuffer_ready {
                                "READY"
                            } else {
                                "FILLING"
                            },
                            snap.codec_name()
                        ),
                    );
                });

                let fill = if snap.target_buffer_ms > 0.0 {
                    (snap.buffered_audio_ms / snap.target_buffer_ms).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(fill)
                        .fill(p.sig_cyan)
                        .text(format!(
                            "FIFO Fill: {:.1} / {:.1} ms ({:.0}%)",
                            snap.buffered_audio_ms,
                            snap.target_buffer_ms,
                            fill * 100.0
                        )),
                );

                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Estimate = packetization + target FIFO + max(DAC, BT, desktop output) + codec lookahead. \
                         Group sync is already inside the target FIFO. Excludes one-way network transit and the acoustic air path; use the sonar for end-to-end.",
                    )
                    .size(11.0)
                    .color(p.muted_text),
                );
            });
        }

        if !any_engine {
            uw::studio_card(ui, dark, |ui| {
                ui.label("Start the Host Server or connect to a Client to see live latency.");
            });
        }
    }
}


fn parse_manual_server_addr(raw: &str) -> Result<SocketAddr, String> {
    let raw = raw.trim();
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        if addr.port() == 0 {
            return Err(format!(
                "Invalid host address '{}' — port must be in 1..=65535 (e.g. 192.168.1.5:{})",
                raw, DEFAULT_PORT
            ));
        }
        return Ok(addr);
    }
    raw.parse::<IpAddr>()
        .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        .map_err(|_| {
            format!(
                "Invalid host address '{}' — use IP or IP:PORT (e.g. 192.168.1.5:{})",
                raw, DEFAULT_PORT
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lipsync_hysteresis() {
        assert!(!should_apply_lipsync(0, 0));
        assert!(!should_apply_lipsync(50, 50));
        assert!(
            should_apply_lipsync(5, 0),
            "the first non-zero report must apply"
        );
        assert!(
            should_apply_lipsync(50, 0),
            "the first report after startup must apply"
        );
        assert!(!should_apply_lipsync(55, 50));
        assert!(!should_apply_lipsync(59, 50));
        assert!(should_apply_lipsync(60, 50));
        assert!(
            should_apply_lipsync(0, 50),
            "returning to zero must always apply"
        );
        assert!(
            should_apply_lipsync(5, 60),
            "a large downward change must apply"
        );
    }

    #[test]
    fn test_lipsync_toggle_off_clears_applied_offset() {
        // Enabled: feed the first BT report through, then apply only changes
        // that pass the hysteresis filter.
        assert_eq!(lipsync_offset_to_apply(true, 145, 0), Some(145));
        assert_eq!(lipsync_offset_to_apply(true, 150, 145), None);
        assert_eq!(lipsync_offset_to_apply(true, 160, 145), Some(160));

        // Disabled after a 160 ms offset was applied: the sink must be reset
        // instead of keeping audio 160 ms behind the video forever.
        assert_eq!(lipsync_offset_to_apply(false, 160, 160), Some(0));
        // ... and the reset happens exactly once.
        assert_eq!(lipsync_offset_to_apply(false, 160, 0), None);
        // Disabled before anything was applied: nothing to do.
        assert_eq!(lipsync_offset_to_apply(false, 145, 0), None);
    }

    #[test]
    fn test_format_windows_bt_lipsync_hint() {
        assert_eq!(format_windows_bt_lipsync_hint(0), None);
        let hint = format_windows_bt_lipsync_hint(245).expect("non-zero delay produces hint");
        assert!(hint.contains("-245 ms"), "unexpected hint: {hint}");
        assert!(
            hint.contains(
                "Enable Earbud Gaming / Low-Latency Mode or LE Audio (LC3) to reduce browser lag to ~40-60 ms."
            ),
            "missing low-latency/LC3 tip: {hint}"
        );
    }

    #[test]
    fn test_qr_iface_defaults_to_wifi_and_keeps_manual_choice() {
        let usb = NetworkInterfaceInfo {
            name: "enp0s20f0u1".into(),
            ip: "192.168.42.100".parse().unwrap(),
            is_usb_tethering: true,
        };
        let eth = NetworkInterfaceInfo {
            name: "enp3s0".into(),
            ip: "192.168.1.10".parse().unwrap(),
            is_usb_tethering: false,
        };
        let wifi = NetworkInterfaceInfo {
            name: "wlp2s0".into(),
            ip: "192.168.1.20".parse().unwrap(),
            is_usb_tethering: false,
        };
        // list_valid_host_interfaces() sorts USB first; the QR code must not
        // default to that unreachable RNDIS address.
        let interfaces = vec![usb.clone(), eth, wifi];
        assert_eq!(default_qr_iface_index(&interfaces), 1);
        // An operator selection survives a refresh, but a vanished index falls
        // back to the Wi-Fi/LAN default.
        assert_eq!(refreshed_qr_iface_index(&interfaces, 2), 2);
        assert_eq!(refreshed_qr_iface_index(&interfaces, 99), 1);
        assert_eq!(default_qr_iface_index(&[usb]), 0);
        assert_eq!(default_qr_iface_index(&[]), 0);
    }

    #[test]
    fn test_desktop_config_string_parser() {
        let mut app = AudioShareApp::test_instance();
        let config_sample = "\
dark_mode=false
minimize_on_close=true
autostart_stream_on_launch=true
os_boot_autostart=false
hotspot_ssid=AudioShare_Direct
hotspot_pass=pass1234
quality_profile=4
prefer_opus=true
target_bitrate_kbps=320
usb_low_latency_pacing=true
enable_smart_dtx=false
enable_virtual_speaker=true
auto_bt_video_lipsync=true
host_master_volume=75
enable_pin_encryption=true
pairing_pin=9999
manual_server_ip=192.168.1.50:65530
preamp_gain_db=6.5
eq_bass_db=3.0
eq_presence_db=-2.0
eq_treble_db=4.5
channel_role=1
binaural_crossfeed=true
night_mode_drc=true
latency_debug=true
gaming_hard_lock=true
enable_group_sync=false
group_sync_trim_ms=45
phone_rx_mode=1
";
        app.parse_config_string(config_sample);
        assert!(!app.dark_mode);
        assert!(app.minimize_on_close);
        assert!(app.autostart_stream_on_launch);
        assert!(!app.os_boot_autostart);
        assert_eq!(app.hotspot_ssid, "AudioShare_Direct");
        assert_eq!(app.hotspot_pass, "pass1234");
        assert_eq!(app.quality_profile, QualityProfile::StudioLossless24Bit);
        assert!(app.prefer_opus);
        assert_eq!(app.target_bitrate_kbps, 320);
        assert!(app.usb_low_latency_pacing);
        assert!(!app.enable_smart_dtx);
        assert!(app.enable_virtual_speaker);
        assert!(!app.enable_group_sync);
        assert_eq!(app.group_sync_trim_ms, 45);
        assert_eq!(app.host_master_volume, 75);
        assert!(app.enable_pin_encryption);
        assert_eq!(app.pairing_pin, "9999");
        assert_eq!(app.manual_server_ip, "192.168.1.50:65530");
        assert!((app.preamp_gain_db - 6.5).abs() < 1e-4);
        assert!((app.eq_bass_db - 3.0).abs() < 1e-4);
        assert!((app.eq_presence_db - (-2.0)).abs() < 1e-4);
        assert!((app.eq_treble_db - 4.5).abs() < 1e-4);
        assert_eq!(app.channel_role, ChannelRole::LeftMono);
        assert!(app.binaural_crossfeed);
        assert!(app.night_mode_drc);
        assert!(!app.latency_debug);
        assert!(app.gaming_hard_lock);
        assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
    }

    #[test]
    fn test_prefer_opus_config_always_migrates_to_true() {
        let mut app = AudioShareApp::test_instance();
        // Legacy VBR opt-outs and arbitrary values must all migrate to Opus:
        // Pure-Rust VBR is no longer a user-selectable codec backend.
        app.parse_config_string("prefer_opus=false\n");
        assert!(app.prefer_opus);
        app.parse_config_string("prefer_opus=1\n");
        assert!(app.prefer_opus);
        app.parse_config_string("prefer_opus=anything\n");
        assert!(app.prefer_opus);
        app.parse_config_string("prefer_opus=\n");
        assert!(app.prefer_opus);
    }

    #[test]
    fn test_desktop_config_string_parser_bitrate_clamping() {
        let mut app = AudioShareApp::test_instance();
        // Lower bound clamp (min 96)
        app.parse_config_string("target_bitrate_kbps=32\n");
        assert_eq!(app.target_bitrate_kbps, 96);

        // Upper bound clamp (max 320)
        app.parse_config_string("target_bitrate_kbps=1000\n");
        assert_eq!(app.target_bitrate_kbps, 510);

        // Within range
        app.parse_config_string("target_bitrate_kbps=160\n");
        assert_eq!(app.target_bitrate_kbps, 160);
    }

    #[test]
    fn test_app_selection_pid_retention_across_refresh() {
        let app1 = AudioAppEntry {
            id: 1,
            pid: 1001,
            name: "Browser".into(),
        };
        let app2 = AudioAppEntry {
            id: 2,
            pid: 2002,
            name: "Music Player".into(),
        };
        let app3 = AudioAppEntry {
            id: 3,
            pid: 3003,
            name: "Game".into(),
        };

        let audio_apps_initial = [app1.clone(), app2.clone(), app3.clone()];
        // Select app2 (index 1, PID 2002)
        let selected_app_idx = Some(1);
        let prev_pid = selected_app_idx.and_then(|idx| audio_apps_initial.get(idx).map(|a| a.pid));
        assert_eq!(prev_pid, Some(2002));

        // After refresh, Browser (app1) closed, and a new app (Chat) opened before Music Player
        let app_chat = AudioAppEntry {
            id: 4,
            pid: 4004,
            name: "Chat".into(),
        };
        let audio_apps_refreshed = [app_chat, app2.clone(), app3.clone()];

        // With PID-based preservation:
        let new_selected_idx = prev_pid.and_then(|pid| {
            audio_apps_refreshed.iter().position(|a| a.pid == pid)
        });
        assert_eq!(new_selected_idx, Some(1)); // Still points to Music Player (PID 2002)

        // Now test when Music Player (PID 2002) exits entirely
        let audio_apps_closed = [app3.clone()];
        let closed_selected_idx = prev_pid.and_then(|pid| {
            audio_apps_closed.iter().position(|a| a.pid == pid)
        });
        assert_eq!(closed_selected_idx, None);
    }

    #[test]
    fn test_pairing_pin_effective_resolution() {
        fn effective_pin(enabled: bool, pin: &str) -> Option<&str> {
            if enabled && !pin.trim().is_empty() {
                Some(pin)
            } else {
                None
            }
        }

        assert_eq!(effective_pin(true, "1234"), Some("1234"));
        assert_eq!(effective_pin(true, "  "), None);
        assert_eq!(effective_pin(true, ""), None);
        assert_eq!(effective_pin(false, "1234"), None);
        assert_eq!(effective_pin(false, ""), None);
    }

    #[test]
    fn test_effective_client_pin_respects_open_host_flag() {
        // Discovered open host (use_pin = false) ignores local host PIN encryption.
        assert_eq!(effective_client_pin(false, true, "482910"), None);
        // Encrypted host or manual IP with encryption ON uses trimmed PIN.
        assert_eq!(effective_client_pin(true, true, " 482910 "), Some("482910"));
        assert_eq!(effective_client_pin(true, false, "482910"), None);
        assert_eq!(effective_client_pin(true, true, "   "), None);
    }

    fn icon_pixel(icon: &egui::IconData, x: usize, y: usize) -> [u8; 4] {
        let idx = (y * icon.width as usize + x) * 4;
        [
            icon.rgba[idx],
            icon.rgba[idx + 1],
            icon.rgba[idx + 2],
            icon.rgba[idx + 3],
        ]
    }

    #[test]
    fn test_window_icon_dimensions_and_corners() {
        let icon = build_studio_window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
            assert_eq!(
                icon_pixel(&icon, x, y)[3],
                0,
                "corner ({x},{y}) must be transparent"
            );
        }
    }

    #[test]
    fn test_window_icon_center_bar_is_white() {
        let icon = build_studio_window_icon();
        let p = icon_pixel(&icon, 32, 32);
        assert_eq!(p[3], 255);
        assert!(
            p[0] > 240 && p[1] > 240 && p[2] > 240,
            "center lossless bar must be white, got {p:?}"
        );
    }

    #[test]
    fn test_window_icon_arcs_use_cyan_and_emerald_brand_colors() {
        let icon = build_studio_window_icon();
        let left = icon_pixel(&icon, 10, 32);
        assert_eq!(left[3], 255);
        assert!(
            left[2] > 220 && left[1] > 130,
            "left transmission arc must stay cyan/blue, got {left:?}"
        );
        let right = icon_pixel(&icon, 54, 32);
        assert_eq!(right[3], 255);
        assert!(
            right[1] > 130 && right[1] > right[2],
            "right receiver arc must stay emerald, got {right:?}"
        );
    }

    #[test]
    fn test_window_icon_stereo_bars_use_brand_colors() {
        let icon = build_studio_window_icon();
        let left = icon_pixel(&icon, 26, 32);
        assert!(
            left[2] > 220 && left[1] > 150,
            "left bar must be cyan, got {left:?}"
        );
        let right = icon_pixel(&icon, 38, 32);
        assert!(
            right[1] > 180 && right[2] < 190,
            "right bar must be emerald, got {right:?}"
        );
    }

    #[test]
    fn test_parse_config_disables_encryption_when_pin_empty() {
        let mut app = AudioShareApp::test_instance();
        app.parse_config_string("enable_pin_encryption=true
pairing_pin=   
");
        assert!(!app.enable_pin_encryption);
        assert!(app.pairing_pin.is_empty());

        app.parse_config_string("enable_pin_encryption=true
pairing_pin=482910
");
        assert!(app.enable_pin_encryption);
        assert_eq!(app.pairing_pin, "482910");
    }

    #[test]
    fn test_build_client_startup_options_seeds_all_dsp_and_gaming_lock() {
        let mut app = AudioShareApp::test_instance();
        app.eq_bass_db = 3.5;
        app.eq_presence_db = -1.5;
        app.eq_treble_db = 2.0;
        app.channel_role = ChannelRole::RightMono;
        app.binaural_crossfeed = true;
        app.night_mode_drc = true;
        app.gaming_hard_lock = true;

        let opts = app.build_client_startup_options();
        assert_eq!(opts.eq_bass_db_tenths, 35);
        assert_eq!(opts.eq_presence_db_tenths, -15);
        assert_eq!(opts.eq_treble_db_tenths, 20);
        assert_eq!(opts.channel_role, ChannelRole::RightMono as u8);
        assert!(opts.enable_binaural_crossfeed);
        assert!(opts.enable_night_mode);
        // Host-authoritative connect: stale local gaming_hard_lock must not be pushed on join.
        assert!(!opts.gaming_mode_hard_lock);
    }

    #[test]
    fn test_window_icon_opaque_pixels_are_never_black() {
        let icon = build_studio_window_icon();
        for (i, chunk) in icon.rgba.as_chunks::<4>().0.iter().enumerate() {
            if chunk[3] > 0 {
                assert!(
                    chunk[0] > 0 || chunk[1] > 0 || chunk[2] > 0,
                    "opaque black pixel at index {i}"
                );
            }
        }
    }

    #[test]
    fn test_bg_task_state_machine_clears_busy_flags_and_updates_status() {
        let mut app = AudioShareApp::test_instance();
        app.audio_apps = vec![
            AudioAppEntry { id: 10, pid: 1001, name: "Firefox".into() },
            AudioAppEntry { id: 20, pid: 2002, name: "Spotify".into() },
        ];

        // 1. Firewall task completion clears busy flag and raises toast.
        app.firewall_task_in_flight = true;
        assert!(app.has_bg_task_in_flight());
        assert!(!app.apply_bg_task_result(BgTaskResult::Firewall {
            msg: "Firewall rules applied".into(),
            firewall_ok: true,
        }));
        assert!(!app.firewall_task_in_flight);
        assert_eq!(
            app.toast.as_ref().map(|(m, _)| m.as_str()),
            Some("Firewall rules applied")
        );

        // 2. Hotspot start error clears busy flag without marking active.
        app.hotspot_task_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::HotspotStart {
            result: Err("No 5GHz adapter".into()),
        }));
        assert!(!app.hotspot_task_in_flight);
        assert!(!app.direct_hotspot_active);
        assert!(app.hotspot_status.contains("No 5GHz adapter"));

        // 3. Per-app route completion selects app and clears busy flag.
        app.app_route_task_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::AppRoute {
            session_gen: app.app_route_session_gen,
            app_id: 20,
            app_pid: 2002,
            result: Ok("Isolated Spotify".into()),
        }));
        assert!(!app.app_route_task_in_flight);
        assert_eq!(app.selected_app_idx, Some(1));
        assert_eq!(app.app_route_status, "Isolated Spotify");

        // 4. Per-app route failure preserves previous selection and clears busy flag.
        app.app_route_task_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::AppRoute {
            session_gen: app.app_route_session_gen,
            app_id: 10,
            app_pid: 1001,
            result: Err("pactl failed".into()),
        }));
        assert!(!app.app_route_task_in_flight);
        assert_eq!(app.selected_app_idx, Some(1));
        assert_eq!(app.app_route_status, "pactl failed");

        // 5. App restore completion clears busy flag and updates status.
        app.app_route_task_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::AppRestore {
            msg: "Capturing Full System Audio".into(),
        }));
        assert!(!app.app_route_task_in_flight);
        assert_eq!(app.app_route_status, "Capturing Full System Audio");

        // 6. Phone mic start failure restores fallback mode and clears busy flag.
        app.phone_mic_task_in_flight = true;
        app.phone_rx_mode = PhoneRxRoutingMode::VirtualMicForCalls;
        assert!(!app.apply_bg_task_result(BgTaskResult::PhoneMicStart {
            requested_mode: PhoneRxRoutingMode::VirtualMicForCalls,
            fallback_mode: PhoneRxRoutingMode::PlayOnPcSpeakers,
            result: Err("Audio device busy".into()),
        }));
        assert!(!app.phone_mic_task_in_flight);
        assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
        assert!(app.phone_rx_status.contains("Audio device busy"));

        // 7. Phone mic stop clears busy flag and updates status.
        app.phone_mic_task_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::PhoneMicStop));
        assert!(!app.phone_mic_task_in_flight);
        assert_eq!(app.phone_rx_status, "Phone receiver stopped.");
        assert!(!app.has_bg_task_in_flight());
    }

    #[test]
    fn test_bg_task_audio_apps_refresh_requests_restore_when_selected_app_exits() {
        let mut app = AudioShareApp::test_instance();
        app.audio_apps = vec![
            AudioAppEntry { id: 1, pid: 101, name: "Browser".into() },
            AudioAppEntry { id: 2, pid: 202, name: "Player".into() },
        ];
        app.selected_app_idx = Some(1);
        app.audio_apps_task_in_flight = true;

        // Player (id 2, pid 202) exited -> apply_bg_task_result must clear busy
        // flag, clear selected_app_idx, and return true so caller dispatches
        // non-blocking restore instead of blocking inline.
        let needs_restore = app.apply_bg_task_result(BgTaskResult::AudioApps {
            apps: vec![AudioAppEntry { id: 1, pid: 101, name: "Browser".into() }],
        });
        assert!(!app.audio_apps_task_in_flight);
        assert_eq!(app.selected_app_idx, None);
        assert!(needs_restore);
    }

    #[test]
    fn test_shutdown_resources_clears_busy_flags_and_is_idempotent() {
        let mut app = AudioShareApp::test_instance();
        app.firewall_task_in_flight = true;
        app.audio_apps_task_in_flight = true;
        app.app_route_task_in_flight = true;
        app.phone_mic_task_in_flight = true;
        assert!(app.has_bg_task_in_flight());

        app.shutdown_resources();
        assert!(app.shutdown_requested.load(Ordering::Acquire));
        assert!(!app.has_bg_task_in_flight());

        // Calling shutdown_resources again (e.g. Drop after on_exit) is a no-op.
        app.shutdown_resources();
        assert!(app.shutdown_requested.load(Ordering::Acquire));
        assert!(!app.has_bg_task_in_flight());
    }

    #[test]
    fn test_status_banners_distinguish_pin_and_hardware_delay_from_wifi() {
        // Host hardware / Bluetooth delay banners
        assert_eq!(format_host_hardware_delay_banner(0, 0, 0, true, true), None);
        let bt_linux = format_host_hardware_delay_banner(180, 180, 195, true, true)
            .expect("BT delay > 40ms must show banner");
        assert!(bt_linux.contains("180 ms"));
        assert!(bt_linux.contains("not Wi-Fi lag"));
        assert!(bt_linux.contains("+195 ms"));

        let bt_win = format_host_hardware_delay_banner(55, 55, 70, false, false)
            .expect("LE Audio BT delay > 40ms must show banner");
        assert!(bt_win.contains("LE/Low-Latency"));
        assert!(bt_win.contains("not Wi-Fi lag"));

        let dolby = format_host_hardware_delay_banner(0, 95, 110, true, false)
            .expect("Non-BT hardware/Dolby delay > 40ms must show banner");
        assert!(dolby.contains("Dolby"));
        assert!(dolby.contains("95 ms"));
        assert!(dolby.contains("not Wi-Fi lag"));

        // Host rejected handshake / PIN mismatch banner
        assert_eq!(format_host_rejected_handshake_banner(0, true), None);
        let rej_pin = format_host_rejected_handshake_banner(3, true).unwrap();
        assert!(rej_pin.contains("PIN mismatch"));
        assert!(rej_pin.contains("not a Wi-Fi issue"));

        // Phone mic auth mismatch banner
        assert_eq!(format_phone_mic_auth_banner(0, true), None);
        let mic_pin = format_phone_mic_auth_banner(4, true).unwrap();
        assert!(mic_pin.contains("PIN mismatch"));
        assert!(mic_pin.contains("not a Wi-Fi drop"));

        // Client auth vs idle banner
        assert_eq!(format_client_auth_or_idle_banner(0, 0, true), None);
        let client_pin = format_client_auth_or_idle_banner(2, 5, true).unwrap();
        assert!(client_pin.contains("PIN mismatch"));
        assert!(client_pin.contains("not a Wi-Fi disconnect"));
        let client_idle = format_client_auth_or_idle_banner(0, 5, true).unwrap();
        assert!(client_idle.contains("Wi-Fi/USB"));

        // Client hardware delay banner
        assert_eq!(format_client_hardware_delay_banner(0, 20), None);
        let client_bt = format_client_hardware_delay_banner(160, 0).unwrap();
        assert!(client_bt.contains("Bluetooth"));
        assert!(client_bt.contains("not Wi-Fi lag"));
        let client_hw = format_client_hardware_delay_banner(0, 85).unwrap();
        assert!(client_hw.contains("Dolby"));
        assert!(client_hw.contains("not Wi-Fi lag"));
    }

    #[test]
    fn test_legacy_v2_mismatch_banner_and_asulctr3_telemetry_formatting() {
        assert_eq!(format_legacy_v2_mismatch_banner(0), None);
        let single = format_legacy_v2_mismatch_banner(1).expect("count=1 must show banner");
        assert_eq!(
            single,
            "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5)."
        );
        let multi = format_legacy_v2_mismatch_banner(5).expect("count=5 must show banner");
        assert!(multi.contains(
            "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5)."
        ));
        assert!(multi.contains("5 packets blocked"));

        assert_eq!(
            format_client_v3_telemetry(18, 12, 14_500, 45),
            "True Loss 1.8% • Late Drop 1.2% • Jitter p95 14.5 ms • OWD +4.5 ms"
        );
        assert_eq!(
            format_client_v3_telemetry(0, 0, 0, -12),
            "True Loss 0.0% • Late Drop 0.0% • Jitter p95 0.0 ms • OWD -1.2 ms"
        );
    }

    #[test]
    fn test_snapshot_wav_filename_is_sanitized_and_timestamped() {
        let name = build_snapshot_wav_filename(1_734_567_890);
        assert_eq!(name, "audioshare-snapshot-1734567890.wav");
        assert!(name.ends_with(".wav"));
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(!name.contains(' '));
        assert!(name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'));
    }

    #[test]
    fn test_write_snapshot_wav_writes_valid_riff_and_rejects_empty_or_invalid() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "audioshare-wav-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create temp test dir");

        // 1. Empty slice rejected cleanly with no file created.
        let empty_err = write_snapshot_wav_to_dir(&tmp_dir, &[], 1_700_000_001)
            .expect_err("empty WAV must be rejected");
        assert!(empty_err.to_lowercase().contains("no audio"));
        assert!(!tmp_dir
            .join(build_snapshot_wav_filename(1_700_000_001))
            .exists());

        // 2. Header-only (44 bytes, 0 PCM payload) rejected cleanly.
        let mut header_only = vec![0u8; 44];
        header_only[0..4].copy_from_slice(b"RIFF");
        header_only[4..8].copy_from_slice(&36u32.to_le_bytes());
        header_only[8..12].copy_from_slice(b"WAVE");
        let hdr_err = write_snapshot_wav_to_dir(&tmp_dir, &header_only, 1_700_000_002)
            .expect_err("header-only WAV must be rejected");
        assert!(hdr_err.to_lowercase().contains("no audio"));
        assert!(!tmp_dir
            .join(build_snapshot_wav_filename(1_700_000_002))
            .exists());

        // 3. Non-RIFF payload rejected cleanly.
        let bogus = vec![0x42u8; 64];
        let bogus_err = write_snapshot_wav_to_dir(&tmp_dir, &bogus, 1_700_000_003)
            .expect_err("non-RIFF payload must be rejected");
        assert!(bogus_err.to_lowercase().contains("invalid wav"));

        // 4. Valid RIFF/WAVE bytes with PCM samples written verbatim.
        let mut valid_wav = header_only;
        valid_wav[4..8].copy_from_slice(&44u32.to_le_bytes());
        valid_wav.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
        let saved_path = write_snapshot_wav_to_dir(&tmp_dir, &valid_wav, 1_700_000_004)
            .expect("valid RIFF/WAVE must succeed");
        assert_eq!(
            saved_path.file_name().and_then(|n| n.to_str()),
            Some("audioshare-snapshot-1700000004.wav")
        );
        let on_disk = std::fs::read(&saved_path).expect("read saved WAV");
        assert_eq!(on_disk, valid_wav);
        assert_eq!(&on_disk[0..4], b"RIFF");
        assert_eq!(&on_disk[8..12], b"WAVE");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_ping_and_snapshot_state_helpers_and_bg_task_machine() {
        assert!(format_ping_chime_status(ChannelRole::Stereo).contains("1 kHz"));
        assert!(format_ping_chime_status(ChannelRole::LeftMono).contains("Left"));
        assert!(format_ping_chime_status(ChannelRole::RightMono).contains("Right"));
        assert!(format_ping_chime_status(ChannelRole::CenterDialogue).contains("Center"));
        assert!(format_ping_chime_status(ChannelRole::SurroundAmbient).contains("Surround"));

        let ok_msg = format_snapshot_export_status(&Ok(std::path::PathBuf::from(
            "/tmp/audioshare-snapshot-12345.wav",
        )));
        assert!(ok_msg.contains("tmp/audioshare-snapshot-12345.wav"));
        let err_msg = format_snapshot_export_status(&Err("disk full".into()));
        assert!(err_msg.contains("disk full"));

        assert!(format_channel_check_status(ChannelRole::Stereo).contains("660"));
        assert!(format_channel_check_status(ChannelRole::LeftMono).contains("523"));
        assert!(format_channel_check_status(ChannelRole::RightMono).contains("659"));
        assert!(format_channel_check_status(ChannelRole::CenterDialogue).contains("784"));
        assert!(format_channel_check_status(ChannelRole::SurroundAmbient).contains("440"));

        // Triggering ping when disconnected is a safe no-op returning false.
        let mut app = AudioShareApp::test_instance();
        assert!(!app.trigger_client_ping_chime());
        assert!(!app.trigger_client_channel_check());

        // When disconnected (client_engine is None), SnapshotExport clears the busy flag
        // and displays the toast, without clobbering client_status_msg.
        app.client_status_msg = "Disconnected.".into();
        app.snapshot_export_in_flight = true;
        assert!(app.has_bg_task_in_flight());
        assert!(!app.apply_bg_task_result(BgTaskResult::SnapshotExport {
            result: Ok(std::path::PathBuf::from(
                "/tmp/audioshare-snapshot-99999.wav",
            )),
        }));
        assert!(!app.snapshot_export_in_flight);
        assert!(!app.has_bg_task_in_flight());
        assert_eq!(app.client_status_msg, "Disconnected.");
        assert!(app
            .toast
            .as_ref()
            .map(|(m, _)| m.contains("tmp/audioshare-snapshot-99999.wav"))
            .unwrap_or(false));

        // SnapshotExport error after disconnect also clears busy flag and shows toast
        // without clobbering client_status_msg.
        app.snapshot_export_in_flight = true;
        assert!(!app.apply_bg_task_result(BgTaskResult::SnapshotExport {
            result: Err("No audio captured yet".into()),
        }));
        assert!(!app.snapshot_export_in_flight);
        assert_eq!(app.client_status_msg, "Disconnected.");
        assert!(app
            .toast
            .as_ref()
            .map(|(m, _)| m.contains("No audio captured yet"))
            .unwrap_or(false));

        // shutdown_resources clears snapshot_export_in_flight.
        app.snapshot_export_in_flight = true;
        app.shutdown_resources();
        assert!(!app.snapshot_export_in_flight);
    }

    #[test]
    fn test_write_snapshot_wav_avoids_same_second_filename_collisions() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "audioshare-wav-collision-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create temp collision test dir");

        let make_wav = |payload: &[u8]| -> Vec<u8> {
            let mut wav = vec![0u8; 44];
            wav[0..4].copy_from_slice(b"RIFF");
            wav[4..8].copy_from_slice(&((36 + payload.len()) as u32).to_le_bytes());
            wav[8..12].copy_from_slice(b"WAVE");
            wav.extend_from_slice(payload);
            wav
        };

        let ts = 1_734_567_899;
        let wav1 = make_wav(&[0x11, 0x22, 0x33, 0x44]);
        let wav2 = make_wav(&[0x55, 0x66, 0x77, 0x88]);
        let wav3 = make_wav(&[0x99, 0xAA, 0xBB, 0xCC]);

        let p1 = write_snapshot_wav_to_dir(&tmp_dir, &wav1, ts).expect("first write succeeds");
        let p2 = write_snapshot_wav_to_dir(&tmp_dir, &wav2, ts).expect("second write succeeds");
        let p3 = write_snapshot_wav_to_dir(&tmp_dir, &wav3, ts).expect("third write succeeds");

        assert_ne!(p1, p2);
        assert_ne!(p2, p3);
        assert_ne!(p1, p3);
        assert_eq!(
            p1.file_name().and_then(|n| n.to_str()),
            Some("audioshare-snapshot-1734567899.wav")
        );
        assert_eq!(
            p2.file_name().and_then(|n| n.to_str()),
            Some("audioshare-snapshot-1734567899-1.wav")
        );
        assert_eq!(
            p3.file_name().and_then(|n| n.to_str()),
            Some("audioshare-snapshot-1734567899-2.wav")
        );

        assert_eq!(std::fs::read(&p1).expect("read p1"), wav1);
        assert_eq!(std::fs::read(&p2).expect("read p2"), wav2);
        assert_eq!(std::fs::read(&p3).expect("read p3"), wav3);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_live_client_session_key_update_skips_unencrypted_host_and_resets_on_disconnect() {
        let key = SessionKey::from_pin("482910");
        assert!(live_client_session_key_update(false, Some(key.clone())).is_none());
        assert!(live_client_session_key_update(false, None).is_none());
        assert!(live_client_session_key_update(true, Some(key)).is_some());
        assert!(matches!(
            live_client_session_key_update(true, None),
            Some(None)
        ));

        let mut app = AudioShareApp::test_instance();
        assert!(!app.client_connected_with_pin);

        app.client_connected_with_pin = true;
        app.disconnect_client();
        assert!(!app.client_connected_with_pin);

        app.client_connected_with_pin = true;
        app.shutdown_resources();
        assert!(!app.client_connected_with_pin);
    }

    #[test]
    fn test_format_host_peer_diagnostics_line_uses_eff_delay_label() {
        let peer = ConnectedClient {
            addr: "192.168.1.42:65530".parse().unwrap(),
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 15,
            true_loss_permille: 5,
            late_drop_permille: 2,
            jitter_p95_us: 3400,
            owd_gradient_ms_x10: -12,
            bluetooth_delay_ms: 140,
            hardware_delay_ms: 42,
            client_volume: 100,
            gaming_lock: true,
            feedback_window: audioshare_protocol::wire::FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        };
        let line = format_host_peer_diagnostics_line(&peer);
        assert!(
            line.contains("eff_delay=42ms"),
            "expected eff_delay=42ms in peer diagnostics line, got: {line}"
        );
        assert!(
            !line.contains(" hw="),
            "must not mislabel effective delay as hw=, got: {line}"
        );
        assert!(line.contains("bt=140ms"));
        assert!(line.contains("gaming=true"));
        assert!(line.contains("muted=false"));
    }

    #[test]
    fn test_virtual_speaker_pause_state_truth_windows_and_linux() {
        // Disabled virtual speaker is never paused.
        assert!(!is_virtual_speaker_paused(
            true,
            false,
            false,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls,
            true
        ));
        // Windows: paused only when Phone Virtual Mic (VB-Cable) is active.
        assert!(is_virtual_speaker_paused(
            true,
            false,
            true,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls,
            false
        ));
        assert!(!is_virtual_speaker_paused(
            true,
            false,
            true,
            true,
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            false
        ));
        // Linux: paused when a single app is isolated onto AudioShare_Ultra.
        assert!(is_virtual_speaker_paused(
            false,
            true,
            true,
            false,
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            true
        ));
        assert!(!is_virtual_speaker_paused(
            false,
            true,
            true,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls,
            false
        ));
    }

    #[test]
    fn test_loopback_feedback_guard_and_sonar_readiness_rules() {
        assert!(is_loopback_feedback_risk(
            true,
            true,
            true,
            PhoneRxRoutingMode::PlayOnPcSpeakers
        ));
        assert!(!is_loopback_feedback_risk(
            true,
            false,
            true,
            PhoneRxRoutingMode::PlayOnPcSpeakers
        ));
        assert!(!is_loopback_feedback_risk(
            true,
            true,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls
        ));

        assert!(is_sonar_probe_ready(
            true,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls
        ));
        assert!(!is_sonar_probe_ready(
            true,
            true,
            PhoneRxRoutingMode::PlayOnPcSpeakers
        ));
        assert!(!is_sonar_probe_ready(
            false,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls
        ));
    }

    #[test]
    fn test_ppm_meters_update_from_live_vu_and_decay_or_reset_cleanly() {
        let mut ppm = uw::PpmMeterState::default();
        assert_eq!(ppm.formatted_dbfs(false), "--.- dBFS");

        // Feed live non-zero VU peak (50% sqrt-compressed VU -> amp 0.25 -> -12.04 dBFS)
        ppm.update(50, true, 0.06);
        assert!(
            (ppm.current_db - (-12.04)).abs() < 0.2,
            "expected ~-12.04 dBFS at 50% VU, got {}",
            ppm.current_db
        );
        assert!(ppm.peak_hold_db >= ppm.current_db);
        assert!(!ppm.clip_latched);
        assert_ne!(ppm.formatted_dbfs(true), "--.- dBFS");

        // Clipping at 100% latches clip indicator
        ppm.update(100, true, 0.06);
        assert!(ppm.clip_latched);

        // Decays cleanly when active drops to silence
        let peak_before = ppm.current_db;
        ppm.update(0, true, 0.25);
        assert!(ppm.current_db < peak_before);

        // Idle reset clears clip latch and returns to floor
        ppm.reset();
        assert!(!ppm.clip_latched);
        assert!(ppm.current_db <= -48.0);
        assert_eq!(ppm.formatted_dbfs(false), "--.- dBFS");
    }

    #[test]
    fn test_host_codec_display_name_matches_protocol_codec_modes() {
        assert_eq!(
            host_codec_display_name(0, QualityProfile::SmartAuto),
            "Lossless LPC"
        );
        assert_eq!(
            host_codec_display_name(0, QualityProfile::StudioLossless24Bit),
            "Lossless 24-bit"
        );
        assert_eq!(
            host_codec_display_name(1, QualityProfile::SmartAuto),
            "Raw PCM16"
        );
        assert_eq!(
            host_codec_display_name(2, QualityProfile::SmartAuto),
            "VBR Compressed"
        );
        assert_eq!(
            host_codec_display_name(3, QualityProfile::SmartAuto),
            "DTX Silence"
        );
        assert_eq!(
            host_codec_display_name(4, QualityProfile::SmartAuto),
            "Opus RLD"
        );
        assert_eq!(
            host_codec_display_name(99, QualityProfile::SmartAuto),
            "Unknown"
        );
    }

    #[test]
    fn test_plan_virtual_speaker_toggle_rules() {
        // Enabling while hosting updates os_guard in place with virtual speaker enabled, never restores Linux apps.
        assert_eq!(
            plan_virtual_speaker_toggle(true, true, true, true),
            VirtualSpeakerToggleAction {
                restore_linux_apps: false,
                update_os_guard_in_place: true,
                guard_virtual_speaker: true,
            }
        );
        // Disabling while hosting on Linux with isolated app restores Linux apps AND updates guard(false) in place.
        assert_eq!(
            plan_virtual_speaker_toggle(true, false, true, true),
            VirtualSpeakerToggleAction {
                restore_linux_apps: true,
                update_os_guard_in_place: true,
                guard_virtual_speaker: false,
            }
        );
        // Disabling on Windows does not trigger Linux app restore, and updates live guard(false) in place without dropping WLAN handle.
        assert_eq!(
            plan_virtual_speaker_toggle(false, false, true, true),
            VirtualSpeakerToggleAction {
                restore_linux_apps: false,
                update_os_guard_in_place: true,
                guard_virtual_speaker: false,
            }
        );
        // Toggling while idle (not hosting) does not touch os_guard.
        assert_eq!(
            plan_virtual_speaker_toggle(true, true, false, false),
            VirtualSpeakerToggleAction {
                restore_linux_apps: false,
                update_os_guard_in_place: false,
                guard_virtual_speaker: true,
            }
        );
    }

    #[test]
    fn test_gate_global_shortcuts_respects_keyboard_focus_and_quit_modal() {
        let all = GlobalShortcuts {
            esc: true,
            ctrl_1: true,
            ctrl_2: true,
            ctrl_3: true,
            ctrl_4: true,
            ctrl_m: true,
            ctrl_comma: true,
            toggle_hud: true,
        };

        // Normal state: all shortcuts pass through.
        assert_eq!(gate_global_shortcuts(all, false, false), all);

        // Text input focused: every shortcut (including Esc) is suppressed.
        assert_eq!(
            gate_global_shortcuts(all, true, false),
            GlobalShortcuts::default()
        );
        assert_eq!(
            gate_global_shortcuts(all, true, true),
            GlobalShortcuts::default()
        );

        // Quit confirmation modal open (without text focus): only Esc passes through.
        assert_eq!(
            gate_global_shortcuts(all, false, true),
            GlobalShortcuts {
                esc: true,
                ..GlobalShortcuts::default()
            }
        );
    }

    #[test]
    fn test_is_vbcable_missing_or_open_error_gating() {
        assert!(is_vbcable_missing_or_open_error(
            "Error: VB-Cable output device not found. Install VB-Audio Virtual Cable for Virtual Mic mode, or switch to 'Play on PC Speakers'."
        ));
        assert!(is_vbcable_missing_or_open_error(
            "Error: VB-Cable not found — kept 'Play on PC Speakers' active."
        ));
        assert!(is_vbcable_missing_or_open_error(
            "Error: Failed to open output device 'CABLE Input (VB-Audio Virtual Cable)': Device in use"
        ));
        assert!(is_vbcable_missing_or_open_error(
            "Error: Timed out opening output device 'Speakers (VB-Audio Virtual Cable)'"
        ));

        // Generic errors (PIN, UDP port, network) and non-errors must NOT trigger VB-Cable CTA.
        assert!(!is_vbcable_missing_or_open_error(
            "Error: PIN mismatch — authentication failed"
        ));
        assert!(!is_vbcable_missing_or_open_error(
            "Error: Failed to bind UDP port 65532: Address already in use"
        ));
        assert!(!is_vbcable_missing_or_open_error(
            "Error: Network timeout waiting for phone"
        ));
        assert!(!is_vbcable_missing_or_open_error(
            "Listening (UDP/USB 65532) -> CABLE Input (VB-Audio Virtual Cable)"
        ));
    }

    #[test]
    fn test_adaptive_repaint_interval_throttles_when_silent_or_hidden() {
        // Active Broadcast with meter motion -> 60 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Broadcast,
                false,
                true,
                false,
                false,
                true,
                false,
                false,
                false
            ),
            Some(60)
        );
        // Active Broadcast but silent meter -> 500 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Broadcast,
                false,
                true,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            Some(500)
        );
        // Active Broadcast on Settings tab -> 500 ms even if meter is moving
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Network,
                false,
                true,
                false,
                false,
                true,
                false,
                false,
                false
            ),
            Some(500)
        );
        // Active Listen with meter motion -> 60 ms; idle/DTX silent Listen -> 500 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Listen,
                false,
                false,
                true,
                false,
                false,
                true,
                false,
                false
            ),
            Some(60)
        );
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Listen,
                false,
                false,
                true,
                false,
                false,
                false,
                false,
                false
            ),
            Some(500)
        );
        // Active PhoneToPc with meter motion -> 60 ms; silent -> 500 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::PhoneToPc,
                false,
                false,
                false,
                true,
                false,
                false,
                true,
                false
            ),
            Some(60)
        );
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::PhoneToPc,
                false,
                false,
                false,
                true,
                false,
                false,
                false,
                false
            ),
            Some(500)
        );
        // Minimized while streaming -> 500 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Broadcast,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                false
            ),
            Some(500)
        );
        // Idle Listen tab -> 1000 ms; idle Broadcast -> 0 Hz (None); idle with toast/bg -> 250 ms
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Listen,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            Some(1000)
        );
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Broadcast,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                false
            ),
            None
        );
        assert_eq!(
            adaptive_repaint_interval_ms(
                WorkspaceTab::Broadcast,
                false,
                false,
                false,
                false,
                false,
                false,
                false,
                true
            ),
            Some(250)
        );
    }

    #[test]
    fn test_firewall_probe_in_flight_lifecycle() {
        let mut app = AudioShareApp::test_instance();
        assert!(!app.firewall_probe_in_flight);
        assert!(!app.has_bg_task_in_flight());

        app.firewall_probe_in_flight = true;
        assert!(app.has_bg_task_in_flight());

        assert!(!app.apply_bg_task_result(BgTaskResult::FirewallProbe {
            firewall_ok: false,
        }));
        assert!(!app.firewall_probe_in_flight);
        assert!(!app.has_bg_task_in_flight());

        app.firewall_probe_in_flight = true;
        app.shutdown_resources();
        assert!(!app.firewall_probe_in_flight);
    }

    #[test]
    fn test_lipsync_session_tracker_resets_on_quit_after_host_stop_or_bt_disconnect() {
        let mut app = AudioShareApp::test_instance();
        assert!(!app.lipsync_tracker.needs_shutdown_reset());

        // Simulate BT headset active (180 ms) then BT disconnect / host stop (async 0 ms).
        assert!(app.lipsync_tracker.should_apply(180));
        assert!(app.lipsync_tracker.needs_shutdown_reset());
        assert!(app.lipsync_tracker.should_apply(0));
        assert_eq!(app.lipsync_tracker.last_applied_ms(), 0);
        // Bug #1 regression guard: even though last_applied is 0, quit must still
        // see `needs_shutdown_reset() == true` until `shutdown_resources()` runs.
        assert!(app.lipsync_tracker.needs_shutdown_reset());

        app.shutdown_resources();
        assert!(!app.lipsync_tracker.needs_shutdown_reset());
    }

    #[test]
    fn test_format_host_peer_hud_line_uses_eff_label() {
        let client = ConnectedClient {
            addr: SocketAddr::from(([192, 168, 1, 77], 65530)),
            last_seen: Instant::now(),
            is_usb: true,
            fec_rate_permille: 25,
            bluetooth_delay_ms: 140,
            hardware_delay_ms: 34,
            client_volume: 85,
            muted: true,
            gaming_lock: false,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 1200,
            owd_gradient_ms_x10: 0,
            feedback_window: audioshare_protocol::wire::FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
        };
        let line = format_host_peer_hud_line(&client);
        assert!(line.contains("[USB]"));
        assert!(line.contains("BT 140 ms"));
        assert!(line.contains("Eff 34 ms"));
        assert!(!line.contains("DAC "));
        assert!(line.contains("Vol 85% | MUTED"));
    }

    #[test]
    fn test_pending_restore_all_apps_drains_after_in_flight_route_completes() {
        let mut app = AudioShareApp::test_instance();
        app.audio_apps = vec![AudioAppEntry {
            id: 42,
            pid: 4242,
            name: "Firefox".into(),
        }];
        app.selected_app_idx = Some(0);
        app.app_route_task_in_flight = true;

        // Request restore while an app-route worker is still in flight.
        app.dispatch_restore_all_apps_then_unload(None, Some("99".into()));
        assert_eq!(app.selected_app_idx, None);
        assert!(app.pending_restore_all_apps);
        assert_eq!(app.pending_restore_deferred_module.as_deref(), Some("99"));

        // When the in-flight AppRoute completes, it must NOT re-select the app
        // and must signal `drain_bg_tasks` (`true`) to dispatch the queued restore.
        let needs_restore = app.apply_bg_task_result(BgTaskResult::AppRoute {
            session_gen: app.app_route_session_gen,
            app_id: 42,
            app_pid: 4242,
            result: Ok("Isolated Firefox".into()),
        });
        assert!(needs_restore);
        assert!(!app.app_route_task_in_flight);
        assert_eq!(app.selected_app_idx, None);
        assert!(app.pending_restore_all_apps);
    }

    #[test]
    fn test_stream_preset_application_and_config_roundtrip() {
        let mut app = AudioShareApp::test_instance();
        app.apply_stream_preset(StreamPreset::Gaming);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
        assert!(app.gaming_hard_lock);
        assert!(app.usb_low_latency_pacing);

        let opts = app.build_client_startup_options();
        assert_eq!(opts.latency_preset, StreamPreset::Balanced);
        assert!(!opts.gaming_mode_hard_lock);
        assert_eq!(opts.initial_quality_cmd, 0);
        assert_eq!(opts.initial_bitrate_cmd, 0);

        app.apply_stream_preset(StreamPreset::Audiophile);
        assert_eq!(app.stream_preset, StreamPreset::Audiophile);
        assert_eq!(app.quality_profile, QualityProfile::StudioLossless);
        assert!(!app.gaming_hard_lock);
        assert!(!app.usb_low_latency_pacing);

        app.parse_config_string("stream_preset=1
manual_lipsync_trim_ms=999
");
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(app.manual_lipsync_trim_ms, MANUAL_LIPSYNC_TRIM_MAX_MS);

        app.parse_config_string("manual_lipsync_trim_ms=-999
");
        assert_eq!(app.manual_lipsync_trim_ms, MANUAL_LIPSYNC_TRIM_MIN_MS);
    }

    #[test]
    fn test_ap_isolation_hint_six_second_threshold() {
        let start = Instant::now();
        assert!(!should_show_ap_isolation_hint(None, start));
        assert!(!should_show_ap_isolation_hint(
            Some(start),
            start + Duration::from_secs(5)
        ));
        assert!(should_show_ap_isolation_hint(
            Some(start),
            start + Duration::from_secs(6)
        ));
        assert!(should_show_ap_isolation_hint(
            Some(start),
            start + Duration::from_secs(12)
        ));
    }

    #[test]
    fn test_shutdown_app_restore_plan_preserves_deferred_null_sink_module() {
        let mut app = AudioShareApp::test_instance();
        app.app_route_task_in_flight = true;
        app.dispatch_restore_all_apps_then_unload(None, Some("77".into()));
        assert!(app.pending_restore_all_apps);
        assert_eq!(app.pending_restore_deferred_module.as_deref(), Some("77"));

        let (restore_apps, deferred_module) = app.take_shutdown_app_restore_plan();
        assert!(restore_apps);
        assert_eq!(deferred_module.as_deref(), Some("77"));
        assert!(!app.app_route_task_in_flight);
        assert!(!app.pending_restore_all_apps);
        assert_eq!(app.pending_restore_deferred_module, None);

        // Second call is idempotent and returns no further work.
        assert_eq!(app.take_shutdown_app_restore_plan(), (false, None));
    }

    #[test]
    fn test_gaming_hard_lock_off_prevents_gaming_preset_override_on_reconnect() {
        let mut app = AudioShareApp::test_instance();
        app.apply_stream_preset(StreamPreset::Gaming);
        assert!(app.gaming_hard_lock);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);

        // User toggles Gaming Hard Lock OFF in Listen tab.
        app.gaming_hard_lock = false;
        let opts = app.build_client_startup_options();
        assert!(!opts.gaming_mode_hard_lock);
        assert!(
            !opts.latency_preset.enables_gaming_lock(),
            "latency_preset {:?} would silently re-enable gaming_mode_hard_lock on reconnect",
            opts.latency_preset
        );
    }

    #[test]
    fn test_stream_preset_syncs_on_gaming_lock_off_and_quality_profile_change() {
        let mut app = AudioShareApp::test_instance();
        app.apply_stream_preset(StreamPreset::Gaming);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert!(app.gaming_hard_lock);
        assert!(app.usb_low_latency_pacing);

        // Toggling Gaming Hard Lock OFF demotes Gaming preset to Balanced.
        app.gaming_hard_lock = false;
        app.on_gaming_hard_lock_toggled();
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert!(!app.usb_low_latency_pacing);

        // Switching QualityProfile from Gaming -> StudioLossless updates preset to Audiophile.
        app.apply_stream_preset(StreamPreset::Gaming);
        app.quality_profile = QualityProfile::StudioLossless;
        app.sync_stream_preset_from_quality_profile(QualityProfile::StudioLossless);
        assert_eq!(app.stream_preset, StreamPreset::Audiophile);
        assert!(!app.gaming_hard_lock);
        assert!(!app.usb_low_latency_pacing);

        // Switching QualityProfile to SmartAuto updates preset to Balanced.
        app.quality_profile = QualityProfile::SmartAuto;
        app.sync_stream_preset_from_quality_profile(QualityProfile::SmartAuto);
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
    }

    #[test]
    fn test_latency_debug_modal_flag_not_restored_from_config() {
        let mut app = AudioShareApp::test_instance();
        app.latency_debug = true;
        let serialized = app.format_persistent_config();
        assert!(
            !serialized.contains("latency_debug="),
            "transient latency_debug modal flag must not be persisted to config"
        );

        let mut loaded = AudioShareApp::test_instance();
        loaded.parse_config_string("latency_debug=true\n");
        assert!(
            !loaded.latency_debug,
            "transient latency_debug modal flag must never be restored on startup"
        );
    }

    #[test]
    fn test_vbcable_fallback_banner_visible_from_idle_speakers() {
        let mut app = AudioShareApp::test_instance();
        app.phone_rx_mode = PhoneRxRoutingMode::PlayOnPcSpeakers;
        app.apply_bg_task_result(BgTaskResult::PhoneMicStart {
            requested_mode: PhoneRxRoutingMode::VirtualMicForCalls,
            fallback_mode: PhoneRxRoutingMode::PlayOnPcSpeakers,
            result: Err("VB-Cable output device not found".into()),
        });
        assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
        assert!(
            should_show_vbcable_fallback_banner(
                app.phone_mic_receiver.is_some(),
                &app.phone_rx_status,
            ),
            "VB-Cable fallback banner must stay visible after reverting to idle PlayOnPcSpeakers"
        );
        // Must not show when receiver is already live or on non-VB-Cable errors.
        assert!(!should_show_vbcable_fallback_banner(
            true,
            &app.phone_rx_status,
        ));
        assert!(!should_show_vbcable_fallback_banner(
            false,
            "Error: Invalid pairing PIN",
        ));
    }

    #[test]
    fn test_stale_app_route_generation_does_not_reselect_app_after_host_stop() {
        let mut app = AudioShareApp::test_instance();
        app.audio_apps = vec![AudioAppEntry {
            id: 42,
            pid: 4242,
            name: "Firefox".into(),
        }];
        let old_gen = app.app_route_session_gen;
        app.app_route_task_in_flight = true;

        // Host stops while route worker is still in flight -> generation advances.
        app.app_route_session_gen = app.app_route_session_gen.wrapping_add(1);

        // Stale completion arrives from the old generation.
        let needs_restore = app.apply_bg_task_result(BgTaskResult::AppRoute {
            session_gen: old_gen,
            app_id: 42,
            app_pid: 4242,
            result: Ok("Isolated Firefox".into()),
        });
        assert!(
            needs_restore,
            "stale successful AppRoute must trigger restore so app is not stranded"
        );
        assert!(!app.app_route_task_in_flight);
        assert_eq!(
            app.selected_app_idx, None,
            "stale AppRoute must not mark app selected on a stopped/restarted host"
        );
    }

    #[test]
    fn test_shutdown_app_restore_plan_unloads_in_flight_deferred_module() {
        let mut app = AudioShareApp::test_instance();
        app.app_route_task_in_flight = true;
        *app.in_flight_restore_deferred_module.lock().unwrap() = Some("88".into());

        // Immediate Quit while restore worker is still running must still take
        // the detached null-sink module ID so shutdown_resources() unloads it.
        let (restore_apps, deferred_module) = app.take_shutdown_app_restore_plan();
        assert!(restore_apps);
        assert_eq!(deferred_module.as_deref(), Some("88"));
        assert_eq!(
            *app.in_flight_restore_deferred_module.lock().unwrap(),
            None,
            "shared deferred module must be taken atomically so worker does not double-unload"
        );
        assert_eq!(app.take_shutdown_app_restore_plan(), (false, None));
    }

    #[test]
    fn test_group_sync_trim_default_is_zero_ms() {
        let app = AudioShareApp::test_instance();
        assert!(!app.enable_group_sync, "Group Sync should default to OFF");
        assert_eq!(DEFAULT_GROUP_SYNC_TRIM_MS, 0);
        assert_eq!(app.group_sync_trim_ms, DEFAULT_GROUP_SYNC_TRIM_MS);
    }

    #[test]
    fn test_group_sync_recommendation_banner_triggers_for_two_or_more_clients() {
        assert!(!should_recommend_group_sync(0, false));
        assert!(!should_recommend_group_sync(1, false));
        assert!(should_recommend_group_sync(2, false));
        assert!(should_recommend_group_sync(3, false));
        assert!(!should_recommend_group_sync(2, true));
        assert!(!should_recommend_group_sync(3, true));
    }

    #[test]
    fn test_client_startup_options_are_host_authoritative() {
        let mut app = AudioShareApp::test_instance();
        app.apply_stream_preset(StreamPreset::Gaming);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert!(app.gaming_hard_lock);

        let opts = app.build_client_startup_options();
        assert_eq!(
            opts.latency_preset,
            StreamPreset::Balanced,
            "Listen startup must stay host-authoritative (Balanced), not push stale local Gaming"
        );
        assert!(
            !opts.gaming_mode_hard_lock,
            "Listen startup must not push stale local gaming_hard_lock onto remote host"
        );
        assert_eq!(opts.initial_quality_cmd, 0);
        assert_eq!(opts.initial_bitrate_cmd, 0);
    }

    #[test]
    fn test_gaming_hard_lock_toggle_updates_host_telemetry_in_all_presets() {
        let mut app = AudioShareApp::test_instance();
        let host_tel = audioshare_host_engine::HostTelemetry::default();

        // Start in Balanced with gaming lock OFF; toggling ON must update host_gaming_lock
        // so the next logic() frame does not snap the switch back to false.
        app.stream_preset = StreamPreset::Balanced;
        app.gaming_hard_lock = true;
        app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
        assert!(
            host_tel.host_gaming_lock.load(Ordering::Relaxed),
            "toggling Gaming Hard Lock ON in Balanced must write host.telemetry.host_gaming_lock"
        );
        assert_eq!(app.stream_preset, StreamPreset::Balanced);

        // Toggling OFF in Audiophile while host_gaming_lock is true must also clear host_gaming_lock.
        app.stream_preset = StreamPreset::Audiophile;
        host_tel.host_gaming_lock.store(true, Ordering::Relaxed);
        app.gaming_hard_lock = false;
        app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
        assert!(
            !host_tel.host_gaming_lock.load(Ordering::Relaxed),
            "toggling Gaming Hard Lock OFF in Audiophile must clear host.telemetry.host_gaming_lock"
        );
        assert_eq!(app.stream_preset, StreamPreset::Audiophile);

        // Toggling OFF in Gaming still demotes preset to Balanced and resets pacing to 2 subframes.
        app.apply_stream_preset(StreamPreset::Gaming);
        host_tel.host_gaming_lock.store(true, Ordering::Relaxed);
        host_tel
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        host_tel
            .configured_subframes_per_packet
            .store(1, Ordering::Relaxed);
        app.gaming_hard_lock = false;
        app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
        assert!(!host_tel.host_gaming_lock.load(Ordering::Relaxed));
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert_eq!(
            StreamPreset::from_u8(host_tel.stream_preset.load(Ordering::Relaxed)),
            StreamPreset::Balanced
        );
        assert_eq!(
            host_tel
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn test_listen_host_synced_state_prevents_dsp_tweak_clobber_and_resets_on_disconnect() {
        let mut app = AudioShareApp::test_instance();
        let client_tel = audioshare_client_engine::ClientTelemetry::default();
        assert!(!app.gaming_hard_lock);

        // Remote Host switches to Gaming via ASULHST3 (rev=1).
        let packed_gaming = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
            StreamPreset::Gaming.as_u8(),
            QualityProfile::LowLatencyCompressed as u8,
            true,
            1,
        );
        assert!(app.apply_client_host_synced_state(packed_gaming));
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
        assert!(app.gaming_hard_lock);
        assert!(app.usb_low_latency_pacing);

        // Same revision is a no-op.
        assert!(!app.apply_client_host_synced_state(packed_gaming));

        // Tweaking a Listen DSP control must NOT clobber host-synced gaming_mode_hard_lock.
        app.binaural_crossfeed = true;
        app.sync_client_dsp_atomics_to_telemetry(&client_tel);
        assert!(
            client_tel.gaming_mode_hard_lock.load(Ordering::Relaxed),
            "Listen DSP tweak must preserve ASULHST3-synced gaming_mode_hard_lock"
        );
        assert!(client_tel.enable_binaural_crossfeed.load(Ordering::Relaxed));

        // Disconnecting resets last_client_host_state_rev so a fresh session's rev=1 is applied.
        app.disconnect_client();
        assert_eq!(app.last_client_host_state_rev, 0);
        let packed_balanced = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
            StreamPreset::Balanced.as_u8(),
            QualityProfile::SmartAuto as u8,
            false,
            1,
        );
        assert!(app.apply_client_host_synced_state(packed_balanced));
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert_eq!(app.quality_profile, QualityProfile::SmartAuto);
        assert!(!app.gaming_hard_lock);
        assert!(!app.usb_low_latency_pacing);
        assert_eq!(app.last_remote_mode_cmd, Some(1));
    }

    #[test]
    fn test_listen_remote_mode_cmd_syncs_with_host_state_and_presets() {
        let mut app = AudioShareApp::test_instance();
        assert_eq!(app.last_remote_mode_cmd, None);

        // Host running 24-Bit Hi-Res (QualityProfile::StudioLossless24Bit = 4 -> mode cmd 5)
        let packed_24bit = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
            StreamPreset::Audiophile.as_u8(),
            QualityProfile::StudioLossless24Bit as u8,
            false,
            1,
        );
        assert!(app.apply_client_host_synced_state(packed_24bit));
        assert_eq!(app.last_remote_mode_cmd, Some(5));

        // Host switches to Max Range (QualityProfile::MaxStability24Ghz = 3 -> mode cmd 4)
        let packed_range = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
            StreamPreset::Balanced.as_u8(),
            QualityProfile::MaxStability24Ghz as u8,
            false,
            2,
        );
        assert!(app.apply_client_host_synced_state(packed_range));
        assert_eq!(app.last_remote_mode_cmd, Some(4));

        // Transitioning from an active synced rev (rev=2) back to packed == 0 clears synced pill highlight
        assert!(!app.apply_client_host_synced_state(0));
        assert_eq!(app.last_client_host_state_rev, 0);
        assert_eq!(app.last_remote_mode_cmd, None);

        // Legacy/v2 host or pre-beacon state (last_client_host_state_rev == 0):
        // manual remote-mode pill selection must NOT be wiped by per-frame packed == 0 polls
        app.last_remote_mode_cmd = Some(5);
        assert!(!app.apply_client_host_synced_state(0));
        assert_eq!(app.last_remote_mode_cmd, Some(5));
        assert_eq!(app.last_client_host_state_rev, 0);

        // StreamPreset default profiles map directly into the 1..=5 Listen remote-mode pills
        assert_eq!(
            AudioShareApp::quality_profile_to_remote_mode_cmd(
                StreamPreset::Balanced.default_quality_profile()
            ),
            1
        );
        assert_eq!(
            AudioShareApp::quality_profile_to_remote_mode_cmd(
                StreamPreset::Gaming.default_quality_profile()
            ),
            3
        );
        assert_eq!(
            AudioShareApp::quality_profile_to_remote_mode_cmd(
                StreamPreset::Audiophile.default_quality_profile()
            ),
            2
        );
    }

    #[test]
    fn test_tray_actions_drive_app_state_transitions() {
        let mut app = AudioShareApp::test_instance();
        assert!(app.window_visible);
        assert_eq!(app.host_master_volume, 100);
        assert!(!app.enable_virtual_speaker);
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert!(!app.force_quit);

        app.apply_tray_action(TrayAction::HideWindow, None);
        assert!(!app.window_visible);
        app.apply_tray_action(TrayAction::ShowWindow, None);
        assert!(app.window_visible);

        app.host_master_volume = 72;
        app.apply_tray_action(TrayAction::ToggleMute, None);
        assert_eq!(app.host_master_volume, 0);
        assert!(app.current_tray_snapshot().muted);
        app.apply_tray_action(TrayAction::ToggleMute, None);
        assert_eq!(app.host_master_volume, 72);
        assert!(!app.current_tray_snapshot().muted);

        app.apply_tray_action(TrayAction::ToggleVirtualSpeaker, None);
        assert!(app.enable_virtual_speaker);
        assert!(app.current_tray_snapshot().virtual_speaker_active);

        app.apply_tray_action(TrayAction::SetPreset(StreamPreset::Gaming), None);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(app.current_tray_snapshot().active_preset, StreamPreset::Gaming);

        app.apply_tray_action(TrayAction::Quit, None);
        assert!(app.force_quit);
    }

    #[test]
    fn test_vbcable_onboarding_selection_and_rescan_state_transitions() {
        let mut app = AudioShareApp::test_instance();
        assert_eq!(
            app.current_vbcable_status().state,
            VbCableOnboardingState::NotDetected
        );

        // Background scan discovers VB-Cable while Virtual Speaker is OFF
        app.vbcable_scan_in_flight = true;
        app.apply_bg_task_result(BgTaskResult::VbCableScan {
            detected_device: Some("CABLE Input (VB-Audio Virtual Cable)".to_string()),
        });
        assert!(!app.vbcable_scan_in_flight);
        assert_eq!(
            app.current_vbcable_status().state,
            VbCableOnboardingState::InstalledNotSelected {
                device_name: "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            }
        );

        // 1-click "Select VB-Cable Output" enables Virtual Speaker and marks ready
        app.select_vbcable_output("CABLE Input (VB-Audio Virtual Cable)".to_string(), None);
        assert!(app.enable_virtual_speaker);
        assert_eq!(
            app.current_vbcable_status().state,
            VbCableOnboardingState::InstalledAndSelected
        );

        // Subsequent scan when VB-Cable is uninstalled resets to NotDetected
        app.apply_bg_task_result(BgTaskResult::VbCableScan {
            detected_device: None,
        });
        assert_eq!(
            app.current_vbcable_status().state,
            VbCableOnboardingState::NotDetected
        );
        assert_eq!(app.selected_vbcable_output, None);
    }

    #[test]
    fn test_settings_v1_2_roundtrip_and_v1_1_1_backward_compat_defaults() {
        // Legacy v1.1.1 config without v1.2 keys must keep safe defaults (all false).
        let mut legacy = AudioShareApp::test_instance();
        legacy.parse_config_string(
            "dark_mode=true\n             enable_virtual_speaker=true\n             phone_rx_mode=0\n",
        );
        assert!(!legacy.enable_volume_mirror);
        assert!(!legacy.phone_rx_rnnoise);
        assert!(!legacy.phone_rx_ptt_mode);
        assert!(!legacy.phone_rx_ptt_active);

        // Enabling v1.2 flags must serialize and roundtrip cleanly, while transient
        // phone_rx_ptt_active is never persisted or restored.
        legacy.enable_volume_mirror = true;
        legacy.phone_rx_rnnoise = true;
        legacy.phone_rx_ptt_mode = true;
        legacy.phone_rx_ptt_active = true;
        let serialized = legacy.format_persistent_config();
        assert!(serialized.contains("enable_volume_mirror=true"));
        assert!(serialized.contains("phone_rx_rnnoise=true"));
        assert!(serialized.contains("phone_rx_ptt_mode=true"));
        assert!(!serialized.contains("phone_rx_ptt_active"));

        let mut restored = AudioShareApp::test_instance();
        restored.parse_config_string(&serialized);
        assert!(restored.enable_volume_mirror);
        assert!(restored.phone_rx_rnnoise);
        assert!(restored.phone_rx_ptt_mode);
        assert!(!restored.phone_rx_ptt_active);
    }

    #[test]
    fn test_hidden_to_tray_window_throttles_repaint_and_scanner() {
        let mut app = AudioShareApp::test_instance();
        app.tab = WorkspaceTab::Listen;
        assert!(app.window_visible);
        assert!(!app.is_hidden_or_minimized(false));
        assert!(app.is_hidden_or_minimized(true));

        // Visible idle Listen tab repaints at 1 Hz (1000 ms) for LAN scan.
        assert_eq!(app.current_repaint_interval_ms(false), Some(1000));

        // Hiding to tray (window_visible = false, is_minimized = false) must
        // throttle idle Listen tab to 0 Hz (None) instead of waking at 1 Hz.
        app.apply_tray_action(TrayAction::HideWindow, None);
        assert!(!app.window_visible);
        assert!(app.is_hidden_or_minimized(false));
        assert_eq!(app.current_repaint_interval_ms(false), None);

        // With active VU motion while hidden to tray, repaint must throttle to 500 ms (2 Hz),
        // not 60 ms (~16.7 Hz).
        app.tab = WorkspaceTab::Broadcast;
        app.host_ppm.update(80, true, 0.05);
        assert!(app.host_ppm.has_motion());
        assert_eq!(
            adaptive_repaint_interval_ms(
                app.tab,
                app.is_hidden_or_minimized(false),
                true,
                false,
                false,
                app.host_ppm.has_motion(),
                false,
                false,
                false,
            ),
            Some(500)
        );
    }

    #[test]
    fn test_tray_set_preset_and_quit_persist_config() {
        let mut app = AudioShareApp::test_instance();
        assert_eq!(app.config_save_count.get(), 0);

        app.apply_tray_action(TrayAction::SetPreset(StreamPreset::Gaming), None);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(
            app.config_save_count.get(),
            1,
            "TrayAction::SetPreset must persist config immediately"
        );

        app.apply_tray_action(TrayAction::Quit, None);
        assert!(app.force_quit);
        assert_eq!(
            app.config_save_count.get(),
            2,
            "TrayAction::Quit must persist config before closing"
        );
    }

    #[test]
    fn test_vbcable_phone_to_pc_status_no_virtual_speaker_conflict_and_scan_pending() {
        let dev = Some("CABLE Input (VB-Audio Virtual Cable)");

        // Active PhoneMicReceiver in VirtualMicForCalls mode on Phone -> PC tab
        // must classify as InstalledAndSelected even when enable_virtual_speaker is false.
        let active_phone_mic = AudioShareApp::vbcable_status_for_state(
            WorkspaceTab::PhoneToPc,
            dev,
            None,
            false,
            true,
            PhoneRxRoutingMode::VirtualMicForCalls,
        );
        assert_eq!(
            active_phone_mic.state,
            VbCableOnboardingState::InstalledAndSelected
        );

        // Phone -> PC tab must never expose the conflicting "Select VB-Cable Output"
        // (Virtual Speaker) button, whereas Broadcast tab does.
        assert!(!AudioShareApp::vbcable_card_allows_virtual_speaker_select(
            WorkspaceTab::PhoneToPc
        ));
        assert!(AudioShareApp::vbcable_card_allows_virtual_speaker_select(
            WorkspaceTab::Broadcast
        ));

        // Initial cold-start scan pending state avoids flashing "VB-Cable Not Detected".
        let mut app = AudioShareApp::test_instance();
        app.vbcable_scan_in_flight = true;
        app.vbcable_detected_device = None;
        assert!(app.is_vbcable_initial_scan_pending());

        app.apply_bg_task_result(BgTaskResult::VbCableScan {
            detected_device: Some("CABLE Input (VB-Audio Virtual Cable)".to_string()),
        });
        assert!(!app.is_vbcable_initial_scan_pending());
    }

    #[test]
    fn test_host_telemetry_profile_change_preserves_usb_low_latency_pacing() {
        let mut app = AudioShareApp::test_instance();
        let telemetry = audioshare_host_engine::HostTelemetry::default();
        app.stream_preset = StreamPreset::Balanced;
        app.quality_profile = QualityProfile::SmartAuto;
        app.usb_low_latency_pacing = true;
        telemetry
            .stream_preset
            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
        telemetry
            .quality_profile
            .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
        telemetry
            .configured_subframes_per_packet
            .store(1, Ordering::Relaxed);

        // Remote client changing quality_profile on the same Balanced preset must NOT
        // clobber usb_low_latency_pacing or configured_subframes_per_packet.
        app.sync_host_telemetry_controls(&telemetry);
        assert_eq!(app.quality_profile, QualityProfile::StudioLossless);
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert!(
            app.usb_low_latency_pacing,
            "quality_profile update alone must preserve usb_low_latency_pacing"
        );
        assert_eq!(
            telemetry
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            1
        );

        // Transitioning preset Balanced -> Gaming -> Balanced updates pacing as expected.
        telemetry
            .stream_preset
            .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
        app.sync_host_telemetry_controls(&telemetry);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert!(app.usb_low_latency_pacing);
        assert_eq!(
            telemetry
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            1
        );

        telemetry
            .stream_preset
            .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
        app.sync_host_telemetry_controls(&telemetry);
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert!(!app.usb_low_latency_pacing);
        assert_eq!(
            telemetry
                .configured_subframes_per_packet
                .load(Ordering::Relaxed),
            2
        );
    }

    #[test]
    fn test_client_host_synced_state_guarded_when_local_host_active() {
        let mut app = AudioShareApp::test_instance();
        app.stream_preset = StreamPreset::Audiophile;
        app.quality_profile = QualityProfile::StudioLossless24Bit;
        app.gaming_hard_lock = false;
        app.usb_low_latency_pacing = true;

        let packed_gaming = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
            StreamPreset::Gaming.as_u8(),
            QualityProfile::LowLatencyCompressed as u8,
            true,
            1,
        );

        // When local host_engine is active, remote client host state must not clobber local controls.
        assert!(!app.apply_client_host_synced_state_with_host_active(packed_gaming, true));
        assert_eq!(app.stream_preset, StreamPreset::Audiophile);
        assert_eq!(app.quality_profile, QualityProfile::StudioLossless24Bit);
        assert!(!app.gaming_hard_lock);
        assert!(app.usb_low_latency_pacing);
        assert_eq!(app.last_client_host_state_rev, 0);

        // Once local host_engine is inactive, remote host sync applies normally.
        assert!(app.apply_client_host_synced_state_with_host_active(packed_gaming, false));
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
        assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
        assert!(app.gaming_hard_lock);
    }

    #[test]
    fn test_idle_footer_repaint_label_matches_adaptive_interval() {
        let mut app = AudioShareApp::test_instance();

        // Broadcast tab idle with no toast/bg task -> None -> 0 Hz repaint.
        app.tab = WorkspaceTab::Broadcast;
        assert_eq!(app.current_repaint_interval_ms(false), None);
        assert_eq!(
            format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
            "IDLE · 0 Hz repaint"
        );

        // Listen tab idle -> Some(1000) -> 1 Hz scan.
        app.tab = WorkspaceTab::Listen;
        assert_eq!(app.current_repaint_interval_ms(false), Some(1000));
        assert_eq!(
            format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
            "IDLE · 1 Hz scan"
        );

        // Non-Listen tab with active background task -> Some(250) -> 4 Hz.
        app.tab = WorkspaceTab::Broadcast;
        app.vbcable_scan_in_flight = true;
        assert_eq!(app.current_repaint_interval_ms(false), Some(250));
        assert_eq!(
            format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
            "IDLE · 4 Hz"
        );

        // Generic fallback for any other interval.
        assert_eq!(format_idle_footer_repaint_label(Some(500)), "IDLE · 2 Hz");
    }

    #[test]
    fn test_hotspot_config_defers_disk_writes_until_commit_or_shutdown() {
        let mut app = AudioShareApp::test_instance();
        assert!(!app.hotspot_config_dirty);
        assert_eq!(app.config_save_count.get(), 0);

        // Keystrokes mark dirty without triggering synchronous disk writes.
        for ch in "Studio_5G".chars() {
            app.hotspot_ssid.push(ch);
            assert!(
                !app.apply_hotspot_input_events(true, false, false),
                "typing must defer disk persistence"
            );
        }
        assert!(app.hotspot_config_dirty);
        assert_eq!(
            app.config_save_count.get(),
            0,
            "zero disk writes allowed during keystrokes"
        );

        // Focus loss flushes exactly once and clears dirty flag.
        assert!(app.apply_hotspot_input_events(false, true, false));
        assert!(!app.hotspot_config_dirty);
        assert_eq!(app.config_save_count.get(), 1);

        // Subsequent focus loss when clean must not write again.
        assert!(!app.apply_hotspot_input_events(false, true, false));
        assert_eq!(app.config_save_count.get(), 1);

        // Editing password + pressing Enter commits once.
        app.hotspot_pass = "newpass99".into();
        assert!(!app.apply_hotspot_input_events(true, false, false));
        assert_eq!(app.config_save_count.get(), 1);
        assert!(app.apply_hotspot_input_events(false, false, true));
        assert!(!app.hotspot_config_dirty);
        assert_eq!(app.config_save_count.get(), 2);

        // Switching tabs while dirty flushes once.
        app.hotspot_ssid = "Studio_Direct".into();
        app.apply_hotspot_input_events(true, false, false);
        app.switch_tab(WorkspaceTab::Listen);
        assert!(!app.hotspot_config_dirty);
        assert_eq!(app.config_save_count.get(), 3);

        // Shutdown flushes any remaining dirty hotspot edit once.
        app.hotspot_pass = "shutdown_pass".into();
        app.apply_hotspot_input_events(true, false, false);
        assert_eq!(app.config_save_count.get(), 3);
        app.shutdown_resources();
        assert!(!app.hotspot_config_dirty);
        assert_eq!(app.config_save_count.get(), 4);
    }

    #[test]
    fn test_startup_icon_single_pass_sharing_and_linux_skip() {
        let shared = Arc::new(build_studio_window_icon());

        // When native tray icon is needed and a shared startup icon is provided,
        // the fallback rasterizer must NOT run and RGBA/dimensions must match exactly.
        let mut fallback_calls = 0usize;
        let reused = resolve_tray_icon_bytes(true, Some(&shared), || {
            fallback_calls += 1;
            build_studio_window_icon()
        })
        .expect("tray icon bytes must be returned when needs_tray_icon is true");
        assert_eq!(fallback_calls, 0, "must reuse startup icon without re-rasterizing");
        assert_eq!(reused.0, shared.rgba);
        assert_eq!(reused.1, shared.width);
        assert_eq!(reused.2, shared.height);

        // When native tray icon is disabled (e.g. Linux without `linux-tray`),
        // neither cloning nor fallback rasterization should happen.
        let skipped = resolve_tray_icon_bytes(false, Some(&shared), || {
            fallback_calls += 1;
            build_studio_window_icon()
        });
        assert!(skipped.is_none());
        assert_eq!(fallback_calls, 0);

        // Fallback rasterizer is only invoked when needed and no shared icon was passed.
        let fallback = resolve_tray_icon_bytes(true, None, || {
            fallback_calls += 1;
            build_studio_window_icon()
        })
        .expect("fallback must rasterize when no shared icon is supplied");
        assert_eq!(fallback_calls, 1);
        assert_eq!(fallback.0, shared.rgba);

        assert_eq!(
            TrayController::needs_native_icon(),
            cfg!(any(target_os = "windows", target_os = "macos"))
        );
    }

    #[test]
    fn test_close_to_background_not_swallowed_when_hidden_in_tray() {
        let mut app = AudioShareApp::test_instance();
        app.minimize_on_close = true;
        app.window_visible = true;
        app.force_quit = false;

        // Without any active stream, close is never intercepted.
        assert!(!app.should_intercept_close_to_background(false));

        // With an active stream and a visible window, close intercepts to background.
        assert!(app.should_intercept_close_to_background_for_state(false, true));
        // When minimized, taskbar "Close window" is allowed through.
        assert!(!app.should_intercept_close_to_background_for_state(true, true));

        // When hidden in the system tray (window_visible == false, is_minimized == false),
        // OS/session close requests must NOT be swallowed.
        app.apply_tray_action(TrayAction::HideWindow, None);
        assert!(!app.window_visible);
        assert!(!app.should_intercept_close_to_background_for_state(false, true));

        // Restoring the window re-enables close-to-background interception.
        app.apply_tray_action(TrayAction::ShowWindow, None);
        assert!(app.should_intercept_close_to_background_for_state(false, true));

        // force_quit and minimize_on_close = false both disable interception.
        app.force_quit = true;
        assert!(!app.should_intercept_close_to_background_for_state(false, true));
        app.force_quit = false;
        app.minimize_on_close = false;
        assert!(!app.should_intercept_close_to_background_for_state(false, true));
    }

    #[test]
    fn test_ptt_releases_on_tab_switch_modal_tray_hide_and_focus_loss() {
        let mut app = AudioShareApp::test_instance();
        app.tab = WorkspaceTab::PhoneToPc;
        app.phone_rx_ptt_mode = true;

        // Switching tabs clears an active PTT latch.
        app.phone_rx_ptt_active = true;
        app.switch_tab(WorkspaceTab::Broadcast);
        assert!(!app.phone_rx_ptt_active);

        // Opening an exclusive modal clears an active PTT latch.
        app.tab = WorkspaceTab::PhoneToPc;
        app.phone_rx_ptt_active = true;
        app.open_exclusive_modal(ActiveModal::Settings);
        assert!(!app.phone_rx_ptt_active);

        // Hiding to tray clears an active PTT latch.
        app.phone_rx_ptt_active = true;
        app.apply_tray_action(TrayAction::HideWindow, None);
        assert!(!app.phone_rx_ptt_active);

        // logic() guard: only stays active when on PhoneToPc, visible, and focused.
        app.apply_tray_action(TrayAction::ShowWindow, None);
        app.tab = WorkspaceTab::PhoneToPc;
        app.phone_rx_ptt_active = true;
        assert!(!app.should_release_ptt_in_logic(false, true));
        assert!(
            app.should_release_ptt_in_logic(false, false),
            "losing window focus (e.g. Alt-Tab) must release PTT"
        );
        assert!(
            app.should_release_ptt_in_logic(true, true),
            "hiding or minimizing must release PTT"
        );
        app.tab = WorkspaceTab::Listen;
        assert!(
            app.should_release_ptt_in_logic(false, true),
            "leaving PhoneToPc tab must release PTT"
        );
    }

    #[test]
    fn test_parse_manual_server_addr_rejects_port_zero() {
        assert_eq!(
            parse_manual_server_addr("192.168.1.5"),
            Ok(SocketAddr::from(([192, 168, 1, 5], DEFAULT_PORT)))
        );
        assert_eq!(
            parse_manual_server_addr("192.168.1.5:5000"),
            Ok(SocketAddr::from(([192, 168, 1, 5], 5000)))
        );
        assert_eq!(
            parse_manual_server_addr("[::1]:5000"),
            Ok(SocketAddr::new("::1".parse().unwrap(), 5000))
        );
        assert!(parse_manual_server_addr("192.168.1.5:0").is_err());
        assert!(parse_manual_server_addr("127.0.0.1:0").is_err());
        assert!(parse_manual_server_addr("[::1]:0").is_err());
        assert!(parse_manual_server_addr("[fe80::1]:0").is_err());
    }

    #[test]
    fn test_virtual_speaker_paused_blocks_activation_while_tasks_in_flight() {
        // Direct predicate check: passing in-flight flags into is_virtual_speaker_paused
        // must block activation on Windows (Phone Virtual Mic in flight) and Linux (App Route in flight).
        assert!(is_virtual_speaker_paused(
            true,
            false,
            true,
            true, // phone_mic_receiver.is_some() || phone_mic_task_in_flight
            PhoneRxRoutingMode::VirtualMicForCalls,
            false,
        ));
        assert!(is_virtual_speaker_paused(
            false,
            true,
            true,
            false,
            PhoneRxRoutingMode::PlayOnPcSpeakers,
            true, // selected_app_idx.is_some() || app_route_task_in_flight
        ));

        // App-level helper check on AudioShareApp state machine.
        let mut app = AudioShareApp::test_instance();
        app.enable_virtual_speaker = true;
        app.phone_mic_receiver = None;
        app.selected_app_idx = None;
        app.phone_rx_mode = PhoneRxRoutingMode::VirtualMicForCalls;

        #[cfg(target_os = "linux")]
        {
            assert!(!app.virtual_speaker_paused_now());
            app.app_route_task_in_flight = true;
            assert!(
                app.virtual_speaker_paused_now(),
                "Linux virtual speaker must stay paused while app_route_task_in_flight is true"
            );
            app.app_route_task_in_flight = false;
            assert!(!app.virtual_speaker_paused_now());
        }
        #[cfg(target_os = "windows")]
        {
            assert!(!app.virtual_speaker_paused_now());
            app.phone_mic_task_in_flight = true;
            assert!(
                app.virtual_speaker_paused_now(),
                "Windows virtual speaker must stay paused while phone_mic_task_in_flight is true"
            );
            app.phone_mic_task_in_flight = false;
            assert!(!app.virtual_speaker_paused_now());
        }
    }

    #[test]
    fn test_low_latency_compressed_with_manual_usb_pacing_does_not_promote_or_clobber() {
        let mut app = AudioShareApp::test_instance();
        app.stream_preset = StreamPreset::Balanced;
        app.gaming_hard_lock = false;
        app.usb_low_latency_pacing = true;

        // Manual 2.5 ms USB pacing without gaming_hard_lock must NOT promote
        // LowLatencyCompressed into StreamPreset::Gaming.
        app.quality_profile = QualityProfile::LowLatencyCompressed;
        app.sync_stream_preset_from_quality_profile(QualityProfile::LowLatencyCompressed);
        assert_eq!(
            app.stream_preset,
            StreamPreset::Balanced,
            "manual USB pacing alone must not promote LowLatencyCompressed to Gaming"
        );
        assert!(!app.gaming_hard_lock);
        assert!(
            app.usb_low_latency_pacing,
            "manual USB pacing must remain intact"
        );

        // Switching away to SmartAuto afterwards must also preserve manual USB pacing.
        app.quality_profile = QualityProfile::SmartAuto;
        app.sync_stream_preset_from_quality_profile(QualityProfile::SmartAuto);
        assert_eq!(app.stream_preset, StreamPreset::Balanced);
        assert!(
            app.usb_low_latency_pacing,
            "switching from LowLatencyCompressed to SmartAuto must not clobber manual USB pacing"
        );

        // With gaming_hard_lock = true, LowLatencyCompressed still classifies as Gaming.
        app.gaming_hard_lock = true;
        app.quality_profile = QualityProfile::LowLatencyCompressed;
        app.sync_stream_preset_from_quality_profile(QualityProfile::LowLatencyCompressed);
        assert_eq!(app.stream_preset, StreamPreset::Gaming);
    }

    #[test]
    fn test_vbcable_scan_refreshes_selected_output_on_device_rename_when_virtual_speaker_enabled() {
        let mut app = AudioShareApp::test_instance();
        app.select_vbcable_output("CABLE Input (Old)".to_string(), None);
        assert!(app.enable_virtual_speaker);
        assert_eq!(
            app.selected_vbcable_output.as_deref(),
            Some("CABLE Input (Old)")
        );

        // Rescan discovers renamed VB-Cable endpoint while Virtual Speaker is enabled.
        app.apply_bg_task_result(BgTaskResult::VbCableScan {
            detected_device: Some("CABLE Input (2- VB-Audio Virtual Cable)".to_string()),
        });
        assert_eq!(
            app.vbcable_detected_device.as_deref(),
            Some("CABLE Input (2- VB-Audio Virtual Cable)")
        );
        assert_eq!(
            app.selected_vbcable_output.as_deref(),
            Some("CABLE Input (2- VB-Audio Virtual Cable)")
        );
    }
}
