#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cinema_sync;
mod client_views;
mod host_views;
mod os_worker;
mod settings;
mod settings_views;
mod state;
mod tray;
mod ui_widgets;
mod updater;
mod vbcable;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};

use audioshare_client_engine::{ClientConfig, ClientEngine, ClientStartupOptions};
use audioshare_host_engine::app_routing::{list_active_audio_apps, AudioAppEntry};
use audioshare_host_engine::lipsync_sync::{
    recommended_buffer_floor_ms_adaptive, AtomicLipsyncState, LipsyncSnapshot,
    LipsyncSyncController, LipsyncSyncServer, CINEMA_BUFFER_FLOOR_MS, DEFAULT_LIPSYNC_SYNC_PORT,
};
use audioshare_host_engine::bt_optimization::{
    apply_automatic_video_lipsync_offset_ms, LipsyncSessionTracker,
};
use audioshare_host_engine::discovery_and_os::{
    AdbUsbWatcher, DiscoveryBeacon, DiscoveryScanner, RadioLowLatencyGuard,
    VirtualSpeakerAndRadioGuard,
};
use audioshare_host_engine::virtual_mic::{PhoneMicReceiver, PhoneRxRoutingMode};
use audioshare_host_engine::{
    list_valid_host_interfaces, HostConfig, HostEngine, NetworkInterfaceInfo, DEFAULT_PORT,
};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::latency::DESKTOP_OUTPUT_BUFFER_MS;
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::sync_and_eq::ChannelRole;
use audioshare_protocol::wire::StreamPreset;
use eframe::egui;
use os_worker::BgTaskResult;
use state::{
    adaptive_repaint_interval_ms, apply_unfocused_repaint_throttle, default_qr_iface_index, format_idle_footer_repaint_label, effective_client_pin, format_ping_chime_status, gate_global_shortcuts, host_codec_display_name, is_loopback_feedback_risk, is_virtual_speaker_paused, live_client_session_key_update, plan_virtual_speaker_toggle, refreshed_qr_iface_index_by_ip, ActiveModal, GlobalShortcuts, WorkspaceTab, DEFAULT_GROUP_SYNC_TRIM_MS,
};
use tray::{TrayAction, TrayController, TraySnapshot};
use ui_widgets as uw;
use vbcable::{classify_vbcable_devices, VbCableStatus};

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
    /// Separate QR texture cache for the Browser Party Listener so both QR
    /// cards can stay visible on the Broadcast tab without thrashing.
    web_qr_cache: uw::QrTextureCache,
    /// Active TCP port for the zero-install WebAudio Party Listener, if running.
    web_listener_port: Option<u16>,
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
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    vbcable_card_dismissed: bool,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    bt_lipsync_card_dismissed: bool,
    no_audio_output_banner_dismissed: bool,
    os_output_muted_banner_dismissed: bool,
    #[cfg(target_os = "windows")]
    firewall_banner_dismissed: bool,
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
    auto_check_updates: bool,
    last_update_check_epoch_secs: u64,
    update_status: updater::UpdateUiStatus,
    update_check_in_flight: bool,
    update_install_in_flight: bool,
    update_check_handle: Option<std::thread::JoinHandle<()>>,
    update_install_handle: Option<std::thread::JoinHandle<()>>,
    app_route_task_handle: Option<std::thread::JoinHandle<()>>,
    phone_mic_task_handle: Option<std::thread::JoinHandle<()>>,
    /// Effective PIN snapshot (`Some(Some(trimmed_pin))` or `Some(None)`)
    /// passed to the currently in-flight `PhoneMicStart` worker so completion
    /// can skip redundant 65,536-round PBKDF2 when the PIN did not change.
    phone_mic_started_pin: Option<Option<String>>,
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
    /// Opt-in (default false): unlocks Cinematic Mode in Quality Engine and
    /// allows the loopback `127.0.0.1:19847` lip-sync server & VLC bridge.
    enable_media_lipsync_server: bool,
    /// Active Cinematic Mode state (requires `enable_media_lipsync_server`).
    cinematic_mode: bool,
    /// Built-in cross-platform VLC HTTP sync bridge toggle.
    vlc_auto_sync: bool,
    /// Password for VLC local HTTP interface (`127.0.0.1:8080`).
    vlc_http_password: String,
    /// Transient inline toggle for VLC setup instructions.
    show_vlc_setup_help: bool,
    show_eq_faders: bool,
    show_listen_tools: bool,
    show_hotspot_pass: bool,
    /// Cached check of whether `mpv-audioshare-sync.lua` is installed.
    mpv_script_installed_cache: bool,
    lipsync_state: Arc<AtomicLipsyncState>,
    lipsync_controller: LipsyncSyncController,
    last_lipsync_update_ms: Option<u64>,
    lipsync_slew_accum_us: u64,
    lipsync_server: Option<LipsyncSyncServer>,
    vlc_bridge: Option<cinema_sync::VlcHttpBridge>,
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
    phone_rx_speaker_bleed_ducking: bool,
    phone_rx_ptt_mode: bool,
    phone_rx_pickup_mode: audioshare_host_engine::virtual_mic::MicPickupMode,
    phone_rx_gate_threshold_db: i8,
    phone_rx_input_gain_db: i8,
    phone_rx_advanced_open: bool,
    phone_rx_last_remote_cfg_gen: u64,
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
            web_qr_cache: uw::QrTextureCache::default(),
            web_listener_port: None,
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
            vbcable_card_dismissed: false,
            bt_lipsync_card_dismissed: false,
            no_audio_output_banner_dismissed: false,
            os_output_muted_banner_dismissed: false,
            #[cfg(target_os = "windows")]
            firewall_banner_dismissed: false,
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
            auto_check_updates: false,
            last_update_check_epoch_secs: 0,
            update_status: updater::UpdateUiStatus::Idle,
            update_check_in_flight: false,
            update_install_in_flight: false,
            update_check_handle: None,
            update_install_handle: None,
            app_route_task_handle: None,
            phone_mic_task_handle: None,
            phone_mic_started_pin: None,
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
            enable_media_lipsync_server: false,
            cinematic_mode: false,
            vlc_auto_sync: false,
            vlc_http_password: cinema_sync::DEFAULT_VLC_HTTP_PASSWORD.to_string(),
            show_vlc_setup_help: false,
            show_eq_faders: false,
            show_listen_tools: false,
            show_hotspot_pass: false,
            mpv_script_installed_cache: cinema_sync::is_mpv_script_installed(),
            lipsync_state: Arc::new(AtomicLipsyncState::new()),
            lipsync_controller: LipsyncSyncController::default(),
            last_lipsync_update_ms: None,
            lipsync_slew_accum_us: 0,
            lipsync_server: None,
            vlc_bridge: None,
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
            phone_rx_speaker_bleed_ducking: false,
            phone_rx_ptt_mode: false,
            phone_rx_pickup_mode: audioshare_host_engine::virtual_mic::MicPickupMode::Auto,
            phone_rx_gate_threshold_db: audioshare_host_engine::virtual_mic::MIC_GATE_THRESHOLD_DEFAULT_DB,
            phone_rx_input_gain_db: audioshare_host_engine::virtual_mic::MIC_INPUT_GAIN_DEFAULT_DB,
            phone_rx_advanced_open: false,
            phone_rx_last_remote_cfg_gen: 0,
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
            app.sync_cinema_lipsync_services();
        } else {
            app.pairing_pin = Self::generate_initial_pairing_pin();
        }
        updater::cleanup_stale_old_binary();
        let launched_via_autostart = std::env::args().any(|a| a == "--autostart");
        if app.autostart_stream_on_launch || launched_via_autostart {
            app.toggle_host(Some(ctx));
        }
        if updater::should_auto_check(
            app.auto_check_updates,
            !app.any_stream_active(),
            app.last_update_check_epoch_secs,
            updater::now_epoch_secs(),
        ) {
            app.dispatch_update_check(ctx);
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

    pub(crate) fn firewall_check_status(&self) -> state::FirewallCheckStatus {
        if self.firewall_probe_in_flight || self.firewall_task_in_flight {
            state::FirewallCheckStatus::Checking
        } else {
            #[cfg(target_os = "windows")]
            {
                if self.windows_firewall_ok {
                    state::FirewallCheckStatus::Ok
                } else {
                    state::FirewallCheckStatus::Blocked
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                state::FirewallCheckStatus::Ok
            }
        }
    }

    pub(crate) fn block_start_for_update(&mut self) -> bool {
        if self.update_install_in_flight {
            self.show_toast("Update installation in progress — wait before starting audio or hotspot.");
            return true;
        }
        match &self.update_status {
            updater::UpdateUiStatus::InstalledManualRestartRequired(_) => {
                self.show_toast("Update installed — please restart AudioShare Ultra to resume streaming.");
                true
            }
            updater::UpdateUiStatus::InstalledPendingExit => true,
            _ => false,
        }
    }

    pub(crate) fn update_blocks_new_starts(&self) -> bool {
        self.update_install_in_flight
            || matches!(
                self.update_status,
                updater::UpdateUiStatus::InstalledPendingExit
                    | updater::UpdateUiStatus::InstalledManualRestartRequired(_)
            )
    }

    fn toggle_host(&mut self, ctx: Option<&egui::Context>) {
        if let Some(mut host) = self.host_engine.take() {
            host.stop();
            self.web_listener_port = None;
            self.bt_lipsync_card_dismissed = false;
            #[cfg(target_os = "windows")]
            {
                self.firewall_banner_dismissed = false;
            }
            self.no_audio_output_banner_dismissed = false;
            self.os_output_muted_banner_dismissed = false;
            if self.lipsync_tracker.should_apply(0) {
                apply_automatic_video_lipsync_offset_ms(0);
            }
            self.reset_cinema_lipsync_output();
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
            if self.block_start_for_update() {
                return;
            }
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

            let reclaimed_null_sink = if self.enable_virtual_speaker {
                self.reclaim_pending_deferred_null_sink_module()
            } else {
                None
            };
            let mut guard = VirtualSpeakerAndRadioGuard::acquire(self.enable_virtual_speaker);
            guard.reclaim_detached_virtual_speaker_module(reclaimed_null_sink);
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
        if self.block_start_for_update() {
            return;
        }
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
        if self.cinematic_mode && preset != StreamPreset::Balanced {
            self.cinematic_mode = false;
            self.sync_cinema_lipsync_services();
        }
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
        let prev_preset = self.stream_preset;
        let preset_changed = telemetry_preset != prev_preset;
        if telemetry_profile != self.quality_profile
            || preset_changed
            || telemetry_gaming_lock != self.gaming_hard_lock
        {
            self.quality_profile = telemetry_profile;
            self.stream_preset = telemetry_preset;
            self.gaming_hard_lock = telemetry_gaming_lock;
            if preset_changed {
                if matches!(telemetry_preset, StreamPreset::Gaming) {
                    if !self.usb_low_latency_pacing {
                        self.usb_low_latency_pacing = true;
                        telemetry
                            .configured_subframes_per_packet
                            .store(1, Ordering::Relaxed);
                    }
                } else if matches!(prev_preset, StreamPreset::Gaming)
                    && self.usb_low_latency_pacing
                {
                    self.usb_low_latency_pacing = false;
                    telemetry
                        .configured_subframes_per_packet
                        .store(2, Ordering::Relaxed);
                }
            }
            if self.cinematic_mode
                && (telemetry_preset != StreamPreset::Balanced || self.gaming_hard_lock)
            {
                self.cinematic_mode = false;
                self.sync_cinema_lipsync_services();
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
        if self.cinematic_mode {
            self.cinematic_mode = false;
            self.sync_cinema_lipsync_services();
        }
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
        if self.cinematic_mode && next != StreamPreset::Balanced {
            self.cinematic_mode = false;
            self.sync_cinema_lipsync_services();
        }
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
        if self.gaming_hard_lock && self.cinematic_mode {
            self.cinematic_mode = false;
            self.sync_cinema_lipsync_services();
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

    /// Reset published lip-sync delay to 0 ms (called on host stop or Cinema off).
    pub(crate) fn reset_cinema_lipsync_output(&mut self) {
        let now_ms = self.lipsync_state.elapsed_ms();
        let stopped = LipsyncSnapshot::default();
        self.lipsync_controller.update(stopped, now_ms);
        self.last_lipsync_update_ms = None;
        self.lipsync_slew_accum_us = 0;
        self.lipsync_state.publish(stopped);
        if let Some(ref mut vlc) = self.vlc_bridge {
            vlc.set_delay_ms(0);
        }
        if let Some(ref host) = self.host_engine {
            if host.cinema_sync_active() {
                host.set_cinema_sync_active(false);
            }
        }
    }

    /// Start or stop the loopback lip-sync HTTP server & built-in VLC bridge
    /// to match `enable_media_lipsync_server`, `cinematic_mode`, and `vlc_auto_sync`.
    pub(crate) fn sync_cinema_lipsync_services(&mut self) {
        if !self.enable_media_lipsync_server {
            self.cinematic_mode = false;
        }
        if self.enable_media_lipsync_server && self.cinematic_mode {
            if self.lipsync_server.is_none() {
                match LipsyncSyncServer::bind(DEFAULT_LIPSYNC_SYNC_PORT, Arc::clone(&self.lipsync_state)) {
                    Ok(srv) => self.lipsync_server = Some(srv),
                    Err(e) => {
                        self.show_toast(format!(
                            "Lip-sync server port {DEFAULT_LIPSYNC_SYNC_PORT} unavailable: {e}"
                        ));
                    }
                }
            }
            if self.vlc_auto_sync {
                if self.vlc_bridge.is_none() {
                    self.vlc_bridge = Some(cinema_sync::VlcHttpBridge::spawn(
                        cinema_sync::DEFAULT_VLC_HTTP_PORT,
                        self.vlc_http_password.clone(),
                    ));
                }
            } else {
                self.vlc_bridge = None;
            }
        } else {
            self.reset_cinema_lipsync_output();
            self.vlc_bridge = None;
            self.lipsync_server = None;
        }
    }

    pub(crate) fn set_media_lipsync_server_enabled(&mut self, enabled: bool) {
        self.enable_media_lipsync_server = enabled;
        if !enabled {
            self.cinematic_mode = false;
        }
        self.sync_cinema_lipsync_services();
        self.save_persistent_config();
    }

    pub(crate) fn should_suppress_pipewire_lipsync_now(&self) -> bool {
        cinema_sync::should_suppress_pipewire_lipsync(
            self.cinematic_mode && (self.lipsync_server.is_some() || self.vlc_bridge.is_some()),
        )
    }

    pub(crate) fn activate_cinematic_mode(&mut self) {
        if !self.enable_media_lipsync_server {
            return;
        }
        // Keep wire preset on Balanced (Smart Auto) so Gaming 5 ms lock never fights
        // adaptive media lip-sync stability.
        self.apply_stream_preset(StreamPreset::Balanced);
        self.cinematic_mode = true;
        self.mpv_script_installed_cache = cinema_sync::is_mpv_script_installed();
        self.sync_cinema_lipsync_services();
        self.save_persistent_config();
        if self.lipsync_server.is_some() {
            self.show_toast(format!(
                "Cinematic Mode active (127.0.0.1:{DEFAULT_LIPSYNC_SYNC_PORT})"
            ));
        }
    }

    /// Render the compact Balanced / Gaming / Audiophile (+ opt-in Cinematic) preset strip.
    fn render_stream_preset_strip(&mut self, ui: &mut egui::Ui, id_salt: &str) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let show_cinematic =
            self.enable_media_lipsync_server && id_salt == "broadcast_stream_presets";

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Preset")
                    .size(11.5)
                    .strong()
                    .color(p.muted_text),
            );
            let desc = if show_cinematic && self.cinematic_mode {
                "Media Lip-Sync · Auto Delay Compensation"
            } else {
                match self.stream_preset {
                    StreamPreset::Balanced => "Adaptive Wi-Fi · Smart Auto",
                    StreamPreset::Gaming => "Ultra-Low Latency · 5 ms Lock",
                    StreamPreset::Audiophile => "Bit-Exact Studio Lossless",
                }
            };
            ui.label(egui::RichText::new(desc).size(11.0).color(p.muted_text));
        });
        ui.add_space(4.0);

        if show_cinematic {
            let presets = [
                ("Balanced", "Smart Auto"),
                ("Gaming", "Low Latency"),
                ("Audiophile", "Lossless"),
                ("Cinematic", "Lip-Sync"),
            ];
            let active_idx = if self.cinematic_mode {
                3
            } else {
                usize::from(self.stream_preset.as_u8())
            };
            let accents = [p.sig_emerald, p.sig_cyan, p.sig_violet, p.sig_amber];
            if let Some(chosen) = uw::segmented_mode_bar_accented(
                ui,
                dark,
                active_idx,
                &presets,
                &accents,
                egui::Id::unique(id_salt),
            ) {
                if chosen == 3 {
                    self.activate_cinematic_mode();
                } else {
                    let next = StreamPreset::from_u8(chosen as u8);
                    self.apply_stream_preset(next);
                    self.save_persistent_config();
                    self.show_toast(format!("Preset switched to {}", next.label()));
                }
            }
            if self.cinematic_mode {
                self.render_cinematic_player_sync_panel(ui);
            }
        } else {
            let presets = [
                ("Balanced", "Smart Auto"),
                ("Gaming", "Low Latency"),
                ("Audiophile", "Lossless"),
            ];
            let accents = [p.sig_emerald, p.sig_cyan, p.sig_violet];
            if let Some(chosen) = uw::segmented_mode_bar_accented(
                ui,
                dark,
                usize::from(self.stream_preset.as_u8()),
                &presets,
                &accents,
                egui::Id::unique(id_salt),
            ) {
                let next = StreamPreset::from_u8(chosen as u8);
                self.apply_stream_preset(next);
                self.save_persistent_config();
                self.show_toast(format!("Preset switched to {}", next.label()));
            }
        }
    }

    /// Compact inline mpv / VLC auto-sync controls shown under Quality Engine in Cinematic Mode.
    fn render_cinematic_player_sync_panel(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        ui.add_space(6.0);
        egui::Frame::NONE
            .fill(uw::with_alpha(p.ctrl_fill, 180))
            .stroke(egui::Stroke::new(1.0, p.card_stroke))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                #[cfg(target_os = "linux")]
                {
                    ui.label(
                        egui::RichText::new(
                            "Linux note: PipeWire Auto Lip-Sync already syncs browsers & players. PipeWire offset is auto-paused while Cinematic Mode is active to prevent double-sync.",
                        )
                        .size(10.5)
                        .color(p.muted_text),
                    );
                    ui.add_space(4.0);
                }

                let snap = self.lipsync_state.load();
                let mpv_active = self.lipsync_state.cinema_sync_active();
                let vlc_active = self
                    .vlc_bridge
                    .as_ref()
                    .is_some_and(cinema_sync::VlcHttpBridge::is_connected);
                let delay_ms = snap.recommended_audio_delay_ms();

                ui.horizontal_wrapped(|ui| {
                    if mpv_active || vlc_active {
                        let who = match (mpv_active, vlc_active) {
                            (true, true) => "mpv + VLC Synced",
                            (true, false) => "mpv Synced",
                            (false, true) => "VLC Synced",
                            _ => "Synced",
                        };
                        uw::status_pill(
                            ui,
                            &format!("{who} · {delay_ms} ms"),
                            p.ok_bg,
                            p.ok_fg,
                        );
                    } else if snap.streaming {
                        uw::status_pill(
                            ui,
                            &format!("Ready · {delay_ms} ms (waiting for player)"),
                            uw::with_alpha(p.sig_cyan, 28),
                            p.sig_cyan,
                        );
                    } else {
                        uw::status_pill(
                            ui,
                            &format!("Idle · 127.0.0.1:{DEFAULT_LIPSYNC_SYNC_PORT}"),
                            p.ctrl_fill,
                            p.muted_text,
                        );
                    }

                });
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    // 1-click mpv Auto-Sync installer
                    if self.mpv_script_installed_cache {
                        uw::status_pill(ui, "mpv Auto-Sync ✓", p.ok_bg, p.ok_fg);
                        if ui
                            .small_button("Remove mpv")
                            .on_hover_text("Remove mpv-audioshare-sync.lua from mpv scripts folder")
                            .clicked()
                        {
                            match cinema_sync::uninstall_mpv_script() {
                                Ok(()) => {
                                    self.mpv_script_installed_cache = false;
                                    self.show_toast("Removed mpv Auto-Sync script");
                                }
                                Err(e) => self.show_toast(e),
                            }
                        }
                    } else if ui
                        .small_button("Install mpv Auto-Sync")
                        .on_hover_text(
                            "One-click install into mpv scripts folder (auto-syncs every time mpv opens)",
                        )
                        .clicked()
                    {
                        match cinema_sync::install_mpv_script() {
                            Ok(path) => {
                                self.mpv_script_installed_cache = true;
                                self.show_toast(format!(
                                    "Installed {} — restart mpv to auto-sync!",
                                    path.display()
                                ));
                            }
                            Err(e) => self.show_toast(e),
                        }
                    }

                    // 1-click VLC launcher + built-in bridge toggle
                    if ui
                        .small_button("Launch VLC with Sync")
                        .on_hover_text(
                            "Starts VLC with its local HTTP interface enabled so AudioShare syncs it automatically",
                        )
                        .clicked()
                    {
                        if !self.vlc_auto_sync {
                            self.vlc_auto_sync = true;
                            self.sync_cinema_lipsync_services();
                            self.save_persistent_config();
                        }
                        match cinema_sync::launch_vlc_with_sync(
                            cinema_sync::DEFAULT_VLC_HTTP_PORT,
                            &self.vlc_http_password,
                        ) {
                            Ok(()) => self.show_toast("Launched VLC with AudioShare Sync"),
                            Err(e) => self.show_toast(e),
                        }
                    }

                    let vlc_lbl = if self.vlc_auto_sync {
                        "VLC Bridge: ON"
                    } else {
                        "VLC Bridge: OFF"
                    };
                    if uw::pill_choice(ui, dark, self.vlc_auto_sync, vlc_lbl) {
                        self.vlc_auto_sync = !self.vlc_auto_sync;
                        self.sync_cinema_lipsync_services();
                        self.save_persistent_config();
                    }

                    let help_lbl = if self.show_vlc_setup_help {
                        "VLC Setup ▴"
                    } else {
                        "VLC Setup ▾"
                    };
                    if ui.small_button(help_lbl).clicked() {
                        self.show_vlc_setup_help = !self.show_vlc_setup_help;
                    }
                });

                if self.show_vlc_setup_help {
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(3.0);
                    ui.label(
                        egui::RichText::new(
                            "Permanent VLC setup (once): Tools → Preferences → Show Settings: All → Interface → Main interfaces → check Web, then Lua → Lua HTTP → set password below.",
                        )
                        .size(10.5)
                        .color(p.muted_text),
                    );
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("VLC HTTP Password:")
                                .size(10.5)
                                .color(p.muted_text),
                        );
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.vlc_http_password)
                                .desired_width(110.0)
                                .password(true),
                        );
                        if resp.lost_focus() {
                            if let Some(ref mut vlc) = self.vlc_bridge {
                                vlc.update_password(self.vlc_http_password.clone());
                            }
                            self.save_persistent_config();
                        }
                        if ui.small_button("Copy VLC Cmd").clicked() {
                            let cmd = cinema_sync::vlc_launch_command(
                                cinema_sync::DEFAULT_VLC_HTTP_PORT,
                                &self.vlc_http_password,
                            );
                            ui.ctx().copy_text(cmd);
                            self.show_toast("Copied VLC sync launch command");
                        }
                        if ui.small_button("Copy Endpoint URL").clicked() {
                            ui.ctx().copy_text(format!(
                                "http://127.0.0.1:{DEFAULT_LIPSYNC_SYNC_PORT}/v1/lipsync"
                            ));
                            self.show_toast("Copied lip-sync endpoint URL");
                        }
                    });
                }
            });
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

        let is_focused = ctx.input(|i| i.focused);
        if let Some(interval_ms) = apply_unfocused_repaint_throttle(
            self.current_repaint_interval_ms(is_minimized),
            is_focused,
            is_hidden_or_minimized,
        ) {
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
            if host.telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed) <= 40 {
                self.bt_lipsync_card_dismissed = false;
            }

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

            let target_lipsync = if self.auto_bt_video_lipsync
                && !self.should_suppress_pipewire_lipsync_now()
            {
                total_lipsync_ms
            } else {
                0
            };
            if self.lipsync_tracker.should_apply(target_lipsync) {
                apply_automatic_video_lipsync_offset_ms(target_lipsync);
            }
            if self.enable_media_lipsync_server && self.cinematic_mode {
                let mpv_active = self.lipsync_state.cinema_sync_active();
                let vlc_active = self
                    .vlc_bridge
                    .as_ref()
                    .is_some_and(cinema_sync::VlcHttpBridge::is_connected);
                let cinema_live = mpv_active || vlc_active;
                let client_jitter_p95_ms =
                    (((host.telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed) as u32)
                        + 500)
                        / 1000) as u16;
                let adaptive_floor_ms = recommended_buffer_floor_ms_adaptive(
                    CINEMA_BUFFER_FLOOR_MS,
                    client_jitter_p95_ms,
                    cinema_live,
                );
                let streaming = client_count > 0;
                // Publish actual measured latency (with user manual_lipsync_trim_ms);
                // `adaptive_floor_ms` is diagnostic-only until a real client/host
                // audio jitter-buffer floor is wired so clean Wi-Fi (~34 ms) never
                // over-compensates and pulls audio early.
                let raw_snap = cinema_sync::build_lipsync_snapshot(
                    &host.telemetry,
                    client_count,
                    self.manual_lipsync_trim_ms,
                    streaming,
                );
                let now_ms = self.lipsync_state.elapsed_ms();
                let max_step_ms = lipsync_slew_max_step_ms(
                    self.last_lipsync_update_ms,
                    now_ms,
                    &mut self.lipsync_slew_accum_us,
                );
                self.last_lipsync_update_ms = Some(now_ms);
                let smoothed_ms =
                    self.lipsync_controller
                        .update_smooth(raw_snap, now_ms, max_step_ms);
                let published = LipsyncSnapshot {
                    total_latency_ms: smoothed_ms,
                    ..raw_snap
                };
                self.lipsync_state.publish(published);
                if let Some(ref mut vlc) = self.vlc_bridge {
                    vlc.set_delay_ms(published.recommended_audio_delay_ms());
                }
                if host.cinema_sync_active() != cinema_live {
                    audioshare_protocol::diagnostics::info(
                        "cinema-sync",
                        format!(
                            "active={} adaptive_floor_ms={} client_jitter_p95_ms={} smoothed_ms={}",
                            cinema_live, adaptive_floor_ms, client_jitter_p95_ms, smoothed_ms
                        ),
                    );
                    host.set_cinema_sync_active(cinema_live);
                }
            } else if host.cinema_sync_active() {
                host.set_cinema_sync_active(false);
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
                        .set_virtual_speaker_active(guard.is_virtual_speaker_active());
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
        if let Some((ref msg, shown_at)) = self.toast {
            let elapsed = shown_at.elapsed().as_secs_f32();
            if elapsed > 2.10 && elapsed < 2.55 && !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            let alpha = if elapsed > 2.15 {
                ((2.5 - elapsed) / 0.35).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let lower = msg.to_ascii_lowercase();
            let accent = if lower.contains("error")
                || lower.contains("failed")
                || lower.contains("unavailable")
                || lower.contains("invalid")
            {
                p.danger
            } else if lower.contains("warn") || lower.contains("removed") || lower.contains("paused") {
                p.sig_amber
            } else if lower.contains("active")
                || lower.contains("installed")
                || lower.contains("launched")
                || lower.contains("copied")
                || lower.contains("saved")
                || lower.contains("switched")
            {
                p.sig_emerald
            } else {
                p.sig_cyan
            };
            egui::Area::new(egui::Id::unique("studio_toast"))
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -36.0))
                .interactable(false)
                .show(&ctx, |ui| {
                    egui::Frame::new()
                        .fill(p.card_fill.gamma_multiply(alpha))
                        .stroke(egui::Stroke::new(1.2, accent.gamma_multiply(alpha)))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(14, 7))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(msg)
                                    .size(12.0)
                                    .strong()
                                    .color(p.ink_primary.gamma_multiply(alpha)),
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
            virtual_speaker_paused: self.virtual_speaker_paused_now(),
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

    fn set_virtual_speaker_enabled(&mut self, enabled: bool, ctx: Option<&egui::Context>) {
        if self.enable_virtual_speaker == enabled {
            return;
        }
        self.enable_virtual_speaker = enabled;
        let action = plan_virtual_speaker_toggle(
            cfg!(target_os = "linux"),
            self.enable_virtual_speaker,
            self.selected_app_idx.is_some() || self.app_route_task_in_flight,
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
        } else if action.update_os_guard_in_place && self.os_guard.is_some() {
            let reclaimed_null_sink = if action.guard_virtual_speaker {
                self.reclaim_pending_deferred_null_sink_module()
            } else {
                None
            };
            if let Some(ref mut guard) = self.os_guard {
                guard.reclaim_detached_virtual_speaker_module(reclaimed_null_sink);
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
        if self.phone_mic_receiver.is_some() && self.phone_rx_mode == target {
            self.flush_pin_if_dirty();
            self.dispatch_phone_mic_stop(ctx);
        } else {
            if self.block_start_for_update() {
                return;
            }
            self.flush_pin_if_dirty();
            let prev = self.phone_rx_mode;
            self.phone_rx_mode = target;
            if target == PhoneRxRoutingMode::VirtualMicForCalls {
                self.vbcable_card_dismissed = false;
            }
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
                .add_enabled(host_live || !self.update_blocks_new_starts(), on_air_btn)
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

                ui.add_enabled_ui(
                    !self.phone_mic_task_in_flight && (phone_live || !self.update_blocks_new_starts()),
                    |ui| {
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
                painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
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
            painter.rect_filled(rect, egui::CornerRadius::same(4), bg);
            if self.show_settings_modal {
                let accent_bar = egui::Rect::from_min_max(
                    egui::pos2(rect.left(), rect.top() + 8.0),
                    egui::pos2(rect.left() + 2.5, rect.bottom() - 8.0),
                );
                painter.rect_filled(accent_bar, egui::CornerRadius::same(2), p.sig_cyan);
            }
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
            quit_painter.rect_filled(quit_rect, egui::CornerRadius::same(4), quit_bg);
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
                    let footer_minimized = ui
                        .ctx()
                        .input(|i| i.viewport().minimized.unwrap_or(false));
                    let idle_label = format_idle_footer_repaint_label(
                        self.current_repaint_interval_ms(footer_minimized),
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

fn lipsync_slew_max_step_ms(prev_ms: Option<u64>, now_ms: u64, accum_us: &mut u64) -> u16 {
    let dt_ms = prev_ms
        .map(|p| now_ms.saturating_sub(p))
        .unwrap_or(16)
        .min(1000);
    if dt_ms == 0 {
        return 0;
    }
    // Accumulate fractional slew budget at 120 ms/s (120 us per ms of dt) so
    // effective slew rate stays ~120 ms/s across 60 Hz, 144 Hz, and 240 Hz UIs.
    *accum_us = accum_us.saturating_add(dt_ms.saturating_mul(120));
    let step = (*accum_us / 1000).min(60);
    *accum_us = if step == 60 {
        0
    } else {
        *accum_us - step * 1000
    };
    step as u16
}

#[cfg(test)]
mod lipsync_slew_tests {
    use super::lipsync_slew_max_step_ms;

    #[test]
    fn lipsync_slew_max_step_scales_with_dt_and_clamps() {
        // First tick (None -> default 16 ms): 1920 us -> 1 ms, remainder 920 us.
        let mut acc = 0u64;
        assert_eq!(lipsync_slew_max_step_ms(None, 500, &mut acc), 1);
        assert_eq!(acc, 920);

        // 10 Hz (100 ms frame): 12_000 us -> exact 12 ms.
        let mut acc10 = 0u64;
        assert_eq!(lipsync_slew_max_step_ms(Some(1000), 1100, &mut acc10), 12);
        assert_eq!(acc10, 0);

        // Minimize wake (5000 ms): clamped dt=1000 -> step capped at 60 ms, backlog cleared.
        let mut acc_wake = 500u64;
        assert_eq!(lipsync_slew_max_step_ms(Some(1000), 6000, &mut acc_wake), 60);
        assert_eq!(acc_wake, 0);

        // Clock rollback (now < prev) or duplicate timestamp: dt=0 -> 0 ms step.
        let mut acc_rb = 400u64;
        assert_eq!(lipsync_slew_max_step_ms(Some(2000), 1000, &mut acc_rb), 0);
        assert_eq!(acc_rb, 400);

        // Refresh-rate invariance: 1 second at 60 Hz, 144 Hz, and 240 Hz all yield ~120 ms/s.
        for (dt_ms, frames) in [(16u64, 62u64), (7u64, 143u64), (4u64, 250u64)] {
            let mut acc_hz = 0u64;
            let mut now = 1000u64;
            let mut total_step = 0u32;
            for _ in 0..frames {
                let prev = now;
                now += dt_ms;
                total_step += u32::from(lipsync_slew_max_step_ms(Some(prev), now, &mut acc_hz));
            }
            let elapsed_ms = frames * dt_ms;
            let expected_ms = ((elapsed_ms * 120) / 1000) as u32;
            assert!(
                total_step.abs_diff(expected_ms) <= 1,
                "dt={dt_ms}ms frames={frames}: total_step={total_step} expected~{expected_ms}"
            );
        }
    }
}

#[cfg(test)]
mod tests;
