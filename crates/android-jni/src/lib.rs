pub mod adpf;
mod discovery_bridge;
mod party_tx;
pub mod sidetone;
#[cfg(test)]
mod tests;

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU16, AtomicU8, Ordering};
use std::sync::{OnceLock, RwLock};

use audioshare_client_engine::{
    ClientConfig, ClientEngine, ClientStartupOptions, ClientTelemetry, StreamPreset,
};
use audioshare_host_engine::DEFAULT_PORT;
use audioshare_protocol::diagnostics;
use audioshare_protocol::dsp::unpack_vu_lr;
use audioshare_protocol::latency::codec_mode_name;

pub use adpf::{
    adpf_sanitize_actual_duration_us, adpf_target_work_duration_ns, collect_unique_tids,
    AdpfReportPolicy,
};
pub use discovery_bridge::{
    android_get_discovered_host_metadata, android_get_discovered_hosts_csv,
    android_set_scanner_paused, get_or_start_scanner,
};
pub use party_tx::{
    android_get_phone_mic_processing_config, android_set_phone_mic_processing_config,
    parse_target_endpoints, PartyCodecProfile, PartyHostTelemetry, PartyPeerSnapshot,
    PhoneMicTransmitter,
};
pub use sidetone::{
    android_set_mic_sidetone_config, sanitize_and_soft_clip, SidetoneConfig, SidetoneProcessor,
    SidetoneRing, GLOBAL_SIDETONE_CONFIG, SIDETONE_MAX_FRAMES, SIDETONE_MAX_SAMPLES,
    SIDETONE_SOFT_CLIP_LIMIT,
};

use party_tx::{
    db_to_tenths, format_party_peers_snapshot, parse_party_peer_ip, party_peer_trims_store,
    sanitize_party_peer_delay_trim_ms, sanitize_party_peer_gain_db, PartyPeerTrim,
    MAX_PARTY_PEER_TRIMS, PARTY_DESIRED_BITRATE_KBPS, PARTY_DESIRED_CODEC_PROFILE,
    PARTY_PEER_TRIMS_GEN,
};

static GLOBAL_ANDROID_CLIENT: RwLock<Option<ClientEngine>> = RwLock::new(None);
static GLOBAL_PHONE_MIC_TX: RwLock<Option<PhoneMicTransmitter>> = RwLock::new(None);
static CRASH_HOOK_INSTALLED: OnceLock<()> = OnceLock::new();
/// Last Bluetooth downstream delay reported by Android AudioManager. Stored
/// globally so a route report that runs before `android_start_stream` still
/// seeds the new `ClientEngine` immediately.
static LAST_REPORTED_BT_DELAY_MS: AtomicU16 = AtomicU16::new(0);
/// Persisted startup `StreamPreset` (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
/// seeded before `nativeStartClientConfigured` so connect/reconnect never desync.
static STARTUP_STREAM_PRESET: AtomicU8 = AtomicU8::new(0);
/// Persisted initial host quality command (`1..=5`, `0` = no change).
static STARTUP_INITIAL_QUALITY_CMD: AtomicU8 = AtomicU8::new(0);
/// Persisted initial host compressed bitrate command (`30..=34`, `0` = no change).
static STARTUP_INITIAL_BITRATE_CMD: AtomicU8 = AtomicU8::new(0);

#[inline]
fn with_client<R>(f: impl FnOnce(&ClientEngine) -> R) -> Option<R> {
    GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
}

#[inline]
fn with_mic_tx<R>(f: impl FnOnce(&PhoneMicTransmitter) -> R) -> Option<R> {
    GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()).as_ref().map(f)
}

/// Install the diagnostics crash hook once per Android process so a release
/// `panic = "abort"` writes the panic location and last 128 diagnostic events
/// to `crash_log_path` before termination.
pub fn android_install_crash_hook(crash_log_path: &str) {
    let trimmed = crash_log_path.trim();
    if trimmed.is_empty() {
        return;
    }
    CRASH_HOOK_INSTALLED.get_or_init(|| {
        diagnostics::install_crash_hook(std::path::PathBuf::from(trimmed));
    });
}

#[inline]
pub fn sanitize_initial_quality_cmd(cmd: u8) -> u8 {
    if (1..=5).contains(&cmd) {
        cmd
    } else {
        0
    }
}

#[inline]
pub fn sanitize_initial_bitrate_cmd(cmd: u8) -> u8 {
    if (30..=34).contains(&cmd) {
        cmd
    } else {
        0
    }
}

/// Seed startup `StreamPreset`, initial quality profile command (`1..=5`, `0` = none),
/// and initial bitrate command (`30..=34`, `0` = none) before calling
/// `nativeStartClientConfigured` so connect/reconnect/QuickConnectTile never desync.
pub fn android_set_startup_preferences(preset: u8, quality_cmd: u8, bitrate_cmd: u8) {
    STARTUP_STREAM_PRESET.store(StreamPreset::from_u8(preset).as_u8(), Ordering::Relaxed);
    STARTUP_INITIAL_QUALITY_CMD.store(sanitize_initial_quality_cmd(quality_cmd), Ordering::Relaxed);
    STARTUP_INITIAL_BITRATE_CMD.store(sanitize_initial_bitrate_cmd(bitrate_cmd), Ordering::Relaxed);
}

#[allow(clippy::too_many_arguments)]
pub fn build_client_startup_options(
    bass_db: f32,
    pres_db: f32,
    treb_db: f32,
    role: i32,
    crossfeed: bool,
    night_mode: bool,
    gaming_lock: bool,
) -> ClientStartupOptions {
    ClientStartupOptions {
        eq_bass_db_tenths: db_to_tenths(bass_db, -12.0, 12.0),
        eq_presence_db_tenths: db_to_tenths(pres_db, -12.0, 12.0),
        eq_treble_db_tenths: db_to_tenths(treb_db, -12.0, 12.0),
        channel_role: if (0..=4).contains(&role) { role as u8 } else { 0 },
        enable_binaural_crossfeed: crossfeed,
        enable_night_mode: night_mode,
        gaming_mode_hard_lock: gaming_lock,
        default_codec_backend_command: 21,
        latency_preset: StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
        initial_quality_cmd: sanitize_initial_quality_cmd(
            STARTUP_INITIAL_QUALITY_CMD.load(Ordering::Relaxed),
        ),
        initial_bitrate_cmd: sanitize_initial_bitrate_cmd(
            STARTUP_INITIAL_BITRATE_CMD.load(Ordering::Relaxed),
        ),
    }
}

/// Apply a high-level `StreamPreset` (`0` = Balanced, `1` = Gaming, `2` = Audiophile)
/// to both future startup options and any live `ClientEngine`.
pub fn android_set_stream_preset(preset: u8) {
    let parsed = StreamPreset::from_u8(preset);
    STARTUP_STREAM_PRESET.store(parsed.as_u8(), Ordering::Relaxed);
    with_client(|c| c.set_stream_preset(parsed));
}

/// Immediately request a UDP socket rebind on the active `ClientEngine` (e.g. on
/// Android Wi-Fi roam or Doze wake) so streaming recovers in `<50 ms` instead of
/// waiting for the 3 s silence watchdog.
pub fn android_trigger_socket_rebind() {
    with_client(ClientEngine::request_socket_rebind);
}

/// Request a wake/Doze-exit socket freshness check on the active `ClientEngine`.
/// Only rebinds if inbound traffic is actually stale (`>= 500 ms` non-DTX silence).
pub fn android_trigger_wake_socket_rebind() {
    with_client(ClientEngine::request_wake_socket_rebind);
}

pub fn android_start_stream(
    host_ip_port: &str,
    is_usb: bool,
    gain_db: f32,
    pin: Option<&str>,
    dolby_effects: bool,
) -> Result<(), String> {
    let options = build_client_startup_options(0.0, 0.0, 0.0, 0, false, false, false);
    android_start_stream_with_options(
        host_ip_port,
        is_usb,
        gain_db,
        pin,
        dolby_effects,
        options,
    )
}

pub fn android_start_stream_with_options(
    host_ip_port: &str,
    is_usb: bool,
    gain_db: f32,
    pin: Option<&str>,
    dolby_effects: bool,
    options: ClientStartupOptions,
) -> Result<(), String> {
    let trimmed = host_ip_port.trim();
    let addr: SocketAddr = trimmed
        .parse::<SocketAddr>()
        .or_else(|_| {
            trimmed
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        })
        .map_err(|e| {
            diagnostics::warn("session-start", format!("invalid host address: {e}"));
            format!("Invalid SocketAddr {}: {}", host_ip_port, e)
        })?;

    let existing = GLOBAL_ANDROID_CLIENT.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut existing) = existing {
        existing.stop();
    }

    // Kotlin can only report USB when the discovery row or caller knows it.
    // Android 11+ randomizes the RNDIS subnet, so also ask the host-engine
    // helper, which compares the address against local USB interfaces.
    let detected_usb = is_usb || audioshare_host_engine::is_usb_subnet_ip(addr.ip());
    let sanitized_gain_db = if gain_db.is_finite() {
        gain_db.clamp(-96.0, 24.0)
    } else {
        0.0
    };
    let cfg = ClientConfig {
        server_addr: addr,
        target_buffer_subframes: if detected_usb { 2.0 } else { 3.5 },
        preamp_gain_db: sanitized_gain_db,
        dolby_effects,
    };

    let initial_bt_delay = LAST_REPORTED_BT_DELAY_MS.load(Ordering::Relaxed);
    let client =
        ClientEngine::connect_with_options(cfg, pin, initial_bt_delay, options).map_err(|e| {
            diagnostics::error(
                "session-start",
                format!("connect failed to {}:{} ({})", addr.ip(), addr.port(), e),
            );
            e
        })?;
    // Log the parsed host/port, never the raw input or PIN: the PIN is a
    // separate argument and must not end up in a pasteable diagnostics bundle.
    diagnostics::info(
        "session-start",
        format!(
            "host={} port={} codec={} usb={}",
            addr.ip(),
            addr.port(),
            codec_mode_name(client.telemetry.codec_mode.load(Ordering::Relaxed)),
            detected_usb,
        ),
    );
    let prev = GLOBAL_ANDROID_CLIENT
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .replace(client);
    if let Some(mut prev) = prev {
        prev.stop();
    }
    Ok(())
}

pub fn android_stop_client_only() {
    let client = GLOBAL_ANDROID_CLIENT.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut client) = client {
        client.stop();
        // `stop()` consumes the running session but leaves `telemetry` intact.
        // Flatten the multi-line summary so the final counters survive in a
        // single event-log entry after the client has disconnected.
        diagnostics::info(
            "session-end",
            client
                .telemetry
                .diagnostics_summary(0.0)
                .replace('\n', " | "),
        );
    }
}

pub fn android_stop_stream() {
    android_stop_client_only();
    android_stop_phone_mic();
}

fn clear_party_peer_trims() {
    let mut guard = party_peer_trims_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !guard.is_empty() {
        guard.clear();
        PARTY_PEER_TRIMS_GEN.fetch_add(1, Ordering::Release);
    }
}

pub fn android_stop_phone_mic() {
    let mic = GLOBAL_PHONE_MIC_TX.write().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut mic) = mic {
        mic.stop();
    }
    clear_party_peer_trims();
}

/// Mute/unmute the Party cast at the capture source. The service owns this so
/// a notification toggle keeps working after the app goes to the background.
pub fn android_set_party_cast_muted(muted: bool) {
    with_mic_tx(|tx| tx.party_telemetry.cast_muted.store(muted, Ordering::Relaxed));
}

/// Set the user-locked Party codec profile and target bitrate. Updates both
/// global defaults (for future Party sessions) and any live Party transmitter.
pub fn android_set_party_codec_config(profile: u8, bitrate_kbps: u16) {
    let clamped_profile = PartyCodecProfile::from_u8(profile) as u8;
    let clamped_kbps = bitrate_kbps.clamp(64, 320);
    PARTY_DESIRED_CODEC_PROFILE.store(clamped_profile, Ordering::Relaxed);
    PARTY_DESIRED_BITRATE_KBPS.store(clamped_kbps, Ordering::Relaxed);
    with_mic_tx(|tx| {
        tx.party_telemetry.desired_codec_profile.store(clamped_profile, Ordering::Relaxed);
        tx.party_telemetry.desired_bitrate_kbps.store(clamped_kbps, Ordering::Relaxed);
    });
}

/// Set per-peer attenuation gain (`-24.0..=0.0 dB`) and delay trim (`-50..=50 ms`) for a
/// Party listener IP. Stored in the thread-safe trim registry so settings survive
/// brief reconnects and take effect immediately on active Party sessions.
pub fn android_set_party_peer_trim(peer_ip: &str, gain_db: f32, delay_trim_ms: i32) -> bool {
    let Some(ip) = parse_party_peer_ip(peer_ip) else {
        return false;
    };
    let clean_gain = sanitize_party_peer_gain_db(gain_db);
    let clean_delay = sanitize_party_peer_delay_trim_ms(delay_trim_ms);
    let changed = {
        let mut guard = party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner());
        if clean_gain == 0.0 && clean_delay == 0 {
            guard.remove(&ip).is_some()
        } else {
            if !guard.contains_key(&ip) && guard.len() >= MAX_PARTY_PEER_TRIMS {
                return false;
            }
            guard.insert(ip, PartyPeerTrim { gain_db: clean_gain, delay_trim_ms: clean_delay });
            true
        }
    };
    if changed {
        PARTY_PEER_TRIMS_GEN.fetch_add(1, Ordering::Release);
    }
    with_mic_tx(|tx| {
        let mut snap = tx
            .party_telemetry
            .active_peers_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for peer in snap.iter_mut() {
            if peer.ip == ip {
                peer.gain_db = clean_gain;
                peer.delay_trim_ms = clean_delay;
            }
        }
    });
    true
}

/// Return a pipe-delimited snapshot of active Party peers (`ip|delay_ms|gain_db|delay_trim_ms|fec_permille`).
pub fn android_get_party_peers_snapshot() -> String {
    with_mic_tx(|tx| {
        let snap = tx
            .party_telemetry
            .active_peers_snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        format_party_peers_snapshot(&snap)
    })
    .unwrap_or_default()
}

pub fn android_set_gain_db(gain_db: f32) {
    // Allow down to -96 dB so AudioEngineService mute reaches <= -60 dB silence.
    let tenths = db_to_tenths(gain_db, -96.0, 24.0);
    with_client(|c| c.telemetry.preamp_gain_db_tenths.store(tenths, Ordering::Relaxed));
}

/// Ask the client RX loop to drop a shared AAudio stream and reopen it in
/// Exclusive MMAP mode (one-shot, cleared by the loop once serviced).
pub fn android_request_exclusive_mmap_reclaim() {
    with_client(|c| c.telemetry.reclaim_exclusive_mmap.store(true, Ordering::Release));
}

pub fn android_report_bt_delay_ms(delay_ms: u16) {
    LAST_REPORTED_BT_DELAY_MS.store(delay_ms, Ordering::Relaxed);
    with_client(|c| c.telemetry.downstream_bt_delay_ms.store(delay_ms, Ordering::Relaxed));
}

fn apply_media_command(telemetry: &ClientTelemetry, cmd_code: u8) {
    // Quality/media, compressed bitrate, codec-backend, and gaming-lock
    // commands each have their own slot so a startup restore or mode toggle
    // cannot overwrite a command that has not reached the host yet.
    if cmd_code == 20 || cmd_code == 21 {
        telemetry
            .pending_codec_backend_command
            .store(cmd_code, Ordering::Relaxed);
    } else if (30..=34).contains(&cmd_code) {
        telemetry
            .pending_bitrate_command
            .store(cmd_code, Ordering::Relaxed);
    } else if cmd_code == 40 || cmd_code == 41 {
        telemetry
            .gaming_mode_hard_lock
            .store(cmd_code == 41, Ordering::Relaxed);
        telemetry
            .pending_gaming_lock_command
            .store(cmd_code, Ordering::Relaxed);
    } else {
        telemetry
            .pending_media_command
            .store(cmd_code, Ordering::Relaxed);
    }
}

pub fn android_send_media_command(cmd_code: u8) {
    with_client(|c| apply_media_command(&c.telemetry, cmd_code));
}

#[allow(clippy::too_many_arguments)]
pub fn android_configure_dsp(
    bass_db: f32,
    pres_db: f32,
    treb_db: f32,
    role: u8,
    crossfeed: bool,
    night_mode: bool,
    gaming_lock: bool,
    dolby_effects: bool,
) {
    with_client(|c| {
        let t = &c.telemetry;
        t.eq_bass_db_tenths.store(db_to_tenths(bass_db, -12.0, 12.0), Ordering::Relaxed);
        t.eq_presence_db_tenths.store(db_to_tenths(pres_db, -12.0, 12.0), Ordering::Relaxed);
        t.eq_treble_db_tenths.store(db_to_tenths(treb_db, -12.0, 12.0), Ordering::Relaxed);
        t.channel_role.store(if role <= 4 { role } else { 0 }, Ordering::Relaxed);
        t.enable_binaural_crossfeed.store(crossfeed, Ordering::Relaxed);
        t.enable_night_mode.store(night_mode, Ordering::Relaxed);
        t.gaming_mode_hard_lock.store(gaming_lock, Ordering::Relaxed);
        t.enable_dolby_effects.store(dolby_effects, Ordering::Relaxed);
    });
}

/// Return the measured p95 audio quantum work duration in microseconds across
/// active native real-time threads (max of client RX/DSP p95 and phone-mic/Party
/// TX p95), or `0` when idle/DTX. Consumed by Android ADPF `reportActualWorkDuration`.
pub fn android_get_work_duration_us() -> i64 {
    let rx_us = with_client(|c| c.telemetry.work_duration_p95_us()).unwrap_or(0);
    let tx_us = with_mic_tx(|tx| tx.party_telemetry.work_duration_p95_us.load(Ordering::Relaxed))
        .unwrap_or(0);
    rx_us.max(tx_us).min(i64::MAX as u64) as i64
}

/// Total slot count of the Android JNI telemetry `LongArray`:
/// - `0..10`: legacy counters (rx, lossless, fec, plc, drift, auth, silence, dtx, host vol, group delay)
/// - `10..22`: live latency breakdown & codec mode
/// - `22..24`: Party Host telemetry
/// - `24`: legacy mono client output VU peak (`0..=100`)
/// - `25`: v1.1 stereo client output VU left peak (`0..=100`)
/// - `26`: v1.1 stereo client output VU right peak (`0..=100`)
/// - `27`: v1.1 wire protocol v2/v3 mismatch flag (`0` = ok, `1` = mismatch)
/// - `28`: v1.1 host-synced Stream Feel / Quality Profile state (`ASULHST3`)
pub const ANDROID_TELEMETRY_LEN: usize = 29;
pub const TELEMETRY_IDX_STEREO_VU_LEFT: usize = 25;
pub const TELEMETRY_IDX_STEREO_VU_RIGHT: usize = 26;
pub const TELEMETRY_IDX_PROTOCOL_MISMATCH: usize = 27;
pub const TELEMETRY_IDX_HOST_SYNCED_STATE: usize = 28;

#[inline]
fn write_v11_telemetry_slots(
    stats: &mut [i64; ANDROID_TELEMETRY_LEN],
    vu_lr_packed: u16,
    protocol_mismatch: bool,
) {
    let (vu_l, vu_r) = unpack_vu_lr(vu_lr_packed);
    stats[TELEMETRY_IDX_STEREO_VU_LEFT] = vu_l as i64;
    stats[TELEMETRY_IDX_STEREO_VU_RIGHT] = vu_r as i64;
    stats[TELEMETRY_IDX_PROTOCOL_MISMATCH] = i64::from(protocol_mismatch);
}

/// Snapshot live client + Party Host telemetry into the 28-slot JNI array.
/// Indices `0..25` remain 100% backward-compatible with v1.0 callers.
/// Fill a caller-owned slice with the 29-slot Android JNI telemetry snapshot.
/// Returns `false` when `out.len() < ANDROID_TELEMETRY_LEN` without mutating `out`.
pub fn android_fill_telemetry_into(out: &mut [i64]) -> bool {
    if out.len() < ANDROID_TELEMETRY_LEN {
        return false;
    }
    let stats = android_collect_telemetry();
    out[..ANDROID_TELEMETRY_LEN].copy_from_slice(&stats);
    true
}

/// Return the latest authenticated/decrypted `ASULMET1` Now-Playing metadata
/// from the active client session formatted as `"state|title|artist"`
/// (`state` is `"1"` for playing, `"0"` for paused), or `""` when disconnected
/// or cleared.
pub fn android_get_client_now_playing() -> String {
    let guard = GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner());
    let Some(ref c) = *guard else {
        return String::new();
    };
    let Some(np) = c.telemetry.now_playing() else {
        return String::new();
    };
    let clean = |s: &str| -> String {
        s.chars().filter(|&ch| !ch.is_control() && ch != '|').collect()
    };
    let state = if np.is_playing { "1" } else { "0" };
    format!("{}|{}|{}", state, clean(&np.title), clean(&np.artist))
}

pub fn android_collect_telemetry() -> [i64; ANDROID_TELEMETRY_LEN] {
    let mut stats = [0i64; ANDROID_TELEMETRY_LEN];
    if let Some(ref c) = *GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()) {
        let latency = c.telemetry.latency_snapshot(0.0);
        stats[0] = c.telemetry.packets_received.load(Ordering::Relaxed) as i64;
        stats[1] = c.telemetry.primary_frames_played.load(Ordering::Relaxed) as i64;
        stats[2] = c.telemetry.fec_healed_frames.load(Ordering::Relaxed) as i64;
        stats[3] = c.telemetry.plc_extrapolated_frames.load(Ordering::Relaxed) as i64;
        stats[4] = c.telemetry.clock_drift_ppm.load(Ordering::Relaxed) as i64;
        stats[5] = c.telemetry.auth_failures.load(Ordering::Relaxed) as i64;
        stats[6] = c
            .telemetry
            .seconds_since_last_packet
            .load(Ordering::Relaxed) as i64;
        stats[7] = i64::from(c.telemetry.server_dtx_silent.load(Ordering::Relaxed));
        stats[8] = c.telemetry.host_volume.load(Ordering::Relaxed) as i64;
        stats[9] = c.telemetry.max_group_delay_ms.load(Ordering::Relaxed) as i64;
        stats[10] = c.telemetry.downstream_hw_delay_ms.load(Ordering::Relaxed) as i64;
        stats[11] = c.telemetry.packet_interval_us.load(Ordering::Relaxed) as i64;
        stats[12] = c.telemetry.network_jitter_us.load(Ordering::Relaxed) as i64;
        stats[13] = c.telemetry.adaptive_buffer_us.load(Ordering::Relaxed) as i64;
        stats[14] = c.telemetry.target_buffer_us.load(Ordering::Relaxed) as i64;
        stats[15] = c.telemetry.buffered_audio_us.load(Ordering::Relaxed) as i64;
        stats[16] = c.telemetry.group_sync_extra_us.load(Ordering::Relaxed) as i64;
        stats[17] = c.telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed) as i64;
        stats[18] = i64::from(c.telemetry.prebuffer_ready.load(Ordering::Relaxed));
        stats[19] = c.telemetry.codec_mode.load(Ordering::Relaxed) as i64;
        stats[20] = (latency.estimated_one_way_ms() * 10.0).round() as i64;
        stats[21] = (latency.codec_lookahead_ms * 10.0).round() as i64;
        stats[24] = c.telemetry.client_vu_peak_pct.load(Ordering::Relaxed) as i64;
        write_v11_telemetry_slots(
            &mut stats,
            c.telemetry.client_vu_peak_lr_packed.load(Ordering::Relaxed),
            c.telemetry.protocol_mismatch.load(Ordering::Relaxed),
        );
        stats[TELEMETRY_IDX_HOST_SYNCED_STATE] =
            c.telemetry.host_synced_state_packed.load(Ordering::Acquire) as i64;
    }
    if let Some(ref tx) = *GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()) {
        // Pack Party Host telemetry into slots 22 and 23:
        // stats[22]: (capture_vu << 40) | (remote_cmd << 32) | (bound_port << 16)
        //            | (active_codec_mode << 8) | listener_count
        // stats[23]: party max_group_delay_ms
        let listeners = tx.party_telemetry.listener_count.load(Ordering::Relaxed) as i64;
        let mode = tx.party_telemetry.active_codec_mode.load(Ordering::Relaxed) as i64;
        let port = tx.party_telemetry.bound_port as i64;
        // Telemetry polling must be read-only: the UI calls this every
        // 60-250 ms for the VU meter, so consuming the pending command here
        // would steal peer media keys from partyMediaPollRunnable. The
        // dedicated nativeTakePartyMediaCommand() owns consumption.
        let remote_cmd = tx
            .party_telemetry
            .pending_remote_media_cmd
            .load(Ordering::Relaxed) as i64;
        let party_vu = tx
            .party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed) as i64;
        stats[22] =
            (party_vu << 40) | (remote_cmd << 32) | (port << 16) | (mode << 8) | listeners;
        stats[23] = tx
            .party_telemetry
            .max_group_delay_ms
            .load(Ordering::Relaxed) as i64;
    }
    stats
}

/// Trigger the 180 ms 1 kHz acoustic role-identification ping chime on the
/// active client engine. Returns `true` if an active engine was triggered.
pub fn android_trigger_ping_chime() -> bool {
    with_client(ClientEngine::trigger_ping_chime).is_some()
}

/// Export the rolling 30-second stereo PCM16 audio snapshot from the active
/// client engine as RIFF/WAVE bytes (empty if no client engine is active).
pub fn android_export_snapshot_wav() -> Vec<u8> {
    with_client(ClientEngine::export_snapshot_wav).unwrap_or_default()
}

#[cfg(target_os = "android")]
pub mod android_native {
    use super::*;
    use audioshare_protocol::SUBFRAME_STEREO_SAMPLES;
    use jni::objects::{JClass, JString};
    use jni::sys::{jboolean, jbyteArray, jfloat, jint, jintArray, jlong, jlongArray, jstring};
    use jni::JNIEnv;

    fn jstring_or_null(env: &JNIEnv, value: String) -> jstring {
        match env.new_string(value) {
            Ok(s) => s.into_raw(),
            Err(_) => {
                let _ = env.exception_clear();
                std::ptr::null_mut()
            }
        }
    }

    fn jstring_to_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
        match env.get_string(s) {
            Ok(v) => Some(v.into()),
            Err(_) => {
                let _ = env.exception_clear();
                None
            }
        }
    }

    fn jstring_to_trimmed_opt(env: &mut JNIEnv, s: &JString) -> Option<String> {
        jstring_to_string(env, s).and_then(|v| {
            let t = v.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetClientNowPlaying(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        jstring_or_null(&env, android_get_client_now_playing())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiscoveredHostsNullable(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        jstring_or_null(&env, android_get_discovered_hosts_csv())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiscoveredHostMetadata(
        mut env: JNIEnv,
        _class: JClass,
        host_addr: JString,
    ) -> jstring {
        let metadata = jstring_to_trimmed_opt(&mut env, &host_addr)
            .map(|addr| android_get_discovered_host_metadata(&addr))
            .unwrap_or_default();
        jstring_or_null(&env, metadata)
    }

    /// Pause or resume UDP discovery scanning (e.g. while switching networks).
    /// Mirrors `nativeSetScannerPaused(paused: Boolean)` on the Kotlin side.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetScannerPaused(
        _env: JNIEnv,
        _class: JClass,
        paused: jboolean,
    ) {
        android_set_scanner_paused(paused != 0);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClient(
        env: JNIEnv,
        class: JClass,
        host_addr: JString,
        is_usb: jboolean,
        gain_db: jfloat,
        pin: JString,
        dolby_effects: jboolean,
    ) -> jboolean {
        Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClientConfigured(
            env,
            class,
            host_addr,
            is_usb,
            gain_db,
            pin,
            dolby_effects,
            0.0,
            0.0,
            0.0,
            0,
            0,
            0,
            0,
        )
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartClientConfigured(
        mut env: JNIEnv,
        _class: JClass,
        host_addr: JString,
        is_usb: jboolean,
        gain_db: jfloat,
        pin: JString,
        dolby_effects: jboolean,
        bass_db: jfloat,
        pres_db: jfloat,
        treb_db: jfloat,
        role: jint,
        crossfeed: jboolean,
        night_mode: jboolean,
        gaming_lock: jboolean,
    ) -> jboolean {
        let Some(addr_rust) = jstring_to_string(&mut env, &host_addr) else {
            return 0;
        };
        let pin_opt = jstring_to_trimmed_opt(&mut env, &pin);
        let options = build_client_startup_options(
            bass_db,
            pres_db,
            treb_db,
            role,
            crossfeed != 0,
            night_mode != 0,
            gaming_lock != 0,
        );
        jboolean::from(
            android_start_stream_with_options(
                &addr_rust,
                is_usb != 0,
                gain_db,
                pin_opt.as_deref(),
                dolby_effects != 0,
                options,
            )
            .is_ok(),
        )
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStopClient(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_stop_client_only();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetGainDb(
        _env: JNIEnv,
        _class: JClass,
        gain_db: jfloat,
    ) {
        android_set_gain_db(gain_db);
    }

    /// Service-owned "Mute Cast" action for the Party Host notification.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyCastMuted(
        _env: JNIEnv,
        _class: JClass,
        muted: jboolean,
    ) {
        android_set_party_cast_muted(muted != 0);
    }

    /// User-locked Party codec profile and bitrate configuration.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyCodecConfig(
        _env: JNIEnv,
        _class: JClass,
        codec_profile: jint,
        bitrate_kbps: jint,
    ) {
        android_set_party_codec_config(
            codec_profile.clamp(0, 3) as u8,
            bitrate_kbps.clamp(64, 320) as u16,
        );
    }

    /// Per-peer Party attenuation gain (`-24..0 dB`) and delay trim (`-50..+50 ms`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPartyPeerTrim(
        mut env: JNIEnv,
        _class: JClass,
        peer_ip: JString,
        gain_db: jfloat,
        delay_trim_ms: jint,
    ) -> jboolean {
        let Some(ip_str) = jstring_to_trimmed_opt(&mut env, &peer_ip) else {
            return 0;
        };
        if android_set_party_peer_trim(&ip_str, gain_db, delay_trim_ms) { 1 } else { 0 }
    }

    /// Active Party peers snapshot (`ip|delay_ms|gain_db|delay_trim_ms|fec_permille`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetPartyPeersSnapshot(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        jstring_or_null(&env, android_get_party_peers_snapshot())
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeReportBluetoothDelayMs(
        _env: JNIEnv,
        _class: JClass,
        delay_ms: jint,
    ) {
        android_report_bt_delay_ms(delay_ms.clamp(0, u16::MAX as jint) as u16);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetStartupPreferences(
        _env: JNIEnv,
        _class: JClass,
        preset: jint,
        quality_cmd: jint,
        bitrate_cmd: jint,
    ) {
        android_set_startup_preferences(
            preset.clamp(0, u8::MAX as jint) as u8,
            quality_cmd.clamp(0, u8::MAX as jint) as u8,
            bitrate_cmd.clamp(0, u8::MAX as jint) as u8,
        );
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetStreamPreset(
        _env: JNIEnv,
        _class: JClass,
        preset: jint,
    ) {
        android_set_stream_preset(preset.clamp(0, u8::MAX as jint) as u8);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTriggerSocketRebind(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_trigger_socket_rebind();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTriggerWakeSocketRebind(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_trigger_wake_socket_rebind();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSendMediaCommand(
        _env: JNIEnv,
        _class: JClass,
        cmd_code: jint,
    ) {
        if let Ok(code) = u8::try_from(cmd_code) {
            android_send_media_command(code);
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeConfigureDsp(
        _env: JNIEnv,
        _class: JClass,
        bass_db: jfloat,
        pres_db: jfloat,
        treb_db: jfloat,
        role: jint,
        crossfeed: jboolean,
        night_mode: jboolean,
        gaming_lock: jboolean,
        dolby_effects: jboolean,
    ) {
        android_configure_dsp(
            bass_db,
            pres_db,
            treb_db,
            if (0..=4).contains(&role) { role as u8 } else { 0 },
            crossfeed != 0,
            night_mode != 0,
            gaming_lock != 0,
            dolby_effects != 0,
        );
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativePushCapturedAudio(
        env: JNIEnv,
        _class: JClass,
        pcm_float: jni::objects::JFloatArray,
    ) {
        // A null Java array makes get_float_array_region fail and leaves a
        // pending exception. Bail out before the copy and clear it so the next
        // JNI call on this thread starts with a clean exception state.
        if pcm_float.is_null() {
            return;
        }
        let total_len = match env.get_array_length(&pcm_float) {
            Ok(n) if n > 0 => n as usize,
            _ => {
                let _ = env.exception_clear();
                return;
            }
        };
        let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut offset = 0usize;
        let mut pushed_any = false;
        while offset < total_len {
            let chunk = (total_len - offset).min(SUBFRAME_STEREO_SAMPLES);
            if env
                .get_float_array_region(&pcm_float, offset as i32, &mut buf[..chunk])
                .is_err()
            {
                let _ = env.exception_clear();
                break;
            }
            let guard = GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner());
            let Some(ref tx) = *guard else { return };
            tx.mic_input_ring.push_samples(&buf[..chunk]);
            pushed_any = true;
            offset += chunk;
        }
        if pushed_any {
            let guard = GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner());
            if let Some(ref tx) = *guard {
                tx.unpark_tx_if_ready();
            }
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStartPhoneMic(
        mut env: JNIEnv,
        _class: JClass,
        host_ip: JString,
        use_hardware_mic: jboolean,
        pin: JString,
    ) -> jboolean {
        let Some(ip_rust) = jstring_to_string(&mut env, &host_ip) else {
            return 0;
        };
        let pin_opt = jstring_to_trimmed_opt(&mut env, &pin);
        android_stop_phone_mic();
        if let Ok(tx) =
            PhoneMicTransmitter::start_with_pin(&ip_rust, use_hardware_mic != 0, pin_opt.as_deref())
        {
            let prev = GLOBAL_PHONE_MIC_TX
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .replace(tx);
            if let Some(mut prev) = prev {
                prev.stop();
            }
            1
        } else {
            0
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeStopPhoneMic(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_stop_phone_mic();
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetPhoneMicProcessingConfig(
        _env: JNIEnv,
        _class: JClass,
        pickup_mode: jint,
        gate_threshold_db: jint,
        rnnoise_enabled: jboolean,
    ) {
        let clamped_mode = pickup_mode.clamp(0, 3) as u8;
        let clamped_db = gate_threshold_db.clamp(-65, -30) as i8;
        android_set_phone_mic_processing_config(clamped_mode, clamped_db, rnnoise_enabled != 0);
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetPhoneMicProcessingConfig(
        _env: JNIEnv,
        _class: JClass,
    ) -> jlong {
        android_get_phone_mic_processing_config() as jlong
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeSetMicSidetoneConfig(
        _env: JNIEnv,
        _class: JClass,
        enabled: jboolean,
        gain_pct: jint,
        headset_connected: jboolean,
    ) {
        let clamped_gain = gain_pct.clamp(0, 100) as u8;
        android_set_mic_sidetone_config(enabled != 0, clamped_gain, headset_connected != 0);
    }

    /// Return the kernel TIDs of the native real-time threads that are
    /// currently running (client RX/DSP first, then the phone-mic/Party
    /// transmitter). ADPF hint sessions must cover those threads, not the
    /// Android main thread that happens to call the JNI function.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetRealtimeTids(
        env: JNIEnv,
        _class: JClass,
    ) -> jintArray {
        let candidates = [
            with_client(|c| c.telemetry.rt_thread_tid.load(Ordering::Relaxed)).unwrap_or(0),
            with_mic_tx(|tx| tx.party_telemetry.rt_thread_tid.load(Ordering::Relaxed)).unwrap_or(0),
        ];
        let (tids, count) = collect_unique_tids(&candidates);
        let Ok(arr) = env.new_int_array(count as i32) else {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        };
        if count > 0 && env.set_int_array_region(&arr, 0, &tids[..count]).is_err() {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        }
        arr.into_raw()
    }

    /// Return the measured p95 active audio quantum work duration in
    /// microseconds (`0` when idle, positive µs when streaming/transmitting)
    /// for Android ADPF `PerformanceHintManager.Session.reportActualWorkDuration`.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetWorkDurationUs(
        _env: JNIEnv,
        _class: JClass,
    ) -> jlong {
        android_get_work_duration_us() as jlong
    }

    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetTelemetry(
        env: JNIEnv,
        _class: JClass,
    ) -> jlongArray {
        let stats = android_collect_telemetry();
        let Ok(arr) = env.new_long_array(stats.len() as i32) else {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        };
        if env.set_long_array_region(&arr, 0, &stats).is_err() {
            let _ = env.exception_clear();
            return std::ptr::null_mut();
        }
        arr.into_raw()
    }

    /// Zero-allocation telemetry poll: writes all 29 telemetry slots into a
    /// caller-reused Java `LongArray` via `set_long_array_region`.
    /// Returns `1` (JNI_TRUE) on success, `0` if `out` is null, shorter than
    /// `ANDROID_TELEMETRY_LEN`, or JNI region write fails.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeFillTelemetry(
        env: JNIEnv,
        _class: JClass,
        out: jni::objects::JLongArray,
    ) -> jboolean {
        if out.is_null() {
            return 0;
        }
        let Ok(len) = env.get_array_length(&out) else {
            let _ = env.exception_clear();
            return 0;
        };
        if usize::try_from(len).map_or(true, |n| n < ANDROID_TELEMETRY_LEN) {
            return 0;
        }
        let stats = android_collect_telemetry();
        if env.set_long_array_region(&out, 0, &stats).is_err() {
            let _ = env.exception_clear();
            return 0;
        }
        1
    }

    /// Atomically consume the next pending remote media command (10..=12) for
    /// `AudioEngineService.partyMediaPollRunnable` without racing UI polling.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTakePartyMediaCommand(
        _env: JNIEnv,
        _class: JClass,
    ) -> jint {
        with_mic_tx(|tx| tx.party_telemetry.pending_remote_media_cmd.swap(0, Ordering::Relaxed) as jint)
            .unwrap_or(0)
    }

    /// Return a pasteable diagnostics bundle (platform info + live telemetry +
    /// event log) from the Rust side.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetDiagnostics(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let mut summary = String::from("Platform: Android JNI");
        if let Some(ref client) = *GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner()) {
            summary.push('\n');
            summary.push_str(&client.telemetry.diagnostics_summary(0.0));
        }
        if let Some(ref tx) = *GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner()) {
            let party = &tx.party_telemetry;
            summary.push('\n');
            summary.push_str(&format!(
                "Party Host: peers={} codec={} port={} sync={}ms muted={}",
                party.listener_count.load(Ordering::Relaxed),
                codec_mode_name(party.active_codec_mode.load(Ordering::Relaxed)),
                party.bound_port,
                party.max_group_delay_ms.load(Ordering::Relaxed),
                party.cast_muted.load(Ordering::Relaxed),
            ));
        }
        let report = diagnostics::export_report(&summary);
        jstring_or_null(&env, report)
    }

    /// Export the rolling 30-second packet-arrival trace as a `sim_probe --trace-in`
    /// compatible CSV (`seq,send_ms,arrival_ms,lost,subframes,codec_mode`).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeExportTraceCsv(
        env: JNIEnv,
        _class: JClass,
    ) -> jstring {
        let csv = with_client(ClientEngine::export_trace_csv)
            .unwrap_or_else(|| String::from("seq,send_ms,arrival_ms,lost,subframes,codec_mode\n"));
        jstring_or_null(&env, csv)
    }

    /// Return the current client authentication failure count so Android UI
    /// can prompt for a corrected host PIN on mismatch.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeGetAuthFailures(
        _env: JNIEnv,
        _class: JClass,
    ) -> jlong {
        with_client(|c| c.telemetry.auth_failures.load(Ordering::Relaxed) as jlong).unwrap_or(0)
    }

    /// Bridge Kotlin-side state transitions into the shared ring-buffered
    /// diagnostics log. Mirrors
    /// `AudioEngineService.nativeLogEvent(level, component, message)`:
    /// level 0 = info, 1 = warn, anything else = error.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeLogEvent(
        mut env: JNIEnv,
        _class: JClass,
        level: jint,
        component: JString,
        message: JString,
    ) {
        let component = jstring_to_string(&mut env, &component).unwrap_or_else(|| "kotlin".into());
        let message = jstring_to_string(&mut env, &message).unwrap_or_default();
        match level {
            0 => diagnostics::info(&component, &message),
            1 => diagnostics::warn(&component, &message),
            _ => diagnostics::error(&component, &message),
        }
    }

    /// Ask the client to drop its shared AAudio stream and reopen it in
    /// Exclusive MMAP mode (one-shot, consumed by the RX loop on focus regain).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeRequestExclusiveMmapReclaim(
        _env: JNIEnv,
        _class: JClass,
    ) {
        android_request_exclusive_mmap_reclaim();
    }

    /// Install the native panic hook once per process. Mirrors
    /// `AudioEngineService.nativeInstallCrashHook(crashLogPath)`.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeInstallCrashHook(
        mut env: JNIEnv,
        _class: JClass,
        crash_log_path: JString,
    ) {
        let Some(path) = jstring_to_string(&mut env, &crash_log_path) else {
            return;
        };
        android_install_crash_hook(&path);
    }

    /// Trigger the 180 ms 1 kHz role-identification ping chime on the active
    /// client engine. Returns JNI true (`1`) if triggered, false (`0`) if idle.
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeTriggerPingChime(
        _env: JNIEnv,
        _class: JClass,
    ) -> jboolean {
        jboolean::from(android_trigger_ping_chime())
    }

    /// Export the rolling 30-second stereo PCM16 audio snapshot as a RIFF/WAVE
    /// byte array (empty array if no active client engine; never panics).
    #[no_mangle]
    pub extern "system" fn Java_com_audioshare_ultra_service_AudioEngineService_nativeExportSnapshotWav(
        env: JNIEnv,
        _class: JClass,
    ) -> jbyteArray {
        let wav = android_export_snapshot_wav();
        match env.byte_array_from_slice(&wav) {
            Ok(arr) => arr.into_raw(),
            Err(_) => {
                let _ = env.exception_clear();
                std::ptr::null_mut()
            }
        }
    }
}

