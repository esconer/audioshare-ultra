//! Deterministic property-based invariant suite for `audioshare-sim-tests`,
//! `audioshare-client-engine`, and `audioshare-host-engine`.
//!
//! Turns historical engine, FEC ring-bound, clump/resync, loss-window, BT coex
//! DTX/hysteresis, group-sync FIFO padding, wire v3 feedback/preset, and
//! closed-loop Wi-Fi impairment bugs into randomized property tests with zero
//! external crate dependencies so `--locked` offline builds always succeed.

use std::time::{Duration, Instant};

use audioshare_client_engine::sim_internals::{
    heal_packet_fec_with_modes, is_contiguous_clump_continuation, needs_stream_resync,
    resync_ahead_subframes, resync_behind_subframes, LateDropCushionTracker, LossWindow,
    STREAM_RESYNC_AHEAD_SUBFRAMES, STREAM_RESYNC_BEHIND_SUBFRAMES,
};
use audioshare_host_engine::sim_internals::{
    BtCoex10msGate, BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE,
};
use audioshare_host_engine::virtual_mic::group_sync_pad_subframes;
use audioshare_protocol::crypto::{SessionKey, AEAD_TAG_LEN};
use audioshare_protocol::dsp::BurstDecouplerRing;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lpc_red_subframe, ADPCM_FEC_BYTES, MAX_LPC_RED_BYTES,
};
use audioshare_protocol::sequencer::{ZeroJitterSequencer, RING_SLOTS};
use audioshare_protocol::sync_and_eq::GroupSyncEstimator;
use audioshare_protocol::wire::{
    ClientFeedbackPacket, StreamPreset, CONTROL_FEEDBACK_LEN, REQUESTED_MODE_PRESET_AUDIOPHILE,
    REQUESTED_MODE_PRESET_BALANCED, REQUESTED_MODE_PRESET_GAMING,
};
use audioshare_protocol::SUBFRAME_STEREO_SAMPLES;
use audioshare_sim_tests::engine_sim::{run_sim, CodecChoice, SimConfig, TransportMode};
use audioshare_sim_tests::signals::SignalKind;

// ---------------------------------------------------------------------------
// Deterministic Seeded PRNG (SplitMix64 seeder + Xoshiro256** generator)
// ---------------------------------------------------------------------------

struct SplitMix64(u64);

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[derive(Clone, Debug)]
struct Rng {
    s: [u64; 4],
}

impl Rng {
    fn from_seed(seed: u64) -> Self {
        let mut sm = SplitMix64::new(seed);
        Self {
            s: [sm.next_u64(), sm.next_u64(), sm.next_u64(), sm.next_u64()],
        }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    #[inline]
    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    #[inline]
    fn next_u16(&mut self) -> u16 {
        (self.next_u64() >> 48) as u16
    }

    #[inline]
    fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    #[inline]
    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }

    #[inline]
    fn gen_range_usize(&mut self, lo: usize, hi_exclusive: usize) -> usize {
        debug_assert!(lo < hi_exclusive);
        lo + (self.next_u64() as usize) % (hi_exclusive - lo)
    }

    #[inline]
    fn gen_range_u16(&mut self, lo: u16, hi_inclusive: u16) -> u16 {
        let span = u32::from(hi_inclusive - lo) + 1;
        lo + ((self.next_u32() % span) as u16)
    }

    #[inline]
    fn gen_range_i16(&mut self, lo: i16, hi_inclusive: i16) -> i16 {
        let span = (i32::from(hi_inclusive) - i32::from(lo) + 1) as u32;
        (i32::from(lo) + (self.next_u32() % span) as i32) as i16
    }

    #[inline]
    fn next_f32_unit(&mut self) -> f32 {
        ((self.next_u32() >> 8) as f32) / ((1u32 << 24) as f32)
    }
}

// ---------------------------------------------------------------------------
// Property 1: RFC 1982 signed seq delta antisymmetry & heal_fec_slot < RING_SLOTS
// Covers: BUG-01 (heal_fec_slot < RING_SLOTS, wraparound)
// ---------------------------------------------------------------------------

#[test]
fn prop_rfc1982_signed_seq_delta_antisymmetry_and_window_bounds() {
    const SEED: u64 = 0xE101_C0DE_0001_0001;
    const CASES: usize = 2_000;
    let mut rng = Rng::from_seed(SEED);

    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for (i, s) in pcm.iter_mut().enumerate() {
        *s = ((i as i16).wrapping_mul(137)) % 16_000;
    }
    let mut fec_adpcm = [0u8; ADPCM_FEC_BYTES];
    encode_fec_subframe(&pcm, &mut fec_adpcm);

    let mut fec_red = [0u8; MAX_LPC_RED_BYTES];
    let fec_red_len = encode_lpc_red_subframe(&pcm, None, MAX_LPC_RED_BYTES, &mut fec_red).expect("lpc_red");

    let mut seqr = ZeroJitterSequencer::new();

    for case in 0..CASES {
        // 1. RFC 1982 signed delta algebraic laws.
        let a = rng.next_u16();
        let b = rng.next_u16();
        let k = rng.next_u16();
        let dab = a.wrapping_sub(b) as i16;
        let dba = b.wrapping_sub(a) as i16;
        assert_eq!(a.wrapping_sub(a) as i16, 0);
        if a.wrapping_sub(b) != 0x8000 {
            assert_eq!(
                dab, -dba,
                "seed={SEED:#x} case={case} a={a} b={b}: antisymmetry violated"
            );
        }
        assert_eq!(
            a.wrapping_add(k).wrapping_sub(b.wrapping_add(k)) as i16,
            dab,
            "seed={SEED:#x} case={case} a={a} b={b} k={k}: translation invariance violated"
        );

        // 2. heal_packet_fec_with_modes MUST respect 0 <= (target - next_play_seq) < RING_SLOTS.
        seqr.reset();
        let next_play_seq: u16 = match case % 4 {
            0 => u16::MAX.wrapping_sub(rng.gen_range_u16(0, 32)),
            1 => rng.gen_range_u16(0, 32),
            2 => (RING_SLOTS as u16).wrapping_sub(rng.gen_range_u16(0, 16)),
            _ => rng.next_u16(),
        };

        // Pick delta spanning behind (< 0), inside [0, RING_SLOTS), and beyond (>= RING_SLOTS).
        let delta_ahead: i16 = match case % 5 {
            0 => rng.gen_range_i16(-500, 0),                    // behind or at playhead
            1 => rng.gen_range_i16(1, (RING_SLOTS as i16) - 1), // valid in-window
            2 => rng.gen_range_i16(RING_SLOTS as i16, (RING_SLOTS as i16) + 256), // >= RING_SLOTS
            3 => (RING_SLOTS as i16) + 1,                       // exact boundary target = next + 256
            _ => rng.gen_range_i16(-1000, 1000),
        };
        let base_seq = next_play_seq.wrapping_add(delta_ahead as u16);
        let target_n1 = base_seq.wrapping_sub(1);
        let target_n2 = base_seq.wrapping_sub(2);

        let use_red = rng.next_bool();
        let (f1, f2): (&[u8], &[u8]) = if use_red {
            (&fec_red[..fec_red_len], &fec_red[..fec_red_len])
        } else {
            (&fec_adpcm[..], &fec_adpcm[..])
        };

        // Optionally place a live primary at next_play_seq to verify out-of-window FEC never clobbers it.
        let sentinel = [0.25f32; SUBFRAME_STEREO_SAMPLES];
        let plant_primary = rng.next_bool();
        if plant_primary {
            assert!(seqr.push_primary(next_play_seq, &sentinel));
        }

        heal_packet_fec_with_modes(base_seq, next_play_seq, f1, f2, &seqr, None);

        if plant_primary {
            assert!(
                seqr.has_primary(next_play_seq),
                "seed={SEED:#x} case={case} base={base_seq} next={next_play_seq}: FEC clobbered live primary"
            );
        }

        for &target in &[target_n1, target_n2] {
            let d = target.wrapping_sub(next_play_seq) as i16;
            let in_window = d >= 0 && (d as usize) < RING_SLOTS;
            if !in_window {
                // Out-of-window target must NEVER be healed.
                assert!(
                    seqr.is_slot_missing(target),
                    "seed={SEED:#x} case={case} base={base_seq} next={next_play_seq} target={target} d={d}: out-of-window FEC healed slot"
                );
            } else if !(plant_primary && target == next_play_seq) {
                // In-window missing slot must be healed (unless already primary).
                assert!(
                    !seqr.is_slot_missing(target),
                    "seed={SEED:#x} case={case} base={base_seq} next={next_play_seq} target={target} d={d}: in-window FEC failed to heal"
                );
                assert!(
                    !seqr.has_primary(target),
                    "seed={SEED:#x} case={case}: FEC slot falsely marked primary"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Property 2: Contiguous clump continuation, resync thresholds & LateDropCushionTracker
// Covers: BUG-02, BUG-05, e3a19af (i16::MIN unsigned_abs)
// ---------------------------------------------------------------------------

#[test]
fn prop_contiguous_clump_continuation_and_resync_thresholds() {
    const SEED: u64 = 0xE102_C0DE_0002_0002;
    const CASES: usize = 2_000;
    let mut rng = Rng::from_seed(SEED);

    let max_ahead = (RING_SLOTS as i16) - 4;
    let mut tracker = LateDropCushionTracker::new();

    for case in 0..CASES {
        // 1. is_contiguous_clump_continuation exact boundary & wraparound laws.
        let batch_packets = if case % 5 == 0 {
            0
        } else {
            rng.gen_range_usize(1, 100)
        };
        let batch_max_end_seq: u16 = if case % 3 == 0 {
            u16::MAX.wrapping_sub(rng.gen_range_u16(0, 20))
        } else {
            rng.next_u16()
        };
        let gap: i16 = rng.gen_range_i16(-32, 64);
        let base_seq = batch_max_end_seq.wrapping_add(gap as u16);
        let seq_delta = rng.gen_range_i16(-300, 320);

        let cont = is_contiguous_clump_continuation(
            batch_packets,
            batch_max_end_seq,
            base_seq,
            seq_delta,
        );
        let expected = batch_packets > 0 && gap <= 16 && seq_delta <= max_ahead;
        assert_eq!(
            cont, expected,
            "seed={SEED:#x} case={case} pkts={batch_packets} end={batch_max_end_seq} base={base_seq} gap={gap} delta={seq_delta}: clump continuation mismatch"
        );
        if seq_delta > max_ahead {
            assert!(
                !cont,
                "seed={SEED:#x} case={case}: clump continuation exceeded RING_SLOTS-4 ({max_ahead})"
            );
        }

        // 2. resync_ahead_subframes bounds and monotonicity.
        let fifo_a = rng.gen_range_i16(-50, 400);
        let fifo_b = fifo_a.saturating_add(rng.gen_range_i16(0, 200));
        let ahead_a = resync_ahead_subframes(fifo_a);
        let ahead_b = resync_ahead_subframes(fifo_b);
        assert!(
            (STREAM_RESYNC_AHEAD_SUBFRAMES..=max_ahead).contains(&ahead_a),
            "seed={SEED:#x} case={case} fifo={fifo_a}: resync_ahead out of range ({ahead_a})"
        );
        assert!(
            ahead_b >= ahead_a,
            "seed={SEED:#x} case={case}: resync_ahead not monotonic ({fifo_a}->{ahead_a}, {fifo_b}->{ahead_b})"
        );

        // 3. resync_behind_subframes bounds and non-overflow.
        let adaptive_wifi = rng.next_f32_unit() * 400.0;
        let empty_ticks = rng.next_u16();
        let behind = resync_behind_subframes(adaptive_wifi, empty_ticks);
        assert!(
            behind <= STREAM_RESYNC_BEHIND_SUBFRAMES,
            "seed={SEED:#x} case={case} wifi={adaptive_wifi} empty={empty_ticks}: resync_behind > base ({behind})"
        );
        assert!(
            behind >= -(RING_SLOTS as i16),
            "seed={SEED:#x} case={case} wifi={adaptive_wifi} empty={empty_ticks}: resync_behind below -RING_SLOTS ({behind})"
        );

        // 4. needs_stream_resync exact contract.
        let d = rng.gen_range_i16(-300, 300);
        let expected_resync =
            !(STREAM_RESYNC_BEHIND_SUBFRAMES..=STREAM_RESYNC_AHEAD_SUBFRAMES).contains(&d);
        assert_eq!(
            needs_stream_resync(d),
            expected_resync,
            "seed={SEED:#x} case={case} d={d}: needs_stream_resync mismatch"
        );

        // 5. LateDropCushionTracker never panics on i16::MIN (0x8000 wraparound distance).
        if case % 16 == 0 {
            tracker.reset();
        }
        let play_seq = rng.next_u16();
        let late_seq = if case % 4 == 0 {
            play_seq.wrapping_add(0x8000) // exact i16::MIN delta!
        } else {
            play_seq.wrapping_sub(rng.gen_range_u16(0, 64))
        };
        if rng.next_bool() {
            tracker.record_played_concealed(late_seq);
        } else {
            tracker.record_played_primary(late_seq);
        }
        let late_sf = tracker.consume_missed_late_arrival(late_seq, play_seq);
        if let Some(sf) = late_sf {
            tracker.credit_expand_from_late_packet(sf, rng.next_bool());
            let _ = tracker.take_expand_step(rng.next_f32_unit() * 20.0, rng.next_f32_unit() * 30.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Property 3: LossWindow u64 widening, zero overflow & [0, 1000] permille bounds
// Covers: BUG-03 (test_loss_window_close_widens_to_u64_without_overflow)
// ---------------------------------------------------------------------------

#[test]
fn prop_loss_window_never_overflows_and_bounds_permille_0_1000() {
    const SEED: u64 = 0xE103_C0DE_0003_0003;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    for case in 0..CASES {
        let mut win = LossWindow::default();
        let n_primary = rng.gen_range_usize(0, 200);
        let n_fec = rng.gen_range_usize(0, 200);
        let n_plc = rng.gen_range_usize(0, 200);

        for _ in 0..n_primary {
            win.record_primary();
        }
        for _ in 0..n_fec {
            win.record_fec();
        }
        for _ in 0..n_plc {
            win.record_plc();
        }

        // Stress u64 widening with huge late_drop counts (including > u32::MAX / 1000 and u32::MAX).
        let late_drops: u32 = match case % 5 {
            0 => u32::MAX,
            1 => 5_000_000 + (rng.next_u32() % 50_000_000),
            2 => 0,
            3 => {
                win.record_late_drop(u32::MAX - 10);
                win.record_late_drop(100); // saturating_add -> u32::MAX
                u32::MAX
            }
            _ => rng.next_u32(),
        };
        if case % 5 != 3 {
            win.record_late_drop(late_drops);
        }

        let ret = win.close();
        let fec_pm = win.last_permille();
        let true_pm = win.last_true_loss_permille();
        let late_pm = win.last_late_drop_permille();

        assert_eq!(ret, fec_pm, "seed={SEED:#x} case={case}: close() != last_permille()");
        assert!(
            fec_pm <= 1000 && true_pm <= 1000 && late_pm <= 1000,
            "seed={SEED:#x} case={case}: permille out of [0, 1000]: fec={fec_pm} true={true_pm} late={late_pm}"
        );
        assert!(
            true_pm <= fec_pm,
            "seed={SEED:#x} case={case}: true_loss ({true_pm}) > combined fec+plc ({fec_pm})"
        );

        // Exact u128 oracle check.
        let p = n_primary as u128;
        let f = (n_fec + n_plc) as u128;
        let plc = n_plc as u128;
        let ld = u128::from(late_drops);
        let total = (p + f).max(1);
        let exp_fec = ((f * 1000) / total).min(1000) as u16;
        let exp_true = ((plc * 1000) / total).min(1000) as u16;
        let exp_late = ((ld * 1000) / (p + f + ld).max(1)).min(1000) as u16;
        assert_eq!(
            (fec_pm, true_pm, late_pm),
            (exp_fec, exp_true, exp_late),
            "seed={SEED:#x} case={case}: LossWindow oracle mismatch"
        );

        // Closing an empty window immediately afterward yields 0 across all metrics.
        assert_eq!(win.close(), 0);
        assert_eq!(win.last_permille(), 0);
        assert_eq!(win.last_true_loss_permille(), 0);
        assert_eq!(win.last_late_drop_permille(), 0);

        // reset() clears cached values too.
        win.record_plc();
        win.close();
        assert_eq!(win.last_permille(), 1000);
        win.reset();
        assert_eq!(win.last_permille(), 0);
        assert_eq!(win.last_true_loss_permille(), 0);
        assert_eq!(win.last_late_drop_permille(), 0);
    }
}

// ---------------------------------------------------------------------------
// Property 4: BtCoex10msGate DTX freeze, BT disconnect reset & hysteresis
// Covers: BUG-07 (host-engine)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BtCoexOracle {
    armed: bool,
    hold_until: Option<Instant>,
}

impl BtCoexOracle {
    const RELEASE_PERMILLE: u16 = 10;
    const MIN_HOLD: Duration = Duration::from_secs(15);

    fn update_with_dtx(
        &mut self,
        bt_active: bool,
        loss: u16,
        dtx_active: bool,
        now: Instant,
    ) -> bool {
        if !bt_active {
            self.armed = false;
            self.hold_until = None;
            return false;
        }
        if dtx_active {
            return self.armed;
        }
        if loss >= BT_COEX_10MS_LOSS_THRESHOLD_PERMILLE {
            self.armed = true;
            self.hold_until = Some(now + Self::MIN_HOLD);
            return true;
        }
        if self.armed {
            let expired = self.hold_until.is_none_or(|u| now >= u);
            if expired && loss < Self::RELEASE_PERMILLE {
                self.armed = false;
                self.hold_until = None;
            }
        }
        self.armed
    }
}

#[test]
fn prop_bt_coex_10ms_gate_dtx_freeze_and_hysteresis() {
    const SEED: u64 = 0xE104_C0DE_0004_0004;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    let t0 = Instant::now();

    for case in 0..CASES {
        let mut gate = BtCoex10msGate::new();
        let mut oracle = BtCoexOracle::default();
        let mut now = t0;

        for step in 0..24usize {
            let dt_ms = match rng.next_u8() % 5 {
                0 => 0,
                1 => rng.gen_range_u16(1, 500) as u64,
                2 => rng.gen_range_u16(1_000, 14_999) as u64,
                3 => 15_000,
                _ => rng.gen_range_u16(15_001, 30_000) as u64,
            };
            now += Duration::from_millis(dt_ms);

            let bt_active = !rng.next_u8().is_multiple_of(6);
            let dtx_active = rng.next_u8().is_multiple_of(3);
            let loss: u16 = match rng.next_u8() % 6 {
                0 => 0,
                1 => rng.gen_range_u16(1, 9),   // strictly below release (10)
                2 => rng.gen_range_u16(10, 19), // hysteresis band [10, 20)
                3 => 20,                        // exact arm threshold
                4 => rng.gen_range_u16(21, 500),
                _ => 1000,
            };

            let prev_armed = oracle.armed;
            let got = gate.update_with_dtx(bt_active, loss, dtx_active, now);
            let exp = oracle.update_with_dtx(bt_active, loss, dtx_active, now);
            assert_eq!(
                got, exp,
                "seed={SEED:#x} case={case} step={step} bt={bt_active} dtx={dtx_active} loss={loss} dt_ms={dt_ms}: BtCoex10msGate diverged from oracle"
            );
            if !bt_active {
                assert!(
                    !got,
                    "seed={SEED:#x} case={case} step={step}: gate stayed armed when bt_active=false"
                );
            } else if dtx_active {
                assert_eq!(
                    got, prev_armed,
                    "seed={SEED:#x} case={case} step={step}: DTX active mutated armed state"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Property 5: Group-sync FIFO padding never overpads BurstDecouplerRing
// Covers: BUG-04 (host-engine)
// ---------------------------------------------------------------------------

#[test]
fn prop_group_sync_pad_never_overpads_fifo() {
    const SEED: u64 = 0xE105_C0DE_0005_0005;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    let silence = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    for case in 0..CASES {
        // 1. GroupSyncEstimator PTP exchange & aligned_target_subframes bounds.
        let mut est = GroupSyncEstimator::new();
        let t1 = (rng.next_u32() as i64) * 10;
        let rtt_half = 500 + (rng.next_u16() as i64 % 25_000);
        let offset = (rng.gen_range_i16(-10_000, 10_000) as i64) * 5;
        let t2 = t1 + rtt_half + offset;
        let t3 = t2 + 100;
        let t4 = t3 + rtt_half - offset;
        est.record_ptp_exchange(t1, t2, t3, t4);

        let local_hw_ms = rng.gen_range_u16(0, 250);
        let group_max_ms = local_hw_ms.saturating_add(rng.gen_range_u16(0, 150));
        let base_target = rng.gen_range_u16(4, 32) as f32;
        let aligned = est.aligned_target_subframes(base_target, group_max_ms, local_hw_ms);
        assert!(
            aligned.is_finite() && aligned >= base_target && aligned <= base_target + 112.0,
            "seed={SEED:#x} case={case}: aligned_target ({aligned}) out of [{base_target}, {}]",
            base_target + 112.0
        );

        // 2. Repeated prebuffer re-entry with non-empty BurstDecouplerRing MUST NEVER overpad.
        let ring = BurstDecouplerRing::new();
        let max_sf = (ring.capacity_samples() / SUBFRAME_STEREO_SAMPLES).min(120);
        let target_depth = rng.gen_range_usize(1, max_sf) as i16;
        let buf_depth = rng.gen_range_usize(0, max_sf / 2) as i16;
        let initial_fifo_sf = rng.gen_range_usize(0, max_sf / 2);

        for _ in 0..initial_fifo_sf {
            assert_eq!(ring.push_samples(&silence), SUBFRAME_STEREO_SAMPLES);
        }

        // First prebuffer entry.
        let fifo_now_sf = (ring.available_samples() / SUBFRAME_STEREO_SAMPLES) as i16;
        let pad1 = group_sync_pad_subframes(target_depth, buf_depth, fifo_now_sf);
        for _ in 0..pad1 {
            ring.push_samples(&silence);
        }
        let fifo_after_1 = (ring.available_samples() / SUBFRAME_STEREO_SAMPLES) as i16;
        if buf_depth + fifo_now_sf <= target_depth {
            assert_eq!(
                buf_depth + fifo_after_1,
                target_depth,
                "seed={SEED:#x} case={case}: first pad did not hit exact target_depth"
            );
        } else {
            assert_eq!(pad1, 0, "seed={SEED:#x} case={case}: padded when already above target");
            assert_eq!(fifo_after_1, fifo_now_sf);
        }

        // Second prebuffer re-entry (DTX/rebase) with unemptied FIFO MUST push 0 extra silence.
        let pad2 = group_sync_pad_subframes(target_depth, buf_depth, fifo_after_1);
        assert_eq!(
            pad2, 0,
            "seed={SEED:#x} case={case} target={target_depth} buf={buf_depth} fifo={fifo_after_1}: re-entry overpadded FIFO"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 6: StreamPreset & ClientFeedbackPacket v3 wire contract roundtrip
// Covers: BUG-02 (desktop/UI), wire v3 contract
// ---------------------------------------------------------------------------

#[test]
fn prop_stream_preset_and_feedback_v3_roundtrip() {
    const SEED: u64 = 0xE106_C0DE_0006_0006;
    const CASES: usize = 2_000;
    let mut rng = Rng::from_seed(SEED);

    let key = SessionKey::from_pin("5519");
    let wrong_key = SessionKey::from_pin("0000");

    // Exhaustive StreamPreset bijectivity across all u8 values.
    for v in 0u8..=255 {
        let p = StreamPreset::from_u8(v);
        match v {
            1 => assert_eq!(p, StreamPreset::Gaming),
            2 => assert_eq!(p, StreamPreset::Audiophile),
            _ => assert_eq!(p, StreamPreset::Balanced),
        }
        assert_eq!(StreamPreset::from_u8(p.as_u8()), p);
        assert_eq!(StreamPreset::from_requested_mode(p.to_requested_mode()), Some(p));
        let from_req = StreamPreset::from_requested_mode(v);
        match v {
            REQUESTED_MODE_PRESET_BALANCED => assert_eq!(from_req, Some(StreamPreset::Balanced)),
            REQUESTED_MODE_PRESET_GAMING => assert_eq!(from_req, Some(StreamPreset::Gaming)),
            REQUESTED_MODE_PRESET_AUDIOPHILE => {
                assert_eq!(from_req, Some(StreamPreset::Audiophile))
            }
            _ => assert_eq!(from_req, None),
        }
    }

    for case in 0..CASES {
        let preset_mode = match case % 4 {
            0 => StreamPreset::Balanced.to_requested_mode(),
            1 => StreamPreset::Gaming.to_requested_mode(),
            2 => StreamPreset::Audiophile.to_requested_mode(),
            _ => rng.next_u8(),
        };
        let pkt = ClientFeedbackPacket {
            fec_rate_permille: rng.gen_range_u16(0, 1000),
            bluetooth_delay_ms: rng.gen_range_u16(0, 1000),
            client_volume: rng.next_u8() % 101,
            requested_mode: preset_mode,
            hardware_delay_ms: rng.gen_range_u16(0, 500),
            feedback_seq: rng.next_u32(),
            true_loss_permille: rng.gen_range_u16(0, 1000),
            late_drop_permille: rng.gen_range_u16(0, 1000),
            jitter_p95_us: rng.next_u16(),
            owd_gradient_ms_x10: rng.next_u16() as i16,
            echo_tx_timestamp_us: rng.next_u32(),
            auth_tag: [0u8; AEAD_TAG_LEN],
        };

        let signed = rng.next_bool();
        let mut wire = [0u8; CONTROL_FEEDBACK_LEN];
        pkt.encode_signed(if signed { Some(&key) } else { None }, &mut wire);

        let decoded = ClientFeedbackPacket::decode_verified(
            &wire,
            if signed { Some(&key) } else { None },
        )
        .unwrap_or_else(|| {
            panic!("seed={SEED:#x} case={case} signed={signed}: valid v3 feedback rejected")
        });

        assert_eq!(decoded.fec_rate_permille, pkt.fec_rate_permille);
        assert_eq!(decoded.bluetooth_delay_ms, pkt.bluetooth_delay_ms);
        assert_eq!(decoded.client_volume, pkt.client_volume);
        assert_eq!(decoded.requested_mode, pkt.requested_mode);
        assert_eq!(decoded.hardware_delay_ms, pkt.hardware_delay_ms);
        assert_eq!(decoded.feedback_seq, pkt.feedback_seq);
        assert_eq!(decoded.true_loss_permille, pkt.true_loss_permille);
        assert_eq!(decoded.late_drop_permille, pkt.late_drop_permille);
        assert_eq!(decoded.jitter_p95_us, pkt.jitter_p95_us);
        assert_eq!(decoded.owd_gradient_ms_x10, pkt.owd_gradient_ms_x10);
        assert_eq!(decoded.echo_tx_timestamp_us, pkt.echo_tx_timestamp_us);

        if signed {
            // Wrong key and unencrypted host must reject.
            assert!(ClientFeedbackPacket::decode_verified(&wire, Some(&wrong_key)).is_none());
            assert!(ClientFeedbackPacket::decode_verified(&wire, None).is_none());

            // Single-bit flip anywhere in the 48-byte feedback packet must be rejected.
            let flip_idx = rng.gen_range_usize(0, CONTROL_FEEDBACK_LEN);
            let mut tampered = wire;
            tampered[flip_idx] ^= 1u8 << (rng.next_u8() % 8);
            assert!(
                ClientFeedbackPacket::decode_verified(&tampered, Some(&key)).is_none(),
                "seed={SEED:#x} case={case} flip_idx={flip_idx}: tampered v3 feedback accepted"
            );
        } else {
            assert_eq!(decoded.auth_tag, [0u8; AEAD_TAG_LEN]);
            assert!(ClientFeedbackPacket::decode_verified(&wire, Some(&key)).is_none());
        }

        // Truncated or oversized slices must always be rejected.
        assert!(ClientFeedbackPacket::decode(&wire[..CONTROL_FEEDBACK_LEN - 1]).is_none());
        let mut extended = [0u8; CONTROL_FEEDBACK_LEN + 1];
        extended[..CONTROL_FEEDBACK_LEN].copy_from_slice(&wire);
        assert!(ClientFeedbackPacket::decode(&extended).is_none());
    }
}

// ---------------------------------------------------------------------------
// Property 7: Randomized Wi-Fi impairment sims never panic, emit NaN, or clip
// ---------------------------------------------------------------------------

#[test]
fn prop_randomized_wifi_impairment_sim_never_panics_or_clips() {
    const SEED: u64 = 0xE107_C0DE_0007_0007;
    const CASES: usize = 18;
    let mut rng = Rng::from_seed(SEED);

    let transports = [
        TransportMode::WifiClean,
        TransportMode::WifiModerate,
        TransportMode::WifiHarsh,
        TransportMode::WifiSevere15,
        TransportMode::WifiExtreme28,
        TransportMode::WifiScanBlackout250,
        TransportMode::WifiOutage1200Recovery,
        TransportMode::WifiOscillatingFlap,
        TransportMode::WifiRoamHostRestart,
        TransportMode::WifiLatencyRamp190,
        TransportMode::WifiStepSpike180,
        TransportMode::WifiApClumpResync184,
        TransportMode::WifiDupAndReorderStorm,
        TransportMode::SeqWrapMidClump,
        TransportMode::WifiBtA2dpCoexTorture,
        TransportMode::WifiMeshRoamingBlackout,
        TransportMode::WifiDtxClean,
        TransportMode::UsbClean,
    ];
    let codecs = [
        CodecChoice::Lossless16,
        CodecChoice::Lossless24,
        CodecChoice::RawPcm16,
        CodecChoice::Vbr(256),
        CodecChoice::OpusRld(160),
        CodecChoice::OpusRld(320),
        CodecChoice::SmartAuto,
        CodecChoice::MaxStability96k,
    ];
    let signals = [
        SignalKind::Sine1k,
        SignalKind::MusicLike,
        SignalKind::Transient,
        SignalKind::MelodyThenSilence,
        SignalKind::HotMaster0dbfs,
        SignalKind::HardPannedStereo,
    ];
    let presets = [
        StreamPreset::Balanced,
        StreamPreset::Gaming,
        StreamPreset::Audiophile,
    ];
    let out_rates = [44_100u32, 48_000, 96_000];
    let sf_choices = [1u8, 2, 4];

    for case in 0..CASES {
        let transport = transports[case % transports.len()];
        let codec = codecs[rng.gen_range_usize(0, codecs.len())];
        let signal = signals[rng.gen_range_usize(0, signals.len())];
        let out_rate_hz = out_rates[rng.gen_range_usize(0, out_rates.len())];
        let subframes_per_pkt = sf_choices[rng.gen_range_usize(0, sf_choices.len())];
        let drift_ppm = i32::from(rng.gen_range_i16(-200, 200));
        let encrypted = rng.next_bool();
        let bt_coex = matches!(transport, TransportMode::WifiBtA2dpCoexTorture) || rng.next_bool();
        let smart_dtx =
            matches!(transport, TransportMode::WifiDtxClean) || rng.next_bool();
        let stream_preset = presets[rng.gen_range_usize(0, presets.len())];
        // Include timestamps near u32::MAX wraparound to exercise wrap-safe OWD/nonce paths.
        let tx_timestamp_offset_us = if case % 3 == 0 {
            u32::MAX.wrapping_sub(300_000)
        } else {
            rng.next_u32()
        };

        let cfg = SimConfig {
            name: format!("prop_sim_{case}"),
            signal,
            transport,
            codec,
            subframes_per_pkt,
            cap_rate_hz: 48_000,
            cap_period_ms: 10.0,
            out_rate_hz,
            hal_period_ms: if bt_coex { 10.0 } else { 5.0 },
            drift_ppm,
            duration_sec: 0.75,
            encrypted,
            bt_coex,
            smart_dtx,
            capture_wavs: false,
            uplink_feedback_delay_ms: None,
            tx_timestamp_offset_us,
            forced_codec_toggle_ms: None,
            stream_preset,
        };

        let outcome = run_sim(&cfg);
        let r = &outcome.report;

        assert!(
            r.counters.packets_tx > 0,
            "seed={SEED:#x} case={case} cfg={cfg:?}: zero packets transmitted"
        );
        assert!(
            !r.snr_db.is_nan()
                && !r.error_rms.is_nan()
                && !r.true_peak_dbfs.is_nan()
                && !r.latency.p50_ms.is_nan()
                && !r.latency.p95_ms.is_nan()
                && !r.latency.max_ms.is_nan(),
            "seed={SEED:#x} case={case} cfg={cfg:?}: NaN metric in QualityReport"
        );
        assert_eq!(
            r.clipped_samples, 0,
            "seed={SEED:#x} case={case} transport={transport:?} codec={codec:?} signal={signal:?} out_rate={out_rate_hz} sf={subframes_per_pkt} drift={drift_ppm}: clipped_samples={} true_peak_dbfs={:.2}",
            r.clipped_samples, r.true_peak_dbfs
        );
    }
}

// ---------------------------------------------------------------------------
// Property 8 (INV-10): group_sync_pad_subframes matches i64 oracle for all i16 triples
// ---------------------------------------------------------------------------

#[test]
fn prop_group_sync_pad_subframes_matches_i64_oracle() {
    const SEED: u64 = 0xE108_C0DE_0010_0010;
    const CASES: usize = 2_000;
    let mut rng = Rng::from_seed(SEED);

    let oracle = |target: i16, buf: i16, fifo: i16| -> usize {
        (i64::from(target) - (i64::from(buf) + i64::from(fifo))).max(0) as usize
    };

    // Deterministic extreme edge cases, including the exact INV-10 counterexample.
    let extremes: [(i16, i16, i16); 10] = [
        (64, 20_000, 20_000),
        (-100, i16::MAX, 0),
        (i16::MAX, i16::MIN, i16::MIN),
        (i16::MIN, i16::MAX, i16::MAX),
        (i16::MIN, i16::MIN, i16::MIN),
        (i16::MAX, i16::MAX, i16::MAX),
        (0, i16::MIN, i16::MIN),
        (0, i16::MAX, i16::MAX),
        (64, 8, 0),
        (64, 8, 56),
    ];
    for (target, buf, fifo) in extremes {
        assert_eq!(
            group_sync_pad_subframes(target, buf, fifo),
            oracle(target, buf, fifo),
            "extreme triple ({target}, {buf}, {fifo}) diverged from i64 oracle"
        );
    }

    // 2,000 randomized full-range i16 triples (with periodic extreme injection).
    let edge_vals = [i16::MIN, -20_000, -1, 0, 1, 64, 20_000, i16::MAX];
    for case in 0..CASES {
        let pick = |rng: &mut Rng, force_edge: bool| -> i16 {
            if force_edge {
                edge_vals[rng.gen_range_usize(0, edge_vals.len())]
            } else {
                rng.next_u16() as i16
            }
        };
        let target = pick(&mut rng, case % 5 == 0);
        let buf = pick(&mut rng, case % 5 == 1 || case % 7 == 0);
        let fifo = pick(&mut rng, case % 5 == 2 || case % 7 == 0);

        let actual = group_sync_pad_subframes(target, buf, fifo);
        let expected = oracle(target, buf, fifo);
        assert_eq!(
            actual, expected,
            "seed={SEED:#x} case={case} triple=({target}, {buf}, {fifo}): actual={actual} expected={expected}"
        );
    }
}
