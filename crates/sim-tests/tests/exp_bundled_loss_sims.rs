//! S1: Bundled-Packet Loss Blast-Radius Simulation (`depth = 1 | 2 | 4`).
//!
//! Deterministic, zero-Python benchmark/simulation measuring packet rate,
//! real `audioshare-protocol::bundle` framing + Wire v3 AEAD overhead,
//! effective subframe loss, consecutive-loss blast radius (max gap ms,
//! mean burst ms, severe >=20 ms dropout events), and a simple hold-and-fade
//! PLC SNR proxy across 5 UDP loss regimes.

use audioshare_protocol::bundle::{
    pack_bundle, unpack_bundle, BundleMode, SubframeBundleAccumulator, MAX_BUNDLE_PAYLOAD,
};
use audioshare_protocol::wire::{HEADER_LEN, MAC_TAG_LEN};

const SAMPLE_RATE_HZ: usize = 48_000;
const SUBFRAME_SAMPLES: usize = 120; // 2.5 ms at 48 kHz
const SUBFRAME_MS: f64 = 2.5;
const SUBFRAME_US: u32 = 2_500;
const SUBFRAME_LEN: usize = 64; // ~204.8 kbps Opus at 2.5 ms quantum (matches bundle.rs bench)
const DURATION_SEC: usize = 60;
const TOTAL_SUBFRAMES: usize = DURATION_SEC * 400; // 24,000 subframes (60.0 s)
const WIRE_V3_OVERHEAD_BYTES: usize = HEADER_LEN + MAC_TAG_LEN; // 18 + 20 = 38 B
const IP_UDP_OVERHEAD_BYTES: usize = 20 + 8; // IPv4 (20 B) + UDP (8 B) = 28 B
const SEVERE_GAP_SUBFRAMES: usize = 8; // 8 * 2.5 ms = 20.0 ms perceptual dropout threshold

/// Deterministic SplitMix64 PRNG (zero external dependencies).
struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        // Uniform in [0.0, 1.0) using the top 53 bits.
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }
}

#[derive(Debug, Clone, Copy)]
enum LossRegime {
    Clean0Pct,
    Mild1Pct,
    Moderate5Pct,
    Harsh10PctBurst,
    Extreme30PctBurst,
}

impl LossRegime {
    const ALL: [Self; 5] = [
        Self::Clean0Pct,
        Self::Mild1Pct,
        Self::Moderate5Pct,
        Self::Harsh10PctBurst,
        Self::Extreme30PctBurst,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Clean0Pct => "clean_0pct",
            Self::Mild1Pct => "mild_1pct",
            Self::Moderate5Pct => "moderate_5pct",
            Self::Harsh10PctBurst => "harsh_10pct_burst",
            Self::Extreme30PctBurst => "extreme_30pct_burst",
        }
    }

    const fn id(self) -> u64 {
        match self {
            Self::Clean0Pct => 1,
            Self::Mild1Pct => 2,
            Self::Moderate5Pct => 3,
            Self::Harsh10PctBurst => 4,
            Self::Extreme30PctBurst => 5,
        }
    }
}

/// Two-state Gilbert-Elliott loss model matching `engine_sim.rs::ge_loss`.
struct LossChannel {
    regime: LossRegime,
    rng: Rng,
    ge_bad: bool,
}

impl LossChannel {
    fn new(regime: LossRegime, depth: u8) -> Self {
        let seed = 0x51A0_0000_0000_0001u64
            ^ (regime.id() << 16)
            ^ (depth as u64);
        Self {
            regime,
            rng: Rng::new(seed),
            ge_bad: false,
        }
    }

    fn ge_loss(&mut self, p_bg: f64, desired: f64) -> bool {
        let p_gb = desired * p_bg / (1.0 - desired);
        if self.ge_bad {
            self.ge_bad = self.rng.next_f64() >= p_bg;
            true
        } else {
            self.ge_bad = self.rng.next_f64() < p_gb;
            self.ge_bad
        }
    }

    fn should_drop_packet(&mut self) -> bool {
        match self.regime {
            LossRegime::Clean0Pct => false,
            LossRegime::Mild1Pct => self.rng.next_f64() < 0.01,
            LossRegime::Moderate5Pct => self.rng.next_f64() < 0.05,
            // Match engine_sim.rs burstiness: mean burst = 4 pkts at 10%, 5 pkts at 30%.
            LossRegime::Harsh10PctBurst => self.ge_loss(0.25, 0.10),
            LossRegime::Extreme30PctBurst => self.ge_loss(0.20, 0.30),
        }
    }
}

#[derive(Debug, Clone)]
struct SimMetrics {
    regime: LossRegime,
    depth: u8,
    packets_tx: usize,
    packets_lost: usize,
    pkts_per_sec: f64,
    wire_v3_overhead_bps: f64,
    full_ip_udp_overhead_bps: f64,
    pkt_loss_pct: f64,
    sub_loss_pct: f64,
    max_consec_lost_subframes: usize,
    max_consec_lost_ms: f64,
    mean_burst_ms: f64,
    burst_events: usize,
    severe_burst_events_20ms: usize,
    plc_snr_db: f64,
}

fn fill_subframe_payload(seq: u16, out: &mut [u8; SUBFRAME_LEN]) {
    let hi = (seq >> 8) as u8;
    let lo = (seq & 0xFF) as u8;
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = hi.wrapping_add(lo).wrapping_add(i as u8);
    }
}

fn compute_plc_snr_db(lost: &[bool]) -> f64 {
    let mut signal_energy = 0.0f64;
    let mut err_energy = 0.0f64;
    let mut last_sample = 0.0f64;
    let mut fade = 1.0f64;
    let mut sample_idx = 0usize;

    for &is_lost in lost {
        for _ in 0..SUBFRAME_SAMPLES {
            let t = (sample_idx as f64) / (SAMPLE_RATE_HZ as f64);
            // Smooth music-like two-tone probe (440 Hz + 880 Hz harmonic).
            let ref_s = 0.55 * (std::f64::consts::TAU * 440.0 * t).sin()
                + 0.25 * (std::f64::consts::TAU * 880.0 * t).sin();
            let out_s = if is_lost {
                // Exponential hold-and-fade PLC (~15 ms decay constant).
                fade *= 0.9986;
                last_sample * fade
            } else {
                fade = 1.0;
                last_sample = ref_s;
                ref_s
            };
            let diff = ref_s - out_s;
            signal_energy += ref_s * ref_s;
            err_energy += diff * diff;
            sample_idx += 1;
        }
    }

    if err_energy <= 1e-18 {
        99.9
    } else {
        10.0 * (signal_energy / err_energy).log10()
    }
}

fn run_case(regime: LossRegime, mode: BundleMode) -> SimMetrics {
    let depth = mode.as_u8();
    let mut acc = SubframeBundleAccumulator::new(mode);
    let mut channel = LossChannel::new(regime, depth);
    let mut packet_buf = [0u8; MAX_BUNDLE_PAYLOAD];
    let mut sub_payload = [0u8; SUBFRAME_LEN];
    let mut lost_flags = vec![false; TOTAL_SUBFRAMES];

    let mut packets_tx = 0usize;
    let mut packets_lost = 0usize;
    let mut wire_v3_overhead_bytes = 0usize;
    let mut full_ip_udp_overhead_bytes = 0usize;
    let mut expected_sub_buf = [0u8; SUBFRAME_LEN];

    let mut process_flushed = |base_seq: u16,
                               count: usize,
                               bytes_len: usize,
                               base_global_idx: usize,
                               buf: &[u8]| {
        packets_tx += 1;
        let bundle_framing_bytes = bytes_len - count * SUBFRAME_LEN;
        wire_v3_overhead_bytes += WIRE_V3_OVERHEAD_BYTES + bundle_framing_bytes;
        full_ip_udp_overhead_bytes +=
            IP_UDP_OVERHEAD_BYTES + WIRE_V3_OVERHEAD_BYTES + bundle_framing_bytes;

        if channel.should_drop_packet() {
            packets_lost += 1;
            for j in 0..count {
                lost_flags[base_global_idx + j] = true;
            }
        } else {
            let unpacked = unpack_bundle(buf).expect("valid bundle must unpack cleanly");
            assert_eq!(unpacked.count(), count);
            for j in 0..count {
                let s = base_seq.wrapping_add(j as u16);
                fill_subframe_payload(s, &mut expected_sub_buf);
                assert_eq!(unpacked.get(j).unwrap(), expected_sub_buf.as_slice());
            }
        }
    };

    for idx in 0..TOTAL_SUBFRAMES {
        let seq = idx as u16;
        let now_us = (idx as u32).wrapping_mul(SUBFRAME_US);
        fill_subframe_payload(seq, &mut sub_payload);

        if let Some(flushed) = acc
            .push(seq, 4, &sub_payload, now_us, &mut packet_buf)
            .expect("bundle push must succeed")
        {
            let count = flushed.count as usize;
            let base_global_idx = idx + 1 - count;
            process_flushed(
                flushed.base_seq,
                count,
                flushed.bytes_len,
                base_global_idx,
                &packet_buf[..flushed.bytes_len],
            );
        }
    }

    if let Some(flushed) = acc.flush(&mut packet_buf).expect("final flush must succeed") {
        let count = flushed.count as usize;
        let base_global_idx = TOTAL_SUBFRAMES - count;
        process_flushed(
            flushed.base_seq,
            count,
            flushed.bytes_len,
            base_global_idx,
            &packet_buf[..flushed.bytes_len],
        );
    }

    // Sanity check direct pack_bundle matches accumulator framing overhead.
    let mut direct_buf = [0u8; MAX_BUNDLE_PAYLOAD];
    let f = [0xAAu8; SUBFRAME_LEN];
    let refs: Vec<&[u8]> = vec![f.as_slice(); mode.subframe_count()];
    let direct_len = pack_bundle(&refs, &mut direct_buf).expect("direct pack_bundle must succeed");
    assert_eq!(
        direct_len - mode.subframe_count() * SUBFRAME_LEN,
        mode.framing_overhead()
    );

    let mut lost_subframes = 0usize;
    let mut cur_run = 0usize;
    let mut max_run = 0usize;
    let mut burst_events = 0usize;
    let mut severe_burst_events_20ms = 0usize;

    for &is_lost in &lost_flags {
        if is_lost {
            lost_subframes += 1;
            cur_run += 1;
            if cur_run > max_run {
                max_run = cur_run;
            }
        } else if cur_run > 0 {
            burst_events += 1;
            if cur_run >= SEVERE_GAP_SUBFRAMES {
                severe_burst_events_20ms += 1;
            }
            cur_run = 0;
        }
    }
    if cur_run > 0 {
        burst_events += 1;
        if cur_run >= SEVERE_GAP_SUBFRAMES {
            severe_burst_events_20ms += 1;
        }
    }

    let dur = DURATION_SEC as f64;
    let mean_burst_ms = if burst_events > 0 {
        ((lost_subframes as f64) / (burst_events as f64)) * SUBFRAME_MS
    } else {
        0.0
    };

    SimMetrics {
        regime,
        depth,
        packets_tx,
        packets_lost,
        pkts_per_sec: packets_tx as f64 / dur,
        wire_v3_overhead_bps: wire_v3_overhead_bytes as f64 / dur,
        full_ip_udp_overhead_bps: full_ip_udp_overhead_bytes as f64 / dur,
        pkt_loss_pct: (packets_lost as f64) * 100.0 / (packets_tx as f64),
        sub_loss_pct: (lost_subframes as f64) * 100.0 / (TOTAL_SUBFRAMES as f64),
        max_consec_lost_subframes: max_run,
        max_consec_lost_ms: (max_run as f64) * SUBFRAME_MS,
        mean_burst_ms,
        burst_events,
        severe_burst_events_20ms,
        plc_snr_db: compute_plc_snr_db(&lost_flags),
    }
}

#[test]
fn exp_bundled_loss_blast_radius() {
    let modes = [BundleMode::Single, BundleMode::Dual, BundleMode::Quad];
    let mut results = Vec::with_capacity(LossRegime::ALL.len() * modes.len());

    for &regime in &LossRegime::ALL {
        for &mode in &modes {
            results.push(run_case(regime, mode));
        }
    }

    println!();
    println!("| Regime | Depth | pkts/s | Wire v3 ovhd B/s | IP+UDP+v3 ovhd B/s | pkt_loss% | sub_loss% | max_gap_ms | mean_burst_ms | bursts | bursts>=20ms (share) | plc_snr_dB |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for m in &results {
        let severe_share = if m.burst_events > 0 {
            (m.severe_burst_events_20ms as f64) * 100.0 / (m.burst_events as f64)
        } else {
            0.0
        };
        println!(
            "| `{}` | {} | {:.1} | {:.0} | {:.0} | {:.2}% | {:.2}% | {:.1} | {:.1} | {} | {} ({:.1}%) | {:.2} |",
            m.regime.name(),
            m.depth,
            m.pkts_per_sec,
            m.wire_v3_overhead_bps,
            m.full_ip_udp_overhead_bps,
            m.pkt_loss_pct,
            m.sub_loss_pct,
            m.max_consec_lost_ms,
            m.mean_burst_ms,
            m.burst_events,
            m.severe_burst_events_20ms,
            severe_share,
            m.plc_snr_db,
        );
    }
    println!();

    let find = |regime: LossRegime, depth: u8| -> &SimMetrics {
        results
            .iter()
            .find(|m| m.regime.id() == regime.id() && m.depth == depth)
            .expect("result must exist")
    };

    // 1) Clean regime: zero loss for all bundle depths.
    for &depth in &[1u8, 2, 4] {
        let m = find(LossRegime::Clean0Pct, depth);
        assert_eq!(m.packets_lost, 0, "clean_0pct depth={depth} must lose 0 packets");
        assert_eq!(m.max_consec_lost_subframes, 0);
        assert_eq!(m.burst_events, 0);
        assert!(m.plc_snr_db >= 99.0);
    }

    // 2) Packet-rate and overhead scaling checks (exact 4x / 2x packet cut).
    let c1 = find(LossRegime::Clean0Pct, 1);
    let c2 = find(LossRegime::Clean0Pct, 2);
    let c4 = find(LossRegime::Clean0Pct, 4);
    assert_eq!(c1.packets_tx, TOTAL_SUBFRAMES);
    assert_eq!(c2.packets_tx * 2, c1.packets_tx);
    assert_eq!(c4.packets_tx * 4, c1.packets_tx);
    assert!(
        c4.wire_v3_overhead_bps < c1.wire_v3_overhead_bps * 0.35,
        "depth=4 Wire v3 overhead ({}) must drop >65% vs depth=1 ({})",
        c4.wire_v3_overhead_bps,
        c1.wire_v3_overhead_bps
    );
    assert!(
        c2.wire_v3_overhead_bps < c1.wire_v3_overhead_bps * 0.60,
        "depth=2 Wire v3 overhead ({}) must drop >40% vs depth=1 ({})",
        c2.wire_v3_overhead_bps,
        c1.wire_v3_overhead_bps
    );

    // 3) Burst-loss blast-radius increases materially at depth=4 vs depth=1.
    for &regime in &[LossRegime::Harsh10PctBurst, LossRegime::Extreme30PctBurst] {
        let d1 = find(regime, 1);
        let d4 = find(regime, 4);
        assert!(
            d4.max_consec_lost_ms > d1.max_consec_lost_ms,
            "{}: expected max_gap_ms(d4={}) > max_gap_ms(d1={})",
            regime.name(),
            d4.max_consec_lost_ms,
            d1.max_consec_lost_ms
        );
        assert!(
            d4.mean_burst_ms > d1.mean_burst_ms * 2.5,
            "{}: expected mean_burst_ms(d4={}) > 2.5x mean_burst_ms(d1={})",
            regime.name(),
            d4.mean_burst_ms,
            d1.mean_burst_ms
        );
        let s1 = (d1.severe_burst_events_20ms as f64) / (d1.burst_events as f64);
        let s4 = (d4.severe_burst_events_20ms as f64) / (d4.burst_events as f64);
        assert!(
            s4 > s1 && s4 >= 0.90,
            "{}: expected >=20ms burst share at depth=4 ({:.1}%) > depth=1 ({:.1}%) and >=90%",
            regime.name(),
            s4 * 100.0,
            s1 * 100.0
        );
    }
}
