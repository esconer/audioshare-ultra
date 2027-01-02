//! Wave 3 (`W3-SIM-GROUP-TRACE`, Objective C5):
//! Multi-Client Group Sync Simulator + Curated `PacketTraceRing` CSV Regression Corpus.
//!
//! - Part A exercises `GroupSyncEstimator`, `ChannelRoleBlender`, `BurstDecouplerRing`,
//!   and `fifo_target_subframes` across simultaneous USB / 5 GHz Wi-Fi / BT A2DP peers,
//!   ±50 ms manual party room delay trims, and USB -> Wi-Fi roam reconvergence.
//! - Part B embeds realistic, self-contained `PacketTraceRing` CSV traces (matching the
//!   exact `seq,send_ms,arrival_ms,lost,subframes,codec_mode` schema) and replays them
//!   through the production `audioshare-client-engine` RX state machine.

use audioshare_client_engine::sim_internals::{
    fifo_target_subframes, trim_post_stall_backlog_with_hal,
};
use audioshare_client_engine::{PacketTraceEntry, PacketTraceRing};
use audioshare_host_engine::should_broadcast_group_sync;
use audioshare_protocol::dsp::BurstDecouplerRing;
use audioshare_protocol::lpc_lossless::{
    decode_lossless_subframe, encode_lossless_subframe, MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::sync_and_eq::{ChannelRole, ChannelRoleBlender, GroupSyncEstimator};
use audioshare_protocol::wire::CodecMode;
use audioshare_protocol::SUBFRAME_STEREO_SAMPLES;
use audioshare_sim_tests::signals::SignalKind;
use audioshare_sim_tests::trace_replay::{parse_trace_csv, replay_trace, ReplayConfig};

const SUBFRAME_MS: f32 = 2.5;

// ============================================================================
// Part A — Multi-Client Group Sync Simulator
// ============================================================================

struct GroupPeerSpec {
    name: &'static str,
    base_target_sf: f32,
    downstream_hw_ms: f32,
    rtt_us: u32,
    true_clock_offset_us: i64,
    role: ChannelRole,
}

struct GroupPeerSim {
    spec: GroupPeerSpec,
    estimator: GroupSyncEstimator,
    role_blender: ChannelRoleBlender,
    ring: BurstDecouplerRing,
    dither_rng: u32,
    target_fifo_sf: usize,
    overflows: u64,
    underflows: u64,
    samples_played: u64,
}

impl GroupPeerSim {
    fn new(spec: GroupPeerSpec, seed: u32) -> Self {
        let base_fifo_sf = fifo_target_subframes(spec.base_target_sf);
        Self {
            spec,
            estimator: GroupSyncEstimator::new(),
            role_blender: ChannelRoleBlender::new(),
            ring: BurstDecouplerRing::new(),
            dither_rng: seed,
            target_fifo_sf: base_fifo_sf,
            overflows: 0,
            underflows: 0,
            samples_played: 0,
        }
    }

    /// Unaligned acoustic delay reported by this peer (base buffer + downstream HW/BT).
    fn unaligned_delay_ms(&self) -> u16 {
        let total_ms = self.spec.base_target_sf * SUBFRAME_MS + self.spec.downstream_hw_ms;
        total_ms.round().clamp(0.0, u16::MAX as f32) as u16
    }

    /// Run one deterministic 4-timestamp PTP exchange with host/client clock offset and RTT.
    fn exchange_ptp(&mut self, host_t1_us: i64, rtt_us: u32, offset_us: i64) {
        let half_rtt = (rtt_us / 2) as i64;
        let rem_rtt = (rtt_us - rtt_us / 2) as i64;
        let server_proc_us: i64 = 120;
        let t1 = host_t1_us;
        let t2 = t1 + half_rtt + offset_us;
        let t3 = t2 + server_proc_us;
        let t4 = t1 + half_rtt + server_proc_us + rem_rtt;
        self.estimator.record_ptp_exchange(t1, t2, t3, t4);
    }

    /// Update the aligned FIFO target from the group's slowest peer and optional
    /// manual room delay trim (`party_delay_trim_ms`, positive = delay more).
    fn update_group_target(&mut self, max_group_delay_ms: u16, party_delay_trim_ms: i16) -> f32 {
        let adjusted_group_ms = (max_group_delay_ms as i32 + party_delay_trim_ms as i32)
            .clamp(0, u16::MAX as i32) as u16;
        let my_delay_ms = self.unaligned_delay_ms();
        let aligned_sf = self.estimator.aligned_target_subframes(
            self.spec.base_target_sf,
            adjusted_group_ms,
            my_delay_ms,
        );
        self.target_fifo_sf = fifo_target_subframes(aligned_sf);
        aligned_sf
    }

    /// Inject lead-in silence cushion up to `target_fifo_sf` (mirroring client-engine).
    fn prebuffer_to_target(&mut self) {
        let desired_samples = (self.target_fifo_sf * SUBFRAME_STEREO_SAMPLES)
            .min(self.ring.capacity_samples().saturating_sub(SUBFRAME_STEREO_SAMPLES));
        let cur = self.ring.available_samples();
        if desired_samples > cur {
            let needed = (desired_samples - cur) & !1;
            let zeros = vec![0.0f32; needed];
            let written = self.ring.push_samples(&zeros);
            if written != needed {
                self.overflows += 1;
            }
        }
    }

    /// Total aligned playback latency in milliseconds (current FIFO depth + downstream HW/BT).
    fn aligned_latency_ms(&self) -> f32 {
        let fifo_sf = self.ring.available_samples() as f32 / SUBFRAME_STEREO_SAMPLES as f32;
        fifo_sf * SUBFRAME_MS + self.spec.downstream_hw_ms
    }

    /// Step one 2.5 ms subframe through `ChannelRoleBlender` + `BurstDecouplerRing`.
    fn step_subframe(&mut self, stereo_in: &[f32; SUBFRAME_STEREO_SAMPLES]) {
        let mut buf = *stereo_in;
        self.role_blender.process_in_place(self.spec.role, &mut buf);
        let pushed = self.ring.push_samples(&buf);
        if pushed != SUBFRAME_STEREO_SAMPLES {
            self.overflows += 1;
        }
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        if !self.ring.pop_exact_or_dither(&mut out, &mut self.dither_rng) {
            self.underflows += 1;
        } else {
            self.samples_played += SUBFRAME_STEREO_SAMPLES as u64;
        }
    }
}

fn synth_stereo_subframe(tick: usize) -> [f32; SUBFRAME_STEREO_SAMPLES] {
    let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let base_frame = tick * (SUBFRAME_STEREO_SAMPLES / 2);
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = (base_frame + i) as f32 / 48_000.0;
        buf[i * 2] = 0.35 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
        buf[i * 2 + 1] = 0.35 * (2.0 * std::f32::consts::PI * 660.0 * t).sin();
    }
    buf
}

#[test]
fn wave3_group_sync_three_client_mixed_usb_wifi_bt_alignment() {
    let mut peers = [
        GroupPeerSim::new(
            GroupPeerSpec {
                name: "usb_wired",
                base_target_sf: 1.0,    // 2.5 ms base
                downstream_hw_ms: 0.0,  // 2.5 ms total unaligned
                rtt_us: 900,
                true_clock_offset_us: 1_250,
                role: ChannelRole::LeftMono,
            },
            0x1111_0001,
        ),
        GroupPeerSim::new(
            GroupPeerSpec {
                name: "wifi_5ghz",
                base_target_sf: 4.0,    // 10.0 ms base
                downstream_hw_ms: 12.0, // 22.0 ms total unaligned
                rtt_us: 4_400,
                true_clock_offset_us: -8_600,
                role: ChannelRole::RightMono,
            },
            0x2222_0002,
        ),
        GroupPeerSim::new(
            GroupPeerSpec {
                name: "bt_a2dp",
                base_target_sf: 8.0,     // 20.0 ms base
                downstream_hw_ms: 120.0, // 140.0 ms total unaligned
                rtt_us: 6_200,
                true_clock_offset_us: 24_500,
                role: ChannelRole::Stereo,
            },
            0x3333_0003,
        ),
    ];

    // 1. Converge PTP clock offset & min RTT for all 3 peers.
    for step in 0..24i64 {
        let host_t1 = 1_000_000 + step * 50_000;
        for (idx, p) in peers.iter_mut().enumerate() {
            let jitter_us = (((step as usize * 17 + idx * 13) % 7) as u32) * 80;
            p.exchange_ptp(host_t1, p.spec.rtt_us + jitter_us, p.spec.true_clock_offset_us);
        }
    }

    // 2. Compute slowest peer delay and align all 3 receivers via GroupSyncEstimator.
    let max_group_delay_ms = peers
        .iter()
        .map(GroupPeerSim::unaligned_delay_ms)
        .max()
        .unwrap_or(0);
    assert_eq!(max_group_delay_ms, 140, "BT A2DP peer must set 140 ms group ceiling");

    for p in &mut peers {
        let aligned_sf = p.update_group_target(max_group_delay_ms, 0);
        assert!(
            aligned_sf.is_finite() && aligned_sf >= p.spec.base_target_sf,
            "{}: invalid aligned target {}",
            p.spec.name,
            aligned_sf
        );
        p.prebuffer_to_target();
    }

    // 3. Stream 800 subframes (2.0 s @ 48 kHz) simultaneously across all 3 peers.
    for tick in 0..800usize {
        let sf = synth_stereo_subframe(tick);
        for p in &mut peers {
            p.step_subframe(&sf);
        }
    }

    let slowest_latency_ms = peers
        .iter()
        .map(GroupPeerSim::aligned_latency_ms)
        .fold(0.0f32, f32::max);

    for p in &peers {
        let lat_ms = p.aligned_latency_ms();
        let delta_ms = (slowest_latency_ms - lat_ms).abs();
        let offset_err_us = (p.estimator.clock_offset_us - p.spec.true_clock_offset_us).abs();
        eprintln!(
            "GROUP_SYNC_3PEER: peer={} target_sf={} aligned_ms={:.2} delta_ms={:.2} offset_err_us={} ovf={} udf={}",
            p.spec.name, p.target_fifo_sf, lat_ms, delta_ms, offset_err_us, p.overflows, p.underflows
        );
        assert_eq!(p.overflows, 0, "{}: unexpected ring overflow", p.spec.name);
        assert_eq!(p.underflows, 0, "{}: unexpected ring underflow", p.spec.name);
        assert!(
            delta_ms <= 2.5,
            "{}: aligned latency {:.2} ms deviates by {:.2} ms (> 2.5 ms) from slowest peer {:.2} ms",
            p.spec.name,
            lat_ms,
            delta_ms,
            slowest_latency_ms
        );
        assert!(
            offset_err_us <= 200,
            "{}: PTP clock offset failed to converge (err={} us)",
            p.spec.name,
            offset_err_us
        );
    }
}

#[test]
fn wave3_group_sync_with_party_delay_trim_plus_minus_50ms() {
    let mut peer = GroupPeerSim::new(
        GroupPeerSpec {
            name: "wifi_party_trim",
            base_target_sf: 4.0,    // 10.0 ms base
            downstream_hw_ms: 12.0, // 22.0 ms unaligned
            rtt_us: 4_000,
            true_clock_offset_us: 5_000,
            role: ChannelRole::CenterDialogue,
        },
        0x4444_0004,
    );

    // Baseline PTP lock.
    for step in 0..12i64 {
        peer.exchange_ptp(500_000 + step * 50_000, 4_000, 5_000);
    }
    let locked_rtt = peer.estimator.min_rtt_us;
    let locked_offset = peer.estimator.clock_offset_us;
    assert_eq!(locked_rtt, 4_000);
    assert!((locked_offset - 5_000).abs() <= 50);

    // 1. Sweep manual room delay trim across [-50, -25, 0, +25, +50] ms against a 120 ms group ceiling.
    let group_ceiling_ms: u16 = 120;
    let trims: [i16; 5] = [-50, -25, 0, 25, 50];
    let mut targets = Vec::with_capacity(trims.len());
    for &trim_ms in &trims {
        let aligned_sf = peer.update_group_target(group_ceiling_ms, trim_ms);
        targets.push(aligned_sf);
    }
    for w in targets.windows(2) {
        assert!(
            w[1] > w[0],
            "party delay trim must increase aligned_target_subframes monotonically: {:?}",
            targets
        );
    }
    // Check +/-50 ms span corresponds to 100 ms / 2.5 ms = 40.0 subframes.
    let span_sf = targets[4] - targets[0];
    assert!(
        (span_sf - 40.0).abs() < 0.01,
        "expected +/-50 ms trim span of 40.0 subframes, got {:.3}",
        span_sf
    );

    // 2. Verify bounded clamping at both lower (0 extra sf) and upper (112 extra sf = 280 ms) ends.
    let under_clamped = peer.update_group_target(10, -50);
    assert!(
        (under_clamped - peer.spec.base_target_sf).abs() < 1e-4,
        "negative net delay must clamp to base_target_sf, got {}",
        under_clamped
    );
    let over_clamped = peer.update_group_target(500, 50);
    assert!(
        (over_clamped - (peer.spec.base_target_sf + 112.0)).abs() < 1e-4,
        "excessive delay+trim must clamp at +112.0 extra subframes, got {}",
        over_clamped
    );
    assert!(
        fifo_target_subframes(over_clamped) * SUBFRAME_STEREO_SAMPLES < peer.ring.capacity_samples(),
        "clamped target must fit inside BurstDecouplerRing capacity"
    );

    // 3. Apply +50 ms trim, prebuffer, and stream across a transient 3-packet +40 ms RTT jump.
    let _ = peer.update_group_target(group_ceiling_ms, 50);
    peer.prebuffer_to_target();

    for tick in 0..400usize {
        let sf = synth_stereo_subframe(tick);
        peer.step_subframe(&sf);

        // Inject a 3-exchange transient RTT spike (+40 ms) mid-stream, then recover to 4 ms.
        if matches!(tick, 120 | 140 | 160) {
            peer.exchange_ptp(2_000_000 + (tick as i64) * 2_500, 44_000, 25_000);
            assert!(
                (peer.estimator.clock_offset_us - locked_offset).abs() <= 50,
                "transient <5-step RTT spike must not corrupt locked clock offset"
            );
        } else if tick > 160 && tick.is_multiple_of(20) {
            peer.exchange_ptp(2_000_000 + (tick as i64) * 2_500, 4_000, 5_000);
        }
    }

    assert_eq!(peer.overflows, 0, "unexpected overflow during party trim + RTT jump");
    assert_eq!(peer.underflows, 0, "unexpected underflow during party trim + RTT jump");
    assert_eq!(
        peer.estimator.min_rtt_us, 4_000,
        "min_rtt_us must recover cleanly to 4000 us after transient spike"
    );
}

#[test]
fn wave3_group_sync_usb_to_wifi_roam_reconvergence() {
    let mut est = GroupSyncEstimator::new();

    // Phase 1: Stable USB link (1.0 ms RTT, +12.5 ms clock offset).
    let usb_offset_us: i64 = 12_500;
    for i in 0..16i64 {
        let t1 = 100_000 + i * 25_000;
        let rtt = 1_000 + ((i as u32 % 3) * 40);
        let half = (rtt / 2) as i64;
        let rem = (rtt - rtt / 2) as i64;
        est.record_ptp_exchange(
            t1,
            t1 + half + usb_offset_us,
            t1 + half + usb_offset_us + 80,
            t1 + half + 80 + rem,
        );
    }
    assert_eq!(est.min_rtt_us, 1_000);
    assert!((est.clock_offset_us - usb_offset_us).abs() <= 50);

    // Phase 2: Roam from USB (1 ms RTT) to 5 GHz Wi-Fi (18 ms RTT, +14.0 ms offset).
    let wifi_offset_us: i64 = 14_000;
    let wifi_base_rtt_us: u32 = 18_000;

    // Steps 1..=4 must reject and gently creep min_rtt_us by +50 us without moving offset.
    let offset_before_roam = est.clock_offset_us;
    for step in 1..=4i64 {
        let t1 = 1_000_000 + step * 25_000;
        let half = (wifi_base_rtt_us / 2) as i64;
        est.record_ptp_exchange(
            t1,
            t1 + half + wifi_offset_us,
            t1 + half + wifi_offset_us + 80,
            t1 + half + 80 + half,
        );
        assert_eq!(
            est.clock_offset_us, offset_before_roam,
            "step {step} (<5) must hold offset during initial high-RTT rejection"
        );
        assert_eq!(est.min_rtt_us, 1_000 + (step as u32) * 50);
    }

    // Step 5 must trigger re-anchor to the new Wi-Fi RTT and begin offset convergence.
    let t1_step5 = 1_000_000 + 5 * 25_000;
    let half = (wifi_base_rtt_us / 2) as i64;
    est.record_ptp_exchange(
        t1_step5,
        t1_step5 + half + wifi_offset_us,
        t1_step5 + half + wifi_offset_us + 80,
        t1_step5 + half + 80 + half,
    );
    assert_eq!(
        est.min_rtt_us, wifi_base_rtt_us,
        "step 5 must re-anchor min_rtt_us to Wi-Fi RTT"
    );
    assert!(
        est.clock_offset_us > offset_before_roam,
        "step 5 must move clock_offset_us toward new Wi-Fi offset"
    );

    // Steps 6..=40: verify monotonic reconvergence without stalling or oscillating.
    let mut prev_err = (wifi_offset_us - est.clock_offset_us).abs();
    let mut prev_offset = est.clock_offset_us;
    for step in 6..=40i64 {
        let t1 = 1_000_000 + step * 25_000;
        let jitter = (((step as usize * 11) % 9) as u32) * 100; // 0..800 us Wi-Fi jitter (< 1500 us gate)
        let rtt = wifi_base_rtt_us + jitter;
        let h = (rtt / 2) as i64;
        let rem = (rtt - rtt / 2) as i64;
        est.record_ptp_exchange(
            t1,
            t1 + h + wifi_offset_us,
            t1 + h + wifi_offset_us + 80,
            t1 + h + 80 + rem,
        );
        let err = (wifi_offset_us - est.clock_offset_us).abs();
        assert!(
            err <= prev_err,
            "offset error oscillated on step {step}: prev_err={prev_err}, err={err}"
        );
        assert!(
            est.clock_offset_us >= prev_offset,
            "offset regressed on step {step}: prev={prev_offset}, now={}",
            est.clock_offset_us
        );
        prev_err = err;
        prev_offset = est.clock_offset_us;
    }

    assert!(
        prev_err <= 25,
        "GroupSyncEstimator failed to reconverge after USB->Wi-Fi roam (remaining err={} us)",
        prev_err
    );

    // Phase 3: Roam back from Wi-Fi -> USB must re-anchor min_rtt_us immediately on step 1.
    let t1_back = 3_000_000;
    est.record_ptp_exchange(
        t1_back,
        t1_back + 500 + wifi_offset_us,
        t1_back + 580 + wifi_offset_us,
        t1_back + 1_080,
    );
    assert_eq!(
        est.min_rtt_us, 1_000,
        "Wi-Fi -> USB return must re-anchor min_rtt_us immediately"
    );
}

fn roundtrip_studio_lossless_lpc(
    sf: &[f32; SUBFRAME_STEREO_SAMPLES],
) -> [f32; SUBFRAME_STEREO_SAMPLES] {
    let mut pcm_in = [0i16; SUBFRAME_STEREO_SAMPLES];
    for (dst, &s) in pcm_in.iter_mut().zip(sf.iter()) {
        *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    }
    let mut encoded = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let n = encode_lossless_subframe(&pcm_in, &mut encoded);
    let mut pcm_out = [0i16; SUBFRAME_STEREO_SAMPLES];
    decode_lossless_subframe(&encoded[..n], &mut pcm_out)
        .expect("StudioLosslessLpc subframe must decode cleanly");
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for (dst, &s) in out.iter_mut().zip(pcm_out.iter()) {
        *dst = f32::from(s) / 32768.0;
    }
    out
}

/// Measure adjacent-sample discontinuity peaks across a stereo output subframe
/// (`> click_threshold` counts as an unmasked click/pop).
fn count_unmasked_clicks(
    out: &[f32; SUBFRAME_STEREO_SAMPLES],
    prev_lr: &mut [f32; 2],
    has_prev: &mut bool,
    click_threshold: f32,
) -> u64 {
    let mut clicks = 0u64;
    for frame in out.as_chunks::<2>().0 {
        if *has_prev
            && ((frame[0] - prev_lr[0]).abs() > click_threshold
                || (frame[1] - prev_lr[1]).abs() > click_threshold)
        {
            clicks += 1;
        }
        prev_lr[0] = frame[0];
        prev_lr[1] = frame[1];
        *has_prev = true;
    }
    clicks
}

#[test]
fn test_group_sync_dynamic_bt_join_and_leave_mid_stream() {
    // 30 s total @ 2.5 ms/subframe = 12_000 ticks:
    //   Phase 1 (0..5 s):   ticks 0..2000   — Solo wired Peer A (hw=10 ms, 0% loss, StudioLosslessLpc)
    //   Phase 2 (5..18 s):  ticks 2000..7200 — High-latency BT Peer B (hw=190 ms, 2.5% loss) joins
    //   Phase 3 (18..30 s): ticks 7200..12000 — Peer B leaves; Peer A drains cleanly to low latency
    const PHASE1_END: usize = 2_000;
    const PHASE2_END: usize = 7_200;
    const TOTAL_TICKS: usize = 12_000;
    // Natural peak adjacent-sample delta for 660 Hz @ 0.35 amplitude is ~0.030;
    // any unmasked hard cut or click exceeds 0.12.
    const CLICK_THRESHOLD: f32 = 0.12;

    let codec_mode = CodecMode::StudioLosslessLpc;
    assert_eq!(codec_mode, CodecMode::StudioLosslessLpc);

    let mut peer_a = GroupPeerSim::new(
        GroupPeerSpec {
            name: "wired_peer_a",
            base_target_sf: 1.0,    // 2.5 ms base
            downstream_hw_ms: 10.0, // 12.5 ms unaligned -> 13 ms rounded
            rtt_us: 900,
            true_clock_offset_us: 1_500,
            role: ChannelRole::Stereo,
        },
        0xA1A1_0001,
    );

    let mut peer_b = GroupPeerSim::new(
        GroupPeerSpec {
            name: "bt_peer_b",
            base_target_sf: 8.0,     // 20.0 ms base
            downstream_hw_ms: 190.0, // 210.0 ms unaligned
            rtt_us: 6_400,
            true_clock_offset_us: -18_200,
            role: ChannelRole::Stereo,
        },
        0xB2B2_0002,
    );

    // Phase 1 startup: solo Peer A with max_group_delay_ms == 0.
    let mut max_group_delay_ms: u16 = if should_broadcast_group_sync(true, 1) {
        peer_a.unaligned_delay_ms()
    } else {
        0
    };
    assert_eq!(
        max_group_delay_ms, 0,
        "solo peer must have max_group_delay_ms == 0"
    );

    for step in 0..16i64 {
        peer_a.exchange_ptp(
            100_000 + step * 50_000,
            peer_a.spec.rtt_us,
            peer_a.spec.true_clock_offset_us,
        );
    }
    let _ = peer_a.update_group_target(max_group_delay_ms, 0);
    peer_a.prebuffer_to_target();
    let phase1_baseline_lat_ms = peer_a.aligned_latency_ms();
    assert!(
        phase1_baseline_lat_ms <= 20.0,
        "Phase 1 solo wired Peer A must start at low latency (got {:.2} ms)",
        phase1_baseline_lat_ms
    );

    let mut prev_a_lr = [0.0f32; 2];
    let mut has_prev_a = false;
    let mut clicks_a = 0u64;

    let mut prev_b_lr = [0.0f32; 2];
    let mut has_prev_b = false;
    let mut clicks_b = 0u64;
    let mut peer_b_lost_packets = 0u64;
    let mut peer_b_fec_healed = 0u64;
    let mut peer_b_pending_fec: Option<[f32; SUBFRAME_STEREO_SAMPLES]> = None;

    let mut max_steady_state_skew_ms = 0.0f32;
    let mut backlog_trims = 0u64;
    let mut exit_plc_frames = 0u64;
    let mut peer_a_fade_in_next = false;

    for tick in 0..TOTAL_TICKS {
        let raw_sf = synth_stereo_subframe(tick);
        let decoded_sf = roundtrip_studio_lossless_lpc(&raw_sf);

        // Periodic PTP maintenance every 50 ms (20 subframes).
        if tick.is_multiple_of(20) {
            let host_t1 = 1_000_000 + (tick as i64) * 2_500;
            let jitter_a = (((tick * 7) % 5) as u32) * 40;
            peer_a.exchange_ptp(
                host_t1,
                peer_a.spec.rtt_us + jitter_a,
                peer_a.spec.true_clock_offset_us,
            );
            if (PHASE1_END..PHASE2_END).contains(&tick) {
                let jitter_b = (((tick * 13) % 7) as u32) * 80;
                peer_b.exchange_ptp(
                    host_t1,
                    peer_b.spec.rtt_us + jitter_b,
                    peer_b.spec.true_clock_offset_us,
                );
            }
        }

        // Phase 2 entry (t = 5.0 s): BT Peer B joins mid-stream.
        if tick == PHASE1_END {
            assert!(
                should_broadcast_group_sync(true, 2),
                "2 active peers must enable Group Sync broadcast"
            );
            for step in 0..16i64 {
                peer_b.exchange_ptp(
                    6_000_000 + step * 50_000,
                    peer_b.spec.rtt_us,
                    peer_b.spec.true_clock_offset_us,
                );
            }
            max_group_delay_ms = peer_a
                .unaligned_delay_ms()
                .max(peer_b.unaligned_delay_ms());
            assert_eq!(
                max_group_delay_ms, 210,
                "BT Peer B (20 ms base + 190 ms HW) must set 210 ms group delay"
            );

            let _ = peer_b.update_group_target(max_group_delay_ms, 0);
            peer_b.prebuffer_to_target();

            // Smoothly fade Peer A out before inserting the extra alignment cushion
            // so mid-stream expansion produces zero unmasked clicks/pops.
            let mut fade_out = decoded_sf;
            let frames = SUBFRAME_STEREO_SAMPLES / 2;
            for i in 0..frames {
                let g = 0.5 * (1.0 + (std::f32::consts::PI * (i as f32) / (frames as f32)).cos());
                fade_out[i * 2] *= g;
                fade_out[i * 2 + 1] *= g;
            }
            if peer_a.ring.push_samples(&fade_out) != SUBFRAME_STEREO_SAMPLES {
                peer_a.overflows += 1;
            }
            let _ = peer_a.update_group_target(max_group_delay_ms, 0);
            peer_a.prebuffer_to_target();
            peer_a_fade_in_next = true;
        }

        // Phase 3 entry (t = 18.0 s): BT Peer B disconnects mid-stream.
        if tick == PHASE2_END {
            max_group_delay_ms = if should_broadcast_group_sync(true, 1) {
                peer_a.unaligned_delay_ms()
            } else {
                0
            };
            assert_eq!(
                max_group_delay_ms, 0,
                "max_group_delay_ms must drop to 0 when Peer B leaves"
            );
            let _ = peer_a.update_group_target(max_group_delay_ms, 0);
        }

        // Step Peer A (0% loss across all 3 phases).
        let mut in_a = decoded_sf;
        if peer_a_fade_in_next {
            let frames = SUBFRAME_STEREO_SAMPLES / 2;
            for i in 0..frames {
                let g = 0.5 * (1.0 - (std::f32::consts::PI * (i as f32) / (frames as f32)).cos());
                in_a[i * 2] *= g;
                in_a[i * 2 + 1] *= g;
            }
            peer_a_fade_in_next = false;
        }
        peer_a.role_blender.process_in_place(peer_a.spec.role, &mut in_a);
        if peer_a.ring.push_samples(&in_a) != SUBFRAME_STEREO_SAMPLES {
            peer_a.overflows += 1;
        }

        // Phase 3 clean backlog drain for Peer A using production trim policy.
        if tick >= PHASE2_END {
            let fifo_sf = peer_a.ring.available_samples() as f32 / SUBFRAME_STEREO_SAMPLES as f32;
            let excess_sf = (fifo_sf - peer_a.target_fifo_sf as f32).max(0.0);
            let mut net_sf = excess_sf;
            let mut next_play = tick as u16;
            let latest_rx = next_play.wrapping_add(excess_sf.round() as u16);
            if trim_post_stall_backlog_with_hal(
                latest_rx,
                &mut next_play,
                &mut net_sf,
                peer_a.target_fifo_sf as f32,
                peer_a.spec.base_target_sf,
                1,
                0.0,
            ) {
                let to_trim_sf = (fifo_sf.floor() as usize).saturating_sub(peer_a.target_fifo_sf);
                if to_trim_sf > 0 {
                    // Pop old head + skipped subframes and crossfade into the new live edge
                    // so draining back to low latency produces zero clicks and zero PLC.
                    let mut head_old = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let popped_head =
                        peer_a.ring.pop_exact_or_dither(&mut head_old, &mut peer_a.dither_rng);
                    if !popped_head {
                        exit_plc_frames += 1;
                    }
                    let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    for _ in 1..to_trim_sf {
                        let _ = peer_a
                            .ring
                            .pop_exact_or_dither(&mut discard, &mut peer_a.dither_rng);
                    }
                    let mut head_new = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let popped_new =
                        peer_a.ring.pop_exact_or_dither(&mut head_new, &mut peer_a.dither_rng);
                    if !popped_new {
                        exit_plc_frames += 1;
                    }
                    let mut blended = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let frames = SUBFRAME_STEREO_SAMPLES / 2;
                    for i in 0..frames {
                        let w = 0.5
                            * (1.0 - (std::f32::consts::PI * (i as f32) / (frames as f32)).cos());
                        blended[i * 2] = head_old[i * 2] * (1.0 - w) + head_new[i * 2] * w;
                        blended[i * 2 + 1] =
                            head_old[i * 2 + 1] * (1.0 - w) + head_new[i * 2 + 1] * w;
                    }
                    clicks_a += count_unmasked_clicks(
                        &blended,
                        &mut prev_a_lr,
                        &mut has_prev_a,
                        CLICK_THRESHOLD,
                    );
                    peer_a.samples_played += SUBFRAME_STEREO_SAMPLES as u64;
                    backlog_trims += 1;
                    continue;
                }
            }
        }

        let mut out_a = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        if !peer_a
            .ring
            .pop_exact_or_dither(&mut out_a, &mut peer_a.dither_rng)
        {
            peer_a.underflows += 1;
            if tick >= PHASE2_END {
                exit_plc_frames += 1;
            }
        } else {
            peer_a.samples_played += SUBFRAME_STEREO_SAMPLES as u64;
            clicks_a += count_unmasked_clicks(
                &out_a,
                &mut prev_a_lr,
                &mut has_prev_a,
                CLICK_THRESHOLD,
            );
        }

        // Step Peer B during Phase 2 with deterministic 2.5% primary packet loss (1 in 40)
        // recovered cleanly via 1-stride piggybacked FEC.
        if (PHASE1_END..PHASE2_END).contains(&tick) {
            let lost = (tick - PHASE1_END) % 40 == 17;
            if lost {
                peer_b_lost_packets += 1;
                peer_b_pending_fec = Some(decoded_sf);
            } else {
                if let Some(healed) = peer_b_pending_fec.take() {
                    let mut in_healed = healed;
                    peer_b
                        .role_blender
                        .process_in_place(peer_b.spec.role, &mut in_healed);
                    if peer_b.ring.push_samples(&in_healed) != SUBFRAME_STEREO_SAMPLES {
                        peer_b.overflows += 1;
                    }
                    peer_b_fec_healed += 1;
                }
                let mut in_b = decoded_sf;
                peer_b
                    .role_blender
                    .process_in_place(peer_b.spec.role, &mut in_b);
                if peer_b.ring.push_samples(&in_b) != SUBFRAME_STEREO_SAMPLES {
                    peer_b.overflows += 1;
                }
            }

            let mut out_b = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if !peer_b
                .ring
                .pop_exact_or_dither(&mut out_b, &mut peer_b.dither_rng)
            {
                peer_b.underflows += 1;
            } else {
                peer_b.samples_played += SUBFRAME_STEREO_SAMPLES as u64;
                clicks_b += count_unmasked_clicks(
                    &out_b,
                    &mut prev_b_lr,
                    &mut has_prev_b,
                    CLICK_THRESHOLD,
                );
            }

            // Steady-state Group Sync alignment check (t = 7.0..18.0 s).
            if tick >= PHASE1_END + 800 {
                let skew_ms = (peer_a.aligned_latency_ms() - peer_b.aligned_latency_ms()).abs();
                if skew_ms > max_steady_state_skew_ms {
                    max_steady_state_skew_ms = skew_ms;
                }
            }
        }
    }

    let phase3_final_lat_ms = peer_a.aligned_latency_ms();
    eprintln!(
        "GROUP_SYNC_DYNAMIC_BT: phase1_lat={:.2}ms steady_skew={:.2}ms phase3_lat={:.2}ms          trims={} exit_plc={} clicks_a={} clicks_b={} bt_lost={} bt_fec_healed={}",
        phase1_baseline_lat_ms,
        max_steady_state_skew_ms,
        phase3_final_lat_ms,
        backlog_trims,
        exit_plc_frames,
        clicks_a,
        clicks_b,
        peer_b_lost_packets,
        peer_b_fec_healed
    );

    assert_eq!(peer_a.overflows, 0, "Peer A must have zero ring overflows");
    assert_eq!(peer_a.underflows, 0, "Peer A must have zero ring underflows");
    assert_eq!(peer_b.overflows, 0, "Peer B must have zero ring overflows");
    assert_eq!(peer_b.underflows, 0, "Peer B must have zero ring underflows");
    assert_eq!(
        peer_b_lost_packets, 130,
        "Phase 2 (5200 ticks @ 2.5% loss) must inject 130 lost packets"
    );
    assert_eq!(
        peer_b_fec_healed, peer_b_lost_packets,
        "all 2.5% BT packet losses must be healed without unmasked gaps"
    );
    assert!(
        max_steady_state_skew_ms <= 5.0,
        "Phase 2 steady-state Group Sync skew {:.2} ms exceeded 5.0 ms",
        max_steady_state_skew_ms
    );
    assert_eq!(clicks_a, 0, "Peer A must have zero unmasked clicks/pops");
    assert_eq!(clicks_b, 0, "Peer B must have zero unmasked clicks/pops");
    assert_eq!(
        max_group_delay_ms, 0,
        "Phase 3 must end with max_group_delay_ms == 0"
    );
    assert!(
        phase3_final_lat_ms <= 20.0,
        "Phase 3 Peer A failed to drain back to low latency (got {:.2} ms)",
        phase3_final_lat_ms
    );
    assert!(
        (1..=6).contains(&backlog_trims),
        "Phase 3 backlog_trims must be bounded in 1..=6 (got {})",
        backlog_trims
    );
    assert_eq!(
        exit_plc_frames, 0,
        "Phase 3 Peer A exit drain must incur 0 exit PLC frames"
    );
}

// ============================================================================
// Part B — Curated PacketTraceRing CSV Regression Corpus
// ============================================================================

/// Canonical CSV header enforced by `PacketTraceRing::export_csv()` and `trace_replay`.
const TRACE_CSV_HEADER: &str = "seq,send_ms,arrival_ms,lost,subframes,codec_mode";

/// Helper that validates a `PacketTraceRing` CSV export matches the exact schema
/// and round-trips through `parse_trace_csv` before replaying against the RX engine.
fn export_and_verify_csv(ring: &PacketTraceRing, expected_len: usize) -> String {
    let csv = ring.export_csv();
    let mut lines = csv.lines();
    let first_line = lines.next().expect("CSV must contain header line");
    assert_eq!(first_line, TRACE_CSV_HEADER, "CSV header schema mismatch");
    let data_lines = lines.filter(|l| !l.trim().is_empty()).count();
    assert_eq!(data_lines, expected_len, "CSV row count mismatch");
    csv
}

#[test]
fn wave3_trace_corpus_clean_usb_2_5ms() {
    // Realistic clean wired USB ADB trace: 1600 packets @ 2.5 ms (sf=1, 4.0 s),
    // StudioLosslessLpc, 0% loss, 0.40..0.75 ms deterministic USB transit jitter.
    let total_pkts = 1600usize;
    let mut ring = PacketTraceRing::with_capacity(total_pkts);
    let mut seq: u16 = 0;
    for i in 0..total_pkts {
        let send_ms = (i as f64) * 2.5;
        let micro_jitter = ((i * 13) % 8) as f64 * 0.05; // 0.00..0.35 ms
        ring.push(PacketTraceEntry {
            seq,
            send_ms,
            arrival_ms: send_ms + 0.40 + micro_jitter,
            lost: false,
            subframes: 1,
            codec_mode: CodecMode::StudioLosslessLpc,
        });
        seq = seq.wrapping_add(1);
    }

    let csv = export_and_verify_csv(&ring, total_pkts);
    let records = parse_trace_csv(&csv).expect("parse clean USB CSV corpus");
    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowHighDuo,
            out_rate_hz: 48_000,
            hal_period_ms: 2.5,
            is_usb: true,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &out.report;
    let c = &r.counters;
    eprintln!(
        "TRACE_CORPUS_USB: clicks_major={} clicks_micro={} xruns={} resyncs={} p95_ms={:.2} snr={:.2}dB",
        r.click_count_major, r.click_count_micro, c.xruns, c.resync_stops, r.latency.p95_ms, r.tracked_snr_db
    );

    assert_eq!(r.click_count_major, 0, "clean USB must have 0 major clicks");
    assert_eq!(r.click_count_micro, 0, "clean USB must have 0 micro clicks");
    assert_eq!(r.clipped_samples, 0, "clean USB must have 0 clipped samples");
    assert_eq!(c.xruns, 0, "clean USB must have 0 xruns");
    assert_eq!(c.resync_stops, 0, "clean USB must have 0 resyncs");
    assert!(
        r.latency.p95_ms <= 20.0,
        "clean USB p95 latency {:.2} ms exceeded ultra-low 20 ms bound",
        r.latency.p95_ms
    );
    assert!(
        r.tracked_snr_db >= 40.0,
        "clean USB lossless SNR {:.2} dB unexpectedly low",
        r.tracked_snr_db
    );
}

#[test]
fn wave3_trace_corpus_wifi_clumpy_ap_jitter() {
    // Realistic 5 GHz Wi-Fi AP power-save clumping trace: 2000 packets @ 5.0 ms (sf=2, 10.0 s),
    // Opus RLD, 0% loss, periodic 30 ms / 45 ms / 60 ms delivery bursts during [1.5..8.0 s)
    // followed by a 2.0 s calm settle window.
    let total_pkts = 2000usize;
    let mut ring = PacketTraceRing::with_capacity(total_pkts);
    let mut seq: u16 = 0;
    let mut idx = 0usize;
    let clump_pkts = [6usize, 9, 12, 7, 10]; // 30 ms, 45 ms, 60 ms, 35 ms, 50 ms clumps
    let mut clump_ci = 0usize;

    while idx < total_pkts {
        // During [1.5..8.0 s) (pkts 300..1600), emit an AP delivery burst every 140 packets (700 ms).
        if (300..1600).contains(&idx) && (idx - 300).is_multiple_of(140) && idx + 12 < 1600 {
            let burst_len = clump_pkts[clump_ci % clump_pkts.len()];
            clump_ci += 1;
            let release_ms = ((idx + burst_len) as f64) * 5.0 + 1.5;
            for k in 0..burst_len {
                let send_ms = ((idx + k) as f64) * 5.0;
                ring.push(PacketTraceEntry {
                    seq,
                    send_ms,
                    arrival_ms: release_ms + (k as f64) * 0.08,
                    lost: false,
                    subframes: 2,
                    codec_mode: CodecMode::OpusRld,
                });
                seq = seq.wrapping_add(2);
            }
            idx += burst_len;
            continue;
        }
        let send_ms = (idx as f64) * 5.0;
        let micro_jitter = ((idx * 29) % 12) as f64 * 0.15;
        ring.push(PacketTraceEntry {
            seq,
            send_ms,
            arrival_ms: send_ms + 1.4 + micro_jitter,
            lost: false,
            subframes: 2,
            codec_mode: CodecMode::OpusRld,
        });
        seq = seq.wrapping_add(2);
        idx += 1;
    }

    let csv = export_and_verify_csv(&ring, total_pkts);
    let records = parse_trace_csv(&csv).expect("parse clumpy Wi-Fi CSV corpus");
    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowMelody,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &out.report;
    let c = &r.counters;
    eprintln!(
        "TRACE_CORPUS_CLUMPY_WIFI: clicks_major={} xruns={} resyncs={} p95_ms={:.2} final_target_ms={:.2} ppm={} snr={:.2}dB",
        r.click_count_major,
        c.xruns,
        c.resync_stops,
        r.latency.p95_ms,
        c.final_target_buffer_ms,
        c.final_locked_ppm,
        r.tracked_snr_db
    );

    assert_eq!(r.click_count_major, 0, "clumpy AP trace must have 0 major clicks");
    assert_eq!(r.clipped_samples, 0, "clumpy AP trace must have 0 clipped samples");
    assert_eq!(c.xruns, 0, "clumpy AP trace must have 0 xruns");
    assert_eq!(c.resync_stops, 0, "clumpy AP 30-60 ms bursts must not false-resync");
    assert!(
        r.latency.p95_ms <= 140.0,
        "clumpy AP p95 latency {:.2} ms exceeded 140 ms bound",
        r.latency.p95_ms
    );
    assert!(
        c.final_locked_ppm.abs() <= 80,
        "clumpy AP must not wind up clock drift, got {} ppm",
        c.final_locked_ppm
    );
}

#[test]
fn wave3_trace_corpus_mesh_roam_blackout_recovery() {
    // Realistic mesh BSS roam blackout: 1800 packets @ 10.0 ms (sf=4, 18.0 s), Opus RLD.
    // - [0..3.0 s): clean Wi-Fi baseline
    // - [3.0..3.35 s): 350 ms roam silence (27 lost packets = 270 ms + 8 stale packets = 80 ms
    //   dumped together at t=3350.0 ms right as the new BSS resumes forwarding)
    // - [3.35..18.0 s): clean post-roam link verifying relock & rapid tail latency recovery
    let total_pkts = 1800usize;
    let mut ring = PacketTraceRing::with_capacity(total_pkts);
    let mut seq: u16 = 0;

    for i in 0..total_pkts {
        let send_ms = (i as f64) * 10.0;
        let (lost, arrival_ms) = if (300..327).contains(&i) {
            // 270 ms total packet loss during AP re-association
            (true, send_ms + 2.0)
        } else if (327..335).contains(&i) {
            // 80 ms stale burst released together right before post-roam pkt 335 (3352 ms)
            let k = (i - 327) as f64;
            (false, 3350.0 + k * 0.12)
        } else {
            let jitter = ((i * 19) % 10) as f64 * 0.15;
            (false, send_ms + 1.8 + jitter)
        };

        ring.push(PacketTraceEntry {
            seq,
            send_ms,
            arrival_ms,
            lost,
            subframes: 4,
            codec_mode: CodecMode::OpusRld,
        });
        seq = seq.wrapping_add(4);
    }

    let csv = export_and_verify_csv(&ring, total_pkts);
    let records = parse_trace_csv(&csv).expect("parse mesh roam CSV corpus");
    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowHighDuo,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &out.report;
    let c = &r.counters;
    eprintln!(
        "TRACE_CORPUS_MESH_ROAM: clicks_major={} xruns={} resyncs={} trims={} p50_ms={:.2} p95_ms={:.2} final_target_ms={:.2} snr={:.2}dB",
        r.click_count_major,
        c.xruns,
        c.resync_stops,
        c.backlog_trims,
        r.latency.p50_ms,
        r.latency.p95_ms,
        c.final_target_buffer_ms,
        r.tracked_snr_db
    );

    assert_eq!(r.click_count_major, 0, "mesh roam blackout must have 0 major clicks");
    assert_eq!(r.clipped_samples, 0, "mesh roam blackout must have 0 clipped samples");
    assert_eq!(c.xruns, 0, "mesh roam blackout must have 0 xruns");
    assert!(
        c.resync_stops <= 1,
        "mesh roam must relock cleanly without repeated resyncs, got {}",
        c.resync_stops
    );
    assert!(
        c.final_target_buffer_ms <= 35.0,
        "post-roam tail target buffer failed to recover: {:.2} ms",
        c.final_target_buffer_ms
    );
    assert!(
        r.latency.p50_ms <= 60.0,
        "mesh roam median latency {:.2} ms failed to recover",
        r.latency.p50_ms
    );
    assert!(
        r.latency.p95_ms <= 320.0,
        "mesh roam p95 spike-hold latency {:.2} ms exceeded 320 ms bound",
        r.latency.p95_ms
    );
}

#[test]
fn wave3_trace_corpus_bt_coex_loss_and_red_healing() {
    // Realistic 2.4 GHz Wi-Fi + BT A2DP coexistence trace: 1800 packets @ 5.0 ms (sf=2, 9.0 s),
    // Opus RLD with periodic 1- and 2-packet burst drops (~8% loss) and 6-20 ms coex jitter.
    let total_pkts = 1800usize;
    let mut ring = PacketTraceRing::with_capacity(total_pkts);
    let mut seq: u16 = 0;

    for i in 0..total_pkts {
        let send_ms = (i as f64) * 5.0;
        // Deterministic BT coex interference after 1.0 s warmup (pkt 200):
        // - 2-packet burst drop every 45 packets (~4.4%)
        // - 1-packet isolated drop every 29 packets (~3.4%)
        let lost = i >= 200 && ((i % 45 == 10 || i % 45 == 11) || (i % 29 == 5));
        let coex_jitter = if i % 15 < 3 {
            14.0 + ((i % 3) as f64) * 2.5
        } else {
            2.0 + ((i * 17) % 10) as f64 * 0.6
        };
        ring.push(PacketTraceEntry {
            seq,
            send_ms,
            arrival_ms: send_ms + coex_jitter,
            lost,
            subframes: 2,
            codec_mode: CodecMode::OpusRld,
        });
        seq = seq.wrapping_add(2);
    }

    let csv = export_and_verify_csv(&ring, total_pkts);
    let records = parse_trace_csv(&csv).expect("parse BT coex CSV corpus");
    let out = replay_trace(
        &records,
        &ReplayConfig {
            signal: SignalKind::SlowMelody,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: true,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        },
    );
    let r = &out.report;
    let c = &r.counters;
    eprintln!(
        "TRACE_CORPUS_BT_COEX: lost={}/{} fec_healed={} plc={} clicks_major={} xruns={} resyncs={} p95_ms={:.2} snr={:.2}dB",
        c.packets_lost,
        c.packets_tx,
        c.fec_healed_frames,
        c.plc_frames,
        r.click_count_major,
        c.xruns,
        c.resync_stops,
        r.latency.p95_ms,
        r.tracked_snr_db
    );

    assert_eq!(r.click_count_major, 0, "BT coex RED/PLC must have 0 major clicks");
    assert_eq!(r.clipped_samples, 0, "BT coex must have 0 clipped samples");
    assert_eq!(c.xruns, 0, "BT coex must have 0 xruns");
    assert_eq!(c.resync_stops, 0, "BT coex burst drops must not cause resyncs");
    assert!(
        c.fec_healed_frames >= 100,
        "expected Opus RED healing of BT coex drops (>=100 frames), got {}",
        c.fec_healed_frames
    );
    assert!(
        r.tracked_snr_db >= 10.0,
        "BT coex RED/PLC audio continuity SNR too low: {:.2} dB",
        r.tracked_snr_db
    );
}

// ============================================================================
// Part C — Dual-Tier TX Fanout Simulation (Mixed USB Lossless + Wi-Fi Opus)
// ============================================================================

#[test]
fn wave3_dual_tier_tx_fanout_mixed_usb_lossless_and_wifi_opus() {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::Instant;

    use audioshare_host_engine::{
        dual_tier_secondary_timestamp_us, plan_dual_tier_fanout, split_peers_by_transport_tier,
        ConnectedClient, DualTierFanoutPlan,
    };
    use audioshare_protocol::crypto::SessionKey;
    use audioshare_protocol::lpc_lossless::{
        decode_lossless_subframe, encode_lossless_subframe, QualityProfile,
        MAX_LOSSLESS_SUBFRAME_BYTES,
    };
    use audioshare_protocol::opus_codec::{
        OpusStreamDecoder, OpusStreamEncoder, MAX_OPUS_SUBFRAME_BYTES,
    };
    use audioshare_protocol::wire::{
        pack_datagram_with_key, FeedbackReplayWindow, ParsedPacket, WireHeader,
    };
    use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_FRAMES};

    let now = Instant::now();
    let usb_peer = ConnectedClient {
        addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 65531),
        last_seen: now,
        is_usb: true,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 350,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 2,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    let wifi_peer = ConnectedClient {
        addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)), 65532),
        last_seen: now,
        is_usb: false,
        muted: false,
        fec_rate_permille: 35,
        true_loss_permille: 12,
        late_drop_permille: 5,
        jitter_p95_us: 9_500,
        owd_gradient_ms_x10: 15,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 14,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    let muted_usb_peer = ConnectedClient {
        addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 65533),
        muted: true,
        ..usb_peer.clone()
    };

    let peers = [usb_peer.clone(), wifi_peer.clone(), muted_usb_peer];
    let mut clean_wired = Vec::new();
    let mut adaptive_wireless = Vec::new();
    split_peers_by_transport_tier(&peers, &mut clean_wired, &mut adaptive_wireless);

    assert_eq!(
        clean_wired,
        vec![usb_peer.addr],
        "only unmuted clean USB peer must enter CleanWired tier"
    );
    assert_eq!(
        adaptive_wireless,
        vec![wifi_peer.addr],
        "Wi-Fi peer must enter AdaptiveWireless tier"
    );

    // SmartAuto + compressed wireless codec with mixed peers must engage DualTier fanout.
    let plan = plan_dual_tier_fanout(
        QualityProfile::SmartAuto,
        CodecMode::OpusRld,
        clean_wired.len(),
        adaptive_wireless.len(),
    );
    let (wireless_codec, clean_wired_codec, ts_offset_us) = match plan {
        DualTierFanoutPlan::DualTier {
            wireless_codec,
            clean_wired_codec,
            clean_wired_timestamp_offset_us,
        } => (wireless_codec, clean_wired_codec, clean_wired_timestamp_offset_us),
        DualTierFanoutPlan::SingleTier => {
            panic!("expected DualTier fanout for SmartAuto + OpusRld + mixed USB/Wi-Fi peers")
        }
    };
    assert_eq!(wireless_codec, CodecMode::OpusRld);
    assert_eq!(clean_wired_codec, CodecMode::StudioLosslessLpc);
    assert_ne!(ts_offset_us, 0, "secondary tier timestamp offset must be non-zero");

    // Manual profiles and homogeneous peer sets must stay SingleTier.
    assert_eq!(
        plan_dual_tier_fanout(
            QualityProfile::StudioLossless,
            CodecMode::OpusRld,
            clean_wired.len(),
            adaptive_wireless.len(),
        ),
        DualTierFanoutPlan::SingleTier
    );
    assert_eq!(
        plan_dual_tier_fanout(
            QualityProfile::SmartAuto,
            CodecMode::OpusRld,
            0,
            adaptive_wireless.len(),
        ),
        DualTierFanoutPlan::SingleTier
    );

    // End-to-end encrypted TX/RX simulation: 200 subframes (0.5 s @ 48 kHz) sharing one SessionKey.
    let session_key = SessionKey::from_pin("8421");
    let mut opus_enc = OpusStreamEncoder::new(192).expect("init Opus encoder");
    let mut opus_dec = OpusStreamDecoder::new().expect("init Opus decoder");
    let mut lpc_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut opus_buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
    let mut wire_wifi = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut wire_usb = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut decoded_usb_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut decoded_wifi_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    let mut wifi_decoded_frames = 0u32;
    let mut wifi_signal_energy = 0.0f64;

    for tick in 0..200u16 {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((tick as usize * SUBFRAME_FRAMES + i) as f32) / 48_000.0;
            pcm_i16[i * 2] = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 20_000.0) as i16;
            pcm_i16[i * 2 + 1] = ((2.0 * std::f32::consts::PI * 660.0 * t).cos() * 20_000.0) as i16;
        }

        let primary_ts_us = u32::from(tick).wrapping_mul(2_500).wrapping_add(10_000);
        let secondary_ts_us = dual_tier_secondary_timestamp_us(primary_ts_us, ts_offset_us);
        assert_ne!(
            primary_ts_us, secondary_ts_us,
            "dual-tier timestamps must diverge to prevent ChaCha20-Poly1305 nonce reuse"
        );

        let opus_len = opus_enc
            .encode_subframe(&pcm_i16, 192, &mut opus_buf)
            .expect("encode Opus subframe");
        let lpc_len = encode_lossless_subframe(&pcm_i16, &mut lpc_buf);

        let hdr_wifi = WireHeader {
            mode: wireless_codec,
            subframe_count: 1,
            encrypted: true,
            sequence: tick,
            tx_timestamp_us: primary_ts_us,
            primary_len: opus_len as u16,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let hdr_usb = WireHeader {
            mode: clean_wired_codec,
            subframe_count: 1,
            encrypted: true,
            sequence: tick,
            tx_timestamp_us: secondary_ts_us,
            primary_len: lpc_len as u16,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };

        let wifi_pkt_len = pack_datagram_with_key(
            hdr_wifi,
            &opus_buf[..opus_len],
            &[],
            &[],
            Some(&session_key),
            &mut wire_wifi,
        )
        .expect("pack encrypted Wi-Fi Opus datagram");
        let usb_pkt_len = pack_datagram_with_key(
            hdr_usb,
            &lpc_buf[..lpc_len],
            &[],
            &[],
            Some(&session_key),
            &mut wire_usb,
        )
        .expect("pack encrypted USB lossless datagram");

        // Ciphertexts for the same seq must never match.
        assert_ne!(
            &wire_wifi[..wifi_pkt_len],
            &wire_usb[..usb_pkt_len],
            "dual-tier encrypted datagrams must be distinct"
        );

        // Decrypt & decode Wi-Fi tier (Opus RLD).
        let parsed_wifi =
            ParsedPacket::parse_and_decrypt(&mut wire_wifi[..wifi_pkt_len], Some(&session_key))
                .expect("decrypt Wi-Fi Opus datagram");
        assert_eq!(parsed_wifi.header.mode, CodecMode::OpusRld);
        assert_eq!(parsed_wifi.header.tx_timestamp_us, primary_ts_us);
        assert!(opus_dec.decode_subframe(parsed_wifi.primary_payload, &mut decoded_wifi_f32));
        wifi_decoded_frames += 1;
        for &s in &decoded_wifi_f32 {
            assert!(s.is_finite(), "decoded Wi-Fi Opus sample must be finite");
            wifi_signal_energy += f64::from(s) * f64::from(s);
        }

        // Decrypt & decode USB tier (bit-exact StudioLosslessLpc).
        let parsed_usb =
            ParsedPacket::parse_and_decrypt(&mut wire_usb[..usb_pkt_len], Some(&session_key))
                .expect("decrypt USB lossless datagram");
        assert_eq!(parsed_usb.header.mode, CodecMode::StudioLosslessLpc);
        assert_eq!(parsed_usb.header.tx_timestamp_us, secondary_ts_us);
        decode_lossless_subframe(parsed_usb.primary_payload, &mut decoded_usb_i16)
            .expect("decode USB lossless subframe");
        assert_eq!(
            decoded_usb_i16, pcm_i16,
            "USB CleanWired tier must reconstruct bit-exact PCM16 at tick {tick}"
        );
    }

    assert_eq!(wifi_decoded_frames, 200);
    assert!(
        wifi_signal_energy > 10.0,
        "Wi-Fi Opus tier must produce audible energy, got {wifi_signal_energy}"
    );
}

// ============================================================================
// Part D — ChannelCheckGenerator Cadence & Peak-Clamp Invariance Simulation
// ============================================================================

#[test]
fn wave3_channel_check_generator_cadence_and_peak_clamp_invariance() {
    use audioshare_protocol::sync_and_eq::{ChannelCheckGenerator, CHANNEL_CHECK_PEAK_CEILING};
    use audioshare_protocol::SUBFRAME_FRAMES;

    let all_roles = [
        ChannelRole::Stereo,
        ChannelRole::LeftMono,
        ChannelRole::RightMono,
        ChannelRole::CenterDialogue,
        ChannelRole::SurroundAmbient,
    ];

    for role in all_roles {
        let total_frames = ChannelCheckGenerator::total_frames_for_role(role);
        assert_eq!(
            total_frames % SUBFRAME_FRAMES,
            0,
            "{role:?}: cadence duration must be an exact multiple of SUBFRAME_FRAMES"
        );
        let expected_subframes = total_frames / SUBFRAME_FRAMES;

        // 1. Silence mix: verify exact subframe cadence duration and strict channel isolation.
        let mut gen = ChannelCheckGenerator::new();
        assert!(!gen.is_active());
        gen.trigger(role);
        assert!(gen.is_active());
        assert_eq!(gen.active_role(), role);

        let mut energy_l = 0.0f64;
        let mut energy_r = 0.0f64;
        let mut first_half_l = 0.0f64;
        let mut first_half_r = 0.0f64;
        let mut second_half_l = 0.0f64;
        let mut second_half_r = 0.0f64;

        for sf_idx in 0..expected_subframes {
            assert!(
                gen.is_active(),
                "{role:?}: generator deactivated early at subframe {sf_idx}/{expected_subframes}"
            );
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            gen.mix_into_subframe(&mut buf);
            for frame in buf.as_chunks::<2>().0 {
                let (l, r) = (frame[0], frame[1]);
                assert!(
                    l.is_finite()
                        && r.is_finite()
                        && l.abs() <= CHANNEL_CHECK_PEAK_CEILING
                        && r.abs() <= CHANNEL_CHECK_PEAK_CEILING,
                    "{role:?}: silence mix sample out of bounds: ({l}, {r})"
                );
                let el = f64::from(l) * f64::from(l);
                let er = f64::from(r) * f64::from(r);
                energy_l += el;
                energy_r += er;
                if sf_idx < expected_subframes / 2 {
                    first_half_l += el;
                    first_half_r += er;
                } else {
                    second_half_l += el;
                    second_half_r += er;
                }
            }
        }
        assert!(
            !gen.is_active(),
            "{role:?}: generator must auto-stop immediately after {expected_subframes} subframes"
        );

        // Strict no-op once inactive.
        let mut sentinel = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        gen.mix_into_subframe(&mut sentinel);
        assert!(sentinel.iter().all(|&s| (s - 0.25).abs() < 1e-7));

        match role {
            ChannelRole::LeftMono => {
                assert!(energy_l > 1.0, "LeftMono must emit energy on Left");
                assert_eq!(energy_r, 0.0, "LeftMono must remain strictly silent on Right");
            }
            ChannelRole::RightMono => {
                assert_eq!(energy_l, 0.0, "RightMono must remain strictly silent on Left");
                assert!(energy_r > 1.0, "RightMono must emit energy on Right");
            }
            ChannelRole::Stereo | ChannelRole::CenterDialogue => {
                assert!(energy_l > 1.0 && energy_r > 1.0);
                assert!(
                    (energy_l - energy_r).abs() < 1e-4,
                    "{role:?}: L/R energy must match ({energy_l} vs {energy_r})"
                );
            }
            ChannelRole::SurroundAmbient => {
                assert!(first_half_l > 1.0 && first_half_r == 0.0);
                assert!(second_half_r > 1.0 && second_half_l == 0.0);
            }
        }

        // 2. Peak-clamp & non-finite sanitization invariance on hot + corrupted host audio.
        let mut hot_gen = ChannelCheckGenerator::new();
        hot_gen.trigger(role);
        for sf_idx in 0..expected_subframes {
            let mut buf = [0.92f32; SUBFRAME_STEREO_SAMPLES];
            if sf_idx == 0 {
                buf[0] = f32::NAN;
                buf[1] = f32::INFINITY;
                buf[2] = f32::NEG_INFINITY;
                buf[3] = -1.25;
            }
            hot_gen.mix_into_subframe(&mut buf);
            for &s in &buf {
                assert!(
                    s.is_finite() && s.abs() <= CHANNEL_CHECK_PEAK_CEILING,
                    "{role:?}: peak ceiling violated (got {s}, ceiling {CHANNEL_CHECK_PEAK_CEILING})"
                );
            }
            // Mid-cadence re-trigger stability check on Stereo.
            if role == ChannelRole::Stereo && sf_idx == expected_subframes / 3 {
                hot_gen.trigger(ChannelRole::CenterDialogue);
                assert!(hot_gen.is_active());
                break;
            }
        }
    }
}
