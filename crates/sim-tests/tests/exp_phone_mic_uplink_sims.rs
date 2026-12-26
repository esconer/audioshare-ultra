//! Phone Mic / Uplink Call Path Simulation Suite (S3)
//!
//! Deterministic, zero-Python simulation suite quantifying:
//! - **N1 (Phone Mic DTX)**: 60 s realistic voice call (35% active speech,
//!   50% listening silence, 15% muted) at 2.5 ms subframes for both Wi-Fi
//!   (200 pps, 2 sf/pkt) and USB (400 pps, 1 sf/pkt), mirroring the exact
//!   `HwMicDtxState` contract in `crates/android-jni/src/party_tx.rs`.
//! - **N5 (Rapid stop->restart reconnects)**: Exact `ReplayWindow` behavior
//!   from `crates/host-engine/src/virtual_mic.rs` across 50 ms, 200 ms,
//!   800 ms, and 1600 ms gaps restarting at `seq = 0`, comparing before vs
//!   after `stream_epoch` reset.
//! - **N4 (PC speaker bleed)**: Real `MicRumbleAndNoiseGate` from
//!   `audioshare-protocol` paired with a sidechain ducking envelope (-12 dB,
//!   -15 dB, -18 dB floor attenuation) for far-end bleed at -24 dBFS vs
//!   near-end speech at -14 dBFS, measuring attenuation, separation, and
//!   attack/release timing.

use audioshare_host_engine::virtual_mic::{group_sync_pad_subframes, PhoneRxRoutingMode};
use audioshare_protocol::sync_and_eq::{
    MicPickupMode, MicRumbleAndNoiseGate, MIC_GATE_THRESHOLD_DEFAULT_DB,
};
use audioshare_protocol::{SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

// ---------------------------------------------------------------------------
// Exact mirror of `HwMicDtxState` from `crates/android-jni/src/party_tx.rs`
// (`crates/android-jni` is not a dependency of `audioshare-sim-tests`).
// ---------------------------------------------------------------------------
const HW_MIC_DTX_SILENT_SUBFRAMES: u32 = 600; // 600 * 2.5 ms = 1.5 s hangover
const HW_MIC_DTX_HEARTBEAT_INTERVAL_MS: u64 = 200; // 5 pps keepalive in DTX

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HwMicDtxDecision {
    dtx_active: bool,
    send_heartbeat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HwMicDtxState {
    silent_subframes: u32,
    in_dtx: bool,
    last_heartbeat_ms: u64,
}

impl HwMicDtxState {
    const fn new() -> Self {
        Self {
            silent_subframes: 0,
            in_dtx: false,
            last_heartbeat_ms: 0,
        }
    }

    fn step(
        &mut self,
        muted: bool,
        packet_is_silent: bool,
        subframes: u32,
        now_ms: u64,
    ) -> HwMicDtxDecision {
        let was_in_dtx = self.in_dtx;
        let max_count = HW_MIC_DTX_SILENT_SUBFRAMES + 1;
        if muted {
            self.silent_subframes = max_count;
            self.in_dtx = true;
        } else if !packet_is_silent {
            self.silent_subframes = 0;
            self.in_dtx = false;
            return HwMicDtxDecision {
                dtx_active: false,
                send_heartbeat: false,
            };
        } else {
            self.silent_subframes = self
                .silent_subframes
                .saturating_add(subframes)
                .min(max_count);
            self.in_dtx = self.silent_subframes > HW_MIC_DTX_SILENT_SUBFRAMES;
        }

        if !self.in_dtx {
            return HwMicDtxDecision {
                dtx_active: false,
                send_heartbeat: false,
            };
        }

        let due = !was_in_dtx
            || now_ms.saturating_sub(self.last_heartbeat_ms) >= HW_MIC_DTX_HEARTBEAT_INTERVAL_MS;
        if due {
            self.last_heartbeat_ms = now_ms;
        }
        HwMicDtxDecision {
            dtx_active: true,
            send_heartbeat: due,
        }
    }
}

// ---------------------------------------------------------------------------
// Exact mirror of `ReplayWindow` from `crates/host-engine/src/virtual_mic.rs`
// (lines 1514-1583; private to `virtual_mic`).
// ---------------------------------------------------------------------------
const IDLE_STANDBY_RESET_MS: u64 = 1500;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct MirrorReplayWindow {
    initialized: bool,
    max_seq: u16,
    bitmap: u64,
}

impl MirrorReplayWindow {
    fn check_and_record(&mut self, seq: u16) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        let delta = seq.wrapping_sub(self.max_seq) as i16;
        if delta > 0 {
            let shift = delta as u32;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.max_seq = seq;
            true
        } else if delta >= -63 {
            let shift = (-delta) as u32;
            let bit = 1u64 << shift;
            if (self.bitmap & bit) != 0 {
                false
            } else {
                self.bitmap |= bit;
                true
            }
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// N1: 60-second realistic voice call DTX simulation
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallState {
    Speech,
    Silence,
    Muted,
}

/// Build a deterministic 60 s call timeline (24,000 x 2.5 ms subframes):
/// - Active speech: 8,400 sf (35.0%)
/// - Listening silence: 12,000 sf (50.0%)
/// - Muted: 3,600 sf (15.0%)
///
/// Includes multi-second speech turns, short breathing pauses (<1.5 s),
/// long listening pauses (>1.5 s), and rapid mute toggles.
fn build_60s_call_timeline() -> Vec<CallState> {
    let segments: &[(CallState, usize)] = &[
        // Intro exchange (speech + short pauses)
        (CallState::Speech, 1200),  // 3.0 s
        (CallState::Silence, 240),  // 0.6 s (inside 1.5 s hangover)
        (CallState::Speech, 800),   // 2.0 s
        (CallState::Silence, 1600), // 4.0 s (enters DTX)
        // Listening turn + rapid mute toggle
        (CallState::Muted, 1200),  // 3.0 s (instant DTX)
        (CallState::Speech, 1000), // 2.5 s (instant wake)
        (CallState::Silence, 400), // 1.0 s (inside hangover)
        (CallState::Speech, 600),  // 1.5 s
        (CallState::Silence, 2000), // 5.0 s (enters DTX)
        // Mid-call discussion
        (CallState::Muted, 600),    // 1.5 s
        (CallState::Silence, 1000), // 2.5 s (unmuted while listening)
        (CallState::Speech, 1400),  // 3.5 s
        (CallState::Silence, 360),  // 0.9 s (inside hangover)
        (CallState::Speech, 1000),  // 2.5 s
        (CallState::Silence, 2400), // 6.0 s (enters DTX)
        // Wrap-up + rapid mute toggles
        (CallState::Muted, 400),   // 1.0 s
        (CallState::Speech, 400),  // 1.0 s (quick "yeah")
        (CallState::Muted, 800),   // 2.0 s
        (CallState::Silence, 1800), // 4.5 s
        (CallState::Speech, 1200), // 3.0 s
        (CallState::Silence, 1200), // 3.0 s
        (CallState::Speech, 800),  // 2.0 s
        (CallState::Muted, 600),   // 1.5 s
        (CallState::Silence, 1000), // 2.5 s
    ];

    let mut timeline = Vec::with_capacity(24_000);
    for &(state, len) in segments {
        for _ in 0..len {
            timeline.push(state);
        }
    }

    let speech = timeline.iter().filter(|&&s| s == CallState::Speech).count();
    let silence = timeline
        .iter()
        .filter(|&&s| s == CallState::Silence)
        .count();
    let muted = timeline.iter().filter(|&&s| s == CallState::Muted).count();
    assert_eq!(timeline.len(), 24_000, "60 s @ 2.5 ms = 24,000 subframes");
    assert_eq!(speech, 8_400, "35% active speech = 8,400 sf");
    assert_eq!(silence, 12_000, "50% listening silence = 12,000 sf");
    assert_eq!(muted, 3_600, "15% muted = 3,600 sf");
    timeline
}

struct DtxRunStats {
    baseline_pkts: usize,
    audio_pkts_sent: usize,
    heartbeat_pkts_sent: usize,
    total_pkts_sent: usize,
    clipped_speech_subframes: usize,
    dtx_entries: usize,
    instant_wakes: usize,
}

fn simulate_dtx(timeline: &[CallState], subframes_per_pkt: usize) -> DtxRunStats {
    let mut dtx = HwMicDtxState::new();
    let mut baseline_pkts = 0usize;
    let mut audio_pkts_sent = 0usize;
    let mut heartbeat_pkts_sent = 0usize;
    let mut clipped_speech_subframes = 0usize;
    let mut dtx_entries = 0usize;
    let mut instant_wakes = 0usize;

    let mut sf_idx = 0usize;
    while sf_idx < timeline.len() {
        let end = (sf_idx + subframes_per_pkt).min(timeline.len());
        let pkt = &timeline[sf_idx..end];
        let pkt_sf = pkt.len() as u32;
        let now_us = (sf_idx as u64) * 2_500;
        let now_ms = now_us / 1_000;

        let muted = pkt.iter().all(|&s| s == CallState::Muted);
        let has_speech = pkt.contains(&CallState::Speech);
        let packet_is_silent = !has_speech;

        baseline_pkts += 1;
        let was_in_dtx = dtx.in_dtx;
        let dec = dtx.step(muted, packet_is_silent, pkt_sf, now_ms);

        if !was_in_dtx && dtx.in_dtx {
            dtx_entries += 1;
        }
        if was_in_dtx && !dtx.in_dtx && has_speech {
            instant_wakes += 1;
        }

        if dec.dtx_active {
            if dec.send_heartbeat {
                heartbeat_pkts_sent += 1;
            }
            // Any speech subframe suppressed by DTX is clipped.
            clipped_speech_subframes += pkt.iter().filter(|&&s| s == CallState::Speech).count();
        } else {
            audio_pkts_sent += 1;
        }

        sf_idx = end;
    }

    DtxRunStats {
        baseline_pkts,
        audio_pkts_sent,
        heartbeat_pkts_sent,
        total_pkts_sent: audio_pkts_sent + heartbeat_pkts_sent,
        clipped_speech_subframes,
        dtx_entries,
        instant_wakes,
    }
}

#[test]
fn exp_n1_phone_mic_dtx_60s_voice_call() {
    let timeline = build_60s_call_timeline();
    let wifi = simulate_dtx(&timeline, 2); // 200 pps (5 ms / pkt)
    let usb = simulate_dtx(&timeline, 1); // 400 pps (2.5 ms / pkt)

    let wifi_saved_pct =
        100.0 * (1.0 - (wifi.total_pkts_sent as f64 / wifi.baseline_pkts as f64));
    let usb_saved_pct = 100.0 * (1.0 - (usb.total_pkts_sent as f64 / usb.baseline_pkts as f64));

    println!("\n=== N1: Phone Mic DTX (60 s call: 35% speech / 50% silence / 15% muted) ===");
    println!("| Transport | Baseline Pkts | Audio Pkts (DTX) | Heartbeats | Total Pkts (DTX) | Saved % | Clipped Speech sf | DTX Entries | Instant Wakes |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    println!(
        "| Wi-Fi (200 pps, 2 sf/pkt) | {} | {} | {} | {} | {:.1}% | {} | {} | {} |",
        wifi.baseline_pkts,
        wifi.audio_pkts_sent,
        wifi.heartbeat_pkts_sent,
        wifi.total_pkts_sent,
        wifi_saved_pct,
        wifi.clipped_speech_subframes,
        wifi.dtx_entries,
        wifi.instant_wakes
    );
    println!(
        "| USB (400 pps, 1 sf/pkt) | {} | {} | {} | {} | {:.1}% | {} | {} | {} |",
        usb.baseline_pkts,
        usb.audio_pkts_sent,
        usb.heartbeat_pkts_sent,
        usb.total_pkts_sent,
        usb_saved_pct,
        usb.clipped_speech_subframes,
        usb.dtx_entries,
        usb.instant_wakes
    );

    assert_eq!(wifi.baseline_pkts, 12_000);
    assert_eq!(usb.baseline_pkts, 24_000);
    assert_eq!(wifi.clipped_speech_subframes, 0, "Wi-Fi must clip 0 speech onsets");
    assert_eq!(usb.clipped_speech_subframes, 0, "USB must clip 0 speech onsets");
    assert!(wifi_saved_pct > 35.0, "expected substantial Wi-Fi DTX savings");
    assert!(usb_saved_pct > 35.0, "expected substantial USB DTX savings");
}

// ---------------------------------------------------------------------------
// N5: Rapid stop -> restart reconnects against current ReplayWindow
// ---------------------------------------------------------------------------
struct ReconnectRow {
    transport: &'static str,
    sf_per_pkt: u16,
    gap_ms: u64,
    pre_stop_max_seq: u16,
    dropped_before_n5: usize,
    outage_ms_before_n5: f64,
    dropped_with_n5: usize,
    idle_reset_triggered: bool,
}

fn simulate_reconnect(
    transport: &'static str,
    sf_per_pkt: u16,
    pre_stop_duration_s: u16,
    gap_ms: u64,
    restart_pkts: usize,
) -> ReconnectRow {
    let mut rw_before = MirrorReplayWindow::default();
    let total_pre_sf = pre_stop_duration_s * 400;
    let mut seq: u16 = 0;
    while seq < total_pre_sf {
        assert!(rw_before.check_and_record(seq));
        seq = seq.wrapping_add(sf_per_pkt);
    }
    let pre_stop_max_seq = rw_before.max_seq;

    // Idle standby resets ReplayWindow only after >= 1500 ms with no packets.
    let idle_reset_triggered = gap_ms >= IDLE_STANDBY_RESET_MS;
    if idle_reset_triggered {
        rw_before = MirrorReplayWindow::default();
    }

    // With N5 stream_epoch, any new epoch resets ReplayWindow regardless of gap.
    let mut rw_after = MirrorReplayWindow::default();

    let mut dropped_before = 0usize;
    let mut dropped_after = 0usize;
    for i in 0..restart_pkts {
        let new_seq = (i as u16).wrapping_mul(sf_per_pkt);
        if !rw_before.check_and_record(new_seq) {
            dropped_before += 1;
        }
        if !rw_after.check_and_record(new_seq) {
            dropped_after += 1;
        }
    }

    let pkt_ms = (sf_per_pkt as f64) * 2.5;
    ReconnectRow {
        transport,
        sf_per_pkt,
        gap_ms,
        pre_stop_max_seq,
        dropped_before_n5: dropped_before,
        outage_ms_before_n5: (dropped_before as f64) * pkt_ms,
        dropped_with_n5: dropped_after,
        idle_reset_triggered,
    }
}

#[test]
fn exp_n5_rapid_reconnect_replay_window() {
    // Sanity-check real host-engine public helper for VirtualMicForCalls routing.
    assert_eq!(PhoneRxRoutingMode::VirtualMicForCalls as u8, 0);
    assert_eq!(group_sync_pad_subframes(6, 6, 0), 0);

    let gaps = [50u64, 200, 800, 1600];
    let pre_stop_s = 5u16; // 5 s call before stop (max_seq ~ 1998/1999)
    let restart_pkts = 2100usize; // enough to observe full recovery past max_seq for both Wi-Fi & USB

    println!("\n=== N5: Rapid Stop->Restart Reconnect (5 s active, restart at seq=0) ===");
    println!("| Transport | Gap (ms) | Idle Reset? | Pre-Stop max_seq | Dropped (Before N5) | Outage (ms) | Dropped (With N5) |");
    println!("|---|---:|---|---:|---:|---:|---:|");

    for &(transport, sf_per_pkt) in &[("Wi-Fi 200 pps", 2u16), ("USB 400 pps", 1u16)] {
        for &gap_ms in &gaps {
            let row = simulate_reconnect(transport, sf_per_pkt, pre_stop_s, gap_ms, restart_pkts);
            println!(
                "| {} ({} sf/pkt) | {} | {} | {} | {} | {:.1} | {} |",
                row.transport,
                row.sf_per_pkt,
                row.gap_ms,
                if row.idle_reset_triggered { "Yes" } else { "No" },
                row.pre_stop_max_seq,
                row.dropped_before_n5,
                row.outage_ms_before_n5,
                row.dropped_with_n5
            );

            assert_eq!(row.dropped_with_n5, 0, "N5 epoch reset must drop 0 packets");
            if gap_ms >= IDLE_STANDBY_RESET_MS {
                assert_eq!(row.dropped_before_n5, 0);
            } else {
                // Both packets strictly older than max_seq - 63 AND packets in
                // [max_seq - 63, max_seq] whose bitmap bit is already set from
                // before the restart are rejected, dropping the entire pre-stop
                // sequence range (0..=max_seq).
                let expected = (row.pre_stop_max_seq as usize / row.sf_per_pkt as usize) + 1;
                assert_eq!(
                    row.dropped_before_n5, expected,
                    "exact drop count mismatch for {} gap={} ms",
                    row.transport, gap_ms
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// N4: PC speaker-bleed scenario with real MicRumbleAndNoiseGate + ducking
// ---------------------------------------------------------------------------
struct SidechainDucker {
    gain: f32,
    floor_gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl SidechainDucker {
    fn new(floor_db: f32, attack_ms: f32, release_ms: f32, sample_rate: f32) -> Self {
        let floor_gain = 10.0f32.powf(floor_db / 20.0);
        // 1-pole exponential coefficient reaching ~90% in the nominal ms window.
        let attack_coeff = (-core::f32::consts::LN_10 / (attack_ms * 0.001 * sample_rate)).exp();
        let release_coeff = (-core::f32::consts::LN_10 / (release_ms * 0.001 * sample_rate)).exp();
        Self {
            gain: 1.0,
            floor_gain,
            attack_coeff,
            release_coeff,
        }
    }

    fn process_subframe(
        &mut self,
        stereo: &mut [f32; SUBFRAME_STEREO_SAMPLES],
        far_end_active: bool,
        near_end_active: bool,
    ) {
        let target = if far_end_active && !near_end_active {
            self.floor_gain
        } else {
            1.0
        };
        for frame in stereo.as_chunks_mut::<2>().0 {
            let coeff = if target > self.gain {
                // Rising toward unity on near-end speech onset (fast wake / attack).
                self.attack_coeff
            } else {
                // Ducking down toward floor when far-end plays and near-end stops.
                self.release_coeff
            };
            self.gain = target + coeff * (self.gain - target);
            frame[0] *= self.gain;
            frame[1] *= self.gain;
        }
    }
}

fn db_to_lin(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

fn rms_dbfs(samples: &[f32]) -> f32 {
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len().max(1) as f64).sqrt();
    if rms <= 1e-12 {
        -120.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

/// Generate a deterministic speech-like harmonic subframe scaled to exact target RMS (dBFS).
fn gen_speech_subframe(sf_idx: usize, target_dbfs: f32, base_hz: f32) -> [f32; SUBFRAME_STEREO_SAMPLES] {
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let sr = 48_000.0f32;
    let start_frame = sf_idx * SUBFRAME_FRAMES;
    for i in 0..SUBFRAME_FRAMES {
        let t = (start_frame + i) as f32 / sr;
        let w = 2.0 * core::f32::consts::PI * base_hz * t;
        let s = 0.55 * w.sin() + 0.30 * (2.0 * w).sin() + 0.15 * (3.5 * w).sin();
        out[i * 2] = s;
        out[i * 2 + 1] = s;
    }
    let cur_rms_lin = {
        let sum_sq: f64 = out.iter().map(|&x| (x as f64) * (x as f64)).sum();
        (sum_sq / out.len() as f64).sqrt() as f32
    };
    let scale = db_to_lin(target_dbfs) / cur_rms_lin.max(1e-9);
    for x in &mut out {
        *x *= scale;
    }
    out
}

#[derive(Debug)]
struct BleedMetrics {
    label: &'static str,
    bleed_out_dbfs: f32,
    bleed_atten_db: f32,
    speech_out_dbfs: f32,
    speech_delta_db: f32,
    sir_gain_db: f32,
    attack_to_neg1db_ms: f32,
    release_to_pos1db_ms: f32,
}

fn measure_chain(label: &'static str, duck_floor_db: Option<f32>) -> BleedMetrics {
    let sr = 48_000.0f32;
    let attack_ms = 5.0f32;
    let release_ms = 5.0f32;

    // 1. Warmup on far-end bleed only (200 sf = 500 ms) so gate & duck reach steady state.
    let mut gate = MicRumbleAndNoiseGate::new();
    let mut ducker = duck_floor_db.map(|db| SidechainDucker::new(db, attack_ms, release_ms, sr));
    let mut bleed_samples = Vec::new();
    for i in 0..200 {
        let mut buf = gen_speech_subframe(i, -24.0, 220.0);
        if duck_floor_db.is_some() {
            gate.process_with_config(&mut buf, MicPickupMode::Auto, MIC_GATE_THRESHOLD_DEFAULT_DB, Some(0.05));
            if let Some(d) = ducker.as_mut() {
                d.process_subframe(&mut buf, true, false);
            }
        } else if label != "Raw Pickup" {
            gate.process_with_config(&mut buf, MicPickupMode::Auto, MIC_GATE_THRESHOLD_DEFAULT_DB, Some(0.05));
        }
        if i >= 120 {
            bleed_samples.extend_from_slice(&buf);
        }
    }
    let bleed_out_dbfs = rms_dbfs(&bleed_samples);

    // 2. Measure attack time on near-end speech onset (-14 dBFS) while far-end plays.
    let mut attack_sample: Option<usize> = None;
    let mut speech_samples = Vec::new();
    let unity_thresh = db_to_lin(-1.0);
    for i in 200..400 {
        let mut buf = gen_speech_subframe(i, -14.0, 170.0);
        if duck_floor_db.is_some() {
            gate.process_with_config(&mut buf, MicPickupMode::Auto, MIC_GATE_THRESHOLD_DEFAULT_DB, Some(0.95));
            if let Some(d) = ducker.as_mut() {
                for f in 0..SUBFRAME_FRAMES {
                    let mut one = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    one[0] = buf[f * 2];
                    one[1] = buf[f * 2 + 1];
                    let target = 1.0f32;
                    d.gain = target + d.attack_coeff * (d.gain - target);
                    buf[f * 2] *= d.gain;
                    buf[f * 2 + 1] *= d.gain;
                    if attack_sample.is_none() && d.gain >= unity_thresh {
                        attack_sample = Some((i - 200) * SUBFRAME_FRAMES + f);
                    }
                    let _ = one;
                }
            }
        } else if label != "Raw Pickup" {
            gate.process_with_config(&mut buf, MicPickupMode::Auto, MIC_GATE_THRESHOLD_DEFAULT_DB, Some(0.95));
        }
        if i >= 320 {
            speech_samples.extend_from_slice(&buf);
        }
    }
    let speech_out_dbfs = rms_dbfs(&speech_samples);

    // 3. Measure release time back to within +1 dB of duck floor after near-end stops.
    let mut release_sample: Option<usize> = None;
    if let (Some(floor_db), Some(d)) = (duck_floor_db, ducker.as_mut()) {
        let floor_thresh = db_to_lin(floor_db + 1.0);
        for i in 400..460 {
            for f in 0..SUBFRAME_FRAMES {
                let target = d.floor_gain;
                d.gain = target + d.release_coeff * (d.gain - target);
                if release_sample.is_none() && d.gain <= floor_thresh {
                    release_sample = Some((i - 400) * SUBFRAME_FRAMES + f);
                }
            }
        }
    }

    let attack_to_neg1db_ms = attack_sample
        .map(|s| (s as f32) * 1000.0 / sr)
        .unwrap_or(0.0);
    let release_to_pos1db_ms = release_sample
        .map(|s| (s as f32) * 1000.0 / sr)
        .unwrap_or(0.0);

    let bleed_atten_db = -24.0 - bleed_out_dbfs;
    let speech_delta_db = speech_out_dbfs - (-14.0);
    let sir_gain_db = (speech_out_dbfs - bleed_out_dbfs) - ((-14.0) - (-24.0));

    assert!(bleed_out_dbfs.is_finite());
    assert!(speech_out_dbfs.is_finite());

    BleedMetrics {
        label,
        bleed_out_dbfs,
        bleed_atten_db,
        speech_out_dbfs,
        speech_delta_db,
        sir_gain_db,
        attack_to_neg1db_ms,
        release_to_pos1db_ms,
    }
}

#[test]
fn exp_n4_pc_speaker_bleed_ducking() {
    let chains = [
        measure_chain("Raw Pickup", None),
        measure_chain("MicRumbleAndNoiseGate (Auto)", None),
        measure_chain("Gate + Sidechain Duck (-12 dB)", Some(-12.0)),
        measure_chain("Gate + Sidechain Duck (-15 dB)", Some(-15.0)),
        measure_chain("Gate + Sidechain Duck (-18 dB)", Some(-18.0)),
    ];

    println!("\n=== N4: PC Speaker Bleed (-24 dBFS bleed vs -14 dBFS near-end speech) ===");
    println!("| Chain | Bleed Out (dBFS) | Bleed Atten (dB) | Speech Out (dBFS) | Speech Delta (dB) | SIR Gain (dB) | Attack->-1 dB (ms) | Release->+1 dB (ms) |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for m in &chains {
        println!(
            "| {} | {:.2} | {:.2} | {:.2} | {:+.2} | {:+.2} | {:.2} | {:.2} |",
            m.label,
            m.bleed_out_dbfs,
            m.bleed_atten_db,
            m.speech_out_dbfs,
            m.speech_delta_db,
            m.sir_gain_db,
            m.attack_to_neg1db_ms,
            m.release_to_pos1db_ms
        );
    }

    // Current gate alone cannot suppress -24 dBFS bleed (it sits well above -38 dBFS ceiling).
    assert!(chains[1].bleed_atten_db < 1.0, "gate alone leaves -24 dBFS bleed nearly untouched");

    // Sidechain ducking (-12, -15, -18 dB) must achieve target attenuation and <10 ms attack.
    let gate_sir = chains[1].sir_gain_db;
    for m in &chains[2..] {
        assert!(
            m.bleed_atten_db >= 11.5,
            "{} must attenuate bleed >= 11.5 dB, got {:.2}",
            m.label,
            m.bleed_atten_db
        );
        assert!(
            m.attack_to_neg1db_ms < 10.0,
            "{} attack must be < 10 ms, got {:.2}",
            m.label,
            m.attack_to_neg1db_ms
        );
        assert!(
            m.release_to_pos1db_ms < 10.0,
            "{} release must be < 10 ms, got {:.2}",
            m.label,
            m.release_to_pos1db_ms
        );
        assert!(
            (m.sir_gain_db - gate_sir) >= 11.5,
            "{} must improve bleed-to-speech SIR over Gate (Auto) >= 11.5 dB, got {:.2}",
            m.label,
            m.sir_gain_db - gate_sir
        );
    }
}

#[test]
fn test_quiet_android_hal_speech_in_noise_rnnoise_and_input_boost() {
    use audioshare_host_engine::virtual_mic::{
        soft_limit_pre_rnnoise_in_place, MicInputGainSmoother, PhoneMicVoiceProcessor,
    };
    use audioshare_protocol::dsp::TruePeakLimiter;

    #[derive(Clone, Copy)]
    struct QuietHalMetrics {
        speech_rms_dbfs: f64,
        pause_rms_dbfs: f64,
        contrast_db: f64,
        peak: f32,
        mean_speech_vad: f32,
    }

    let to_dbfs = |rms: f64| -> f64 { 20.0 * rms.max(1e-9).log10() };

    let run_scenario = |input_scale_db: f32, boost_db: i8, rnnoise_on: bool| -> QuietHalMetrics {
        let mut gate = MicRumbleAndNoiseGate::new();
        let mut vp = PhoneMicVoiceProcessor::new();
        let mut gain_smoother = MicInputGainSmoother::new();
        let mut limiter = TruePeakLimiter::new(6.0);

        let sr = 48_000usize;
        let total_frames = sr * 2; // 2.0 s: alternating speech bursts and pauses
        let scale = 10.0f32.powf(input_scale_db / 20.0);
        let noise_amp = 10.0f32.powf(-62.0 / 20.0);
        let mut rng: u32 = 0x51A7_1234;
        let mut next_noise = || -> f32 {
            // Deterministic LCG uniform noise scaled to roughly match broadband room hiss.
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let u = ((rng >> 8) as f32) / ((1u32 << 24) as f32) * 2.0 - 1.0;
            u * noise_amp * 1.73
        };

        let mut speech_sum_sq = 0.0f64;
        let mut speech_count = 0usize;
        let mut pause_sum_sq = 0.0f64;
        let mut pause_count = 0usize;
        let mut peak = 0.0f32;
        let mut vad_sum = 0.0f64;
        let mut vad_count = 0usize;

        let mut phase = 0.0f32;
        let mut frame_idx = 0usize;
        while frame_idx < total_frames {
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            let t_sec = frame_idx as f32 / sr as f32;
            // Warm up for first 0.25 s with speech burst, then alternate:
            // speech [0.40..0.90], pause [1.00..1.35], speech [1.40..1.90]
            let in_speech_burst =
                t_sec < 0.25 || (0.40..0.90).contains(&t_sec) || (1.40..1.90).contains(&t_sec);
            let measure_speech = (0.48..0.88).contains(&t_sec) || (1.48..1.88).contains(&t_sec);
            let measure_pause = (1.05..1.33).contains(&t_sec);

            for i in 0..SUBFRAME_FRAMES {
                let t = (frame_idx + i) as f32 / sr as f32;
                let speech = if in_speech_burst {
                    let env = 0.65 + 0.35 * (2.0 * std::f32::consts::PI * 4.5 * t).sin();
                    let f0 = 155.0 + 25.0 * (2.0 * std::f32::consts::PI * 1.8 * t).sin();
                    phase += 2.0 * std::f32::consts::PI * f0 / sr as f32;
                    let voiced = 0.50 * phase.sin()
                        + 0.24 * (phase * 2.0).sin()
                        + 0.14 * (phase * 3.0).sin()
                        + 0.08 * (phase * 5.0).sin()
                        + 0.04 * (phase * 7.0).sin();
                    // Base speech peak around -16 dBFS before HAL attenuation.
                    0.16 * scale * env * voiced
                } else {
                    0.0
                };
                let s = speech + next_noise();
                buf[i * 2] = s;
                buf[i * 2 + 1] = s;
            }

            if rnnoise_on {
                gate.process_highpass_only(&mut buf);
                let boost_active = boost_db > 0 || gain_smoother.current_gain() > 1.0 + 1e-6;
                gain_smoother.apply_in_place(&mut buf, boost_db);
                if boost_active {
                    soft_limit_pre_rnnoise_in_place(&mut buf);
                }
                vp.process_stereo_in_place(&mut buf, true, false, false);
                let vad = vp.last_vad_prob();
                gate.process_gate_and_agc(
                    &mut buf,
                    MicPickupMode::Auto,
                    MIC_GATE_THRESHOLD_DEFAULT_DB,
                    Some(vad),
                );
                if measure_speech {
                    vad_sum += vad as f64;
                    vad_count += 1;
                }
            } else {
                if boost_db > 0 || gain_smoother.current_gain() > 1.0 + 1e-6 {
                    gate.process_highpass_only(&mut buf);
                    gain_smoother.apply_in_place(&mut buf, boost_db);
                    gate.process_gate_and_agc(
                        &mut buf,
                        MicPickupMode::Auto,
                        MIC_GATE_THRESHOLD_DEFAULT_DB,
                        None,
                    );
                } else {
                    gate.process_with_config(
                        &mut buf,
                        MicPickupMode::Auto,
                        MIC_GATE_THRESHOLD_DEFAULT_DB,
                        None,
                    );
                }
                vp.process_stereo_in_place(&mut buf, false, false, false);
            }
            limiter.process_in_place(&mut buf);

            for &s in &buf {
                if s.abs() > peak {
                    peak = s.abs();
                }
                if measure_speech {
                    speech_sum_sq += (s as f64) * (s as f64);
                    speech_count += 1;
                } else if measure_pause {
                    pause_sum_sq += (s as f64) * (s as f64);
                    pause_count += 1;
                }
            }
            frame_idx += SUBFRAME_FRAMES;
        }

        let speech_rms = (speech_sum_sq / speech_count.max(1) as f64).sqrt();
        let pause_rms = (pause_sum_sq / pause_count.max(1) as f64).sqrt();
        let speech_rms_dbfs = to_dbfs(speech_rms);
        let pause_rms_dbfs = to_dbfs(pause_rms);
        QuietHalMetrics {
            speech_rms_dbfs,
            pause_rms_dbfs,
            contrast_db: speech_rms_dbfs - pause_rms_dbfs,
            peak,
            mean_speech_vad: if vad_count > 0 {
                (vad_sum / vad_count as f64) as f32
            } else {
                0.0
            },
        }
    };

    let q_off_0 = run_scenario(-24.0, 0, false);
    let q_off_18 = run_scenario(-24.0, 18, false);
    let q_off_24 = run_scenario(-24.0, 24, false);
    let q_on_0 = run_scenario(-24.0, 0, true);
    let q_on_18 = run_scenario(-24.0, 18, true);
    let q_on_24 = run_scenario(-24.0, 24, true);
    let normal_0_on = run_scenario(4.0, 0, true);

    println!("\n=== Quiet Android HAL (-24 dB, ~-40 dBFS peaks over -62 dBFS noise) ===");
    println!("| Case | RNNoise | Boost | Speech RMS (dBFS) | Pause RMS (dBFS) | Contrast (dB) | Peak | Mean Speech VAD |");
    println!("|---|---|---:|---:|---:|---:|---:|---:|");
    for (name, rnn, boost, m) in [
        ("Quiet HAL", "OFF", 0, q_off_0),
        ("Quiet HAL", "OFF", 18, q_off_18),
        ("Quiet HAL", "OFF", 24, q_off_24),
        ("Quiet HAL", "ON", 0, q_on_0),
        ("Quiet HAL", "ON", 18, q_on_18),
        ("Quiet HAL", "ON", 24, q_on_24),
        ("Normal -12dBFS", "ON", 0, normal_0_on),
    ] {
        println!(
            "| {} | {} | +{} dB | {:.2} | {:.2} | {:.2} | {:.4} | {:.3} |",
            name, rnn, boost, m.speech_rms_dbfs, m.pause_rms_dbfs, m.contrast_db, m.peak, m.mean_speech_vad
        );
    }

    // Boosted speech RMS must reach healthy call/OBS level (>= -22 dBFS) and improve >= +12 dB over 0 dB.
    assert!(
        q_off_18.speech_rms_dbfs >= -22.0 && (q_off_18.speech_rms_dbfs - q_off_0.speech_rms_dbfs) >= 12.0,
        "RNNoise OFF +18 dB must lift quiet speech >= -22 dBFS and >= +12 dB over 0 dB (got {:.2} vs {:.2})",
        q_off_18.speech_rms_dbfs, q_off_0.speech_rms_dbfs
    );
    assert!(
        q_on_18.speech_rms_dbfs >= -22.0 && (q_on_18.speech_rms_dbfs - q_on_0.speech_rms_dbfs) >= 12.0,
        "RNNoise ON +18 dB must lift quiet speech >= -22 dBFS and >= +12 dB over 0 dB (got {:.2} vs {:.2})",
        q_on_18.speech_rms_dbfs, q_on_0.speech_rms_dbfs
    );
    assert!(
        q_on_24.speech_rms_dbfs >= -22.0 && q_on_24.contrast_db >= 12.0,
        "RNNoise ON +24 dB must keep healthy RMS and >= 12 dB contrast (got rms={:.2}, contrast={:.2})",
        q_on_24.speech_rms_dbfs, q_on_24.contrast_db
    );
    assert!(
        q_on_18.contrast_db >= 12.0,
        "RNNoise ON +18 dB must preserve >= 12 dB speech-to-pause contrast (got {:.2})",
        q_on_18.contrast_db
    );
    assert!(
        normal_0_on.peak <= 0.99,
        "Normal phone at 0 dB boost must remain unclipped (peak={:.4})",
        normal_0_on.peak
    );
}
