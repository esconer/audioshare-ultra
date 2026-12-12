//! Deterministic property-based regression suite for `audioshare-protocol`.
//!
//! Turns historical protocol, sequencer, wire/AEAD, codec, DSP, and sonar bug
//! classes into randomized property tests (1,000+ cases per property) with zero
//! external crate dependencies so `--locked` offline builds always succeed.

use std::f32::consts::TAU;

use audioshare_protocol::crypto::{SessionKey, AEAD_TAG_LEN, NONCE_SALT_LEN};
use audioshare_protocol::dsp::{
    soft_limit_post_resample, BurstDecouplerRing, ClockDriftResampler, TruePeakLimiter,
};
use audioshare_protocol::lpc_lossless::{
    decode_fec_subframe_to_f32, decode_lossless_pcm24_to_f32, decode_lossless_subframe,
    decode_lpc_red_to_f32, encode_fec_subframe, encode_lossless_pcm24_subframe,
    encode_lossless_subframe, encode_lpc_red_subframe, ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES, MAX_LPC_RED_BYTES,
};
use audioshare_protocol::opus_codec::{
    max_opus_subframe_bytes_for_bundle, unpack_opus_red_blob, OpusRedHistory, OpusStreamDecoder,
    OpusStreamEncoder, MAX_OPUS_SUBFRAME_BYTES, TAG_OPUS_RLD,
};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, RING_SLOTS, STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
use audioshare_protocol::sync_and_eq::{ChannelRole, ChannelRoleBlender, LatencySonar};
use audioshare_protocol::wire::{
    feedback_is_replay, pack_datagram, pack_datagram_with_key, CodecMode, FeedbackReplayWindow,
    ParsedPacket, WireError, WireHeader, HEADER_AAD_LEN, HEADER_LEN, MAC_TAG_LEN,
    MAX_ENCRYPTED_PAYLOAD_LEN,
};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES};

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
        // Uniform in [0.0, 1.0)
        ((self.next_u32() >> 8) as f32) / ((1u32 << 24) as f32)
    }

    #[inline]
    fn next_f32_signed(&mut self) -> f32 {
        self.next_f32_unit() * 2.0 - 1.0
    }

    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for b in dst.iter_mut() {
            *b = self.next_u8();
        }
    }

    fn next_maybe_non_finite_f32(&mut self) -> f32 {
        match self.next_u8() % 16 {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => f32::MAX,
            4 => f32::MIN,
            5 => -0.0,
            6 => 1.0,
            7 => -1.0,
            _ => self.next_f32_signed() * 2.5,
        }
    }
}

fn fill_subframe_f32(rng: &mut Rng, allow_non_finite: bool) -> [f32; SUBFRAME_STEREO_SAMPLES] {
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mode = rng.next_u8() % 5;
    for (i, s) in out.iter_mut().enumerate() {
        *s = if allow_non_finite && rng.next_u8().is_multiple_of(11) {
            rng.next_maybe_non_finite_f32()
        } else {
            match mode {
                0 => rng.next_f32_signed(),
                1 => (TAU * (i as f32) * 0.023).sin() * 0.75,
                2 => 0.0,
                3 => {
                    if i % 2 == 0 {
                        0.95
                    } else {
                        -0.95
                    }
                }
                _ => rng.next_f32_signed() * 0.25,
            }
        };
    }
    out
}

// ---------------------------------------------------------------------------
// Property 1: Sequencer epoch protection, FEC non-downgrade & NaN sanitization
// Covers: BUG-PROTO-01, HYP-PROTO-01, bh_w3_bug1, bh_w3_bug4
// ---------------------------------------------------------------------------

#[test]
fn prop_sequencer_epoch_and_fec_never_clobber_newer_primary() {
    const SEED: u64 = 0x5E01_C0DE_0001_0001;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);
    let mut seqr = ZeroJitterSequencer::new();

    for case in 0..CASES {
        seqr.reset();

        // Bias base_seq toward u16::MAX wraparound boundaries as well as uniform u16.
        let base_seq: u16 = match case % 4 {
            0 => u16::MAX.wrapping_sub(rng.gen_range_u16(0, 64)),
            1 => rng.gen_range_u16(0, 64),
            2 => (RING_SLOTS as u16).wrapping_sub(rng.gen_range_u16(0, 16)),
            _ => rng.next_u16(),
        };

        // Pick a newer primary frame and an older aliased epoch sharing the same ring index.
        let epoch_hops = rng.gen_range_u16(1, 60); // 1..=60 * 256 <= 15360 < 32768
        let new_seq = base_seq;
        let old_seq = new_seq.wrapping_sub(epoch_hops.wrapping_mul(RING_SLOTS as u16));
        let future_seq = new_seq.wrapping_add(epoch_hops.wrapping_mul(RING_SLOTS as u16));

        let mut primary_payload = fill_subframe_f32(&mut rng, true);
        // Stamp a known finite sentinel on sample 0 so we can verify no clobbering.
        let sentinel = 0.42f32;
        primary_payload[0] = sentinel;

        let fec_payload = fill_subframe_f32(&mut rng, true);

        // 1. Fresh slot accepts primary.
        assert!(
            seqr.is_slot_missing(new_seq),
            "seed={SEED:#x} case={case} new_seq={new_seq}: fresh slot must be missing"
        );
        assert!(
            seqr.push_primary(new_seq, &primary_payload),
            "seed={SEED:#x} case={case} new_seq={new_seq}: initial push_primary must succeed"
        );
        assert!(
            seqr.has_primary(new_seq),
            "seed={SEED:#x} case={case} new_seq={new_seq}: has_primary must be true"
        );
        assert!(
            !seqr.is_slot_missing(new_seq),
            "seed={SEED:#x} case={case} new_seq={new_seq}: slot must not be missing"
        );

        // 2. Duplicate push_primary for the same seq must return false.
        assert!(
            !seqr.push_primary(new_seq, &fec_payload),
            "seed={SEED:#x} case={case} new_seq={new_seq}: duplicate push_primary must be rejected"
        );

        // 3. Stale/delayed primary from an older 256-slot epoch MUST NOT clobber newer primary.
        assert!(
            !seqr.push_primary(old_seq, &fec_payload),
            "seed={SEED:#x} case={case} new_seq={new_seq} old_seq={old_seq}: older epoch primary clobbered newer primary"
        );
        assert!(
            seqr.has_primary(new_seq),
            "seed={SEED:#x} case={case} new_seq={new_seq} old_seq={old_seq}: newer primary lost after stale push"
        );

        // 4. FEC for same seq, older epoch, OR even future epoch MUST NOT downgrade an unconsumed primary.
        for &(cand_seq, label) in &[
            (new_seq, "same"),
            (old_seq, "older"),
            (future_seq, "future"),
        ] {
            assert!(
                !seqr.try_heal_with_fec(cand_seq, &fec_payload),
                "seed={SEED:#x} case={case} new_seq={new_seq} cand_seq={cand_seq} ({label}): FEC downgraded unconsumed primary"
            );
            assert!(
                seqr.has_primary(new_seq),
                "seed={SEED:#x} case={case} new_seq={new_seq} cand_seq={cand_seq} ({label}): primary lost after FEC attempt"
            );
        }

        // 5. clear_slot for a different aliased epoch MUST NOT wipe new_seq.
        seqr.clear_slot(old_seq);
        seqr.clear_slot(future_seq);
        assert!(
            seqr.has_primary(new_seq),
            "seed={SEED:#x} case={case} new_seq={new_seq}: clear_slot for aliased epoch wiped live slot"
        );

        // 6. Popping new_seq returns STATUS_PRIMARY_LOSSLESS with all samples strictly finite & bounded.
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let status = seqr.pop_next(new_seq, &mut out);
        assert_eq!(
            status, STATUS_PRIMARY_LOSSLESS,
            "seed={SEED:#x} case={case} new_seq={new_seq}: expected STATUS_PRIMARY_LOSSLESS"
        );
        for (idx, &s) in out.iter().enumerate() {
            assert!(
                s.is_finite() && s.abs() <= 1.0e6,
                "seed={SEED:#x} case={case} new_seq={new_seq} idx={idx}: non-finite or unbounded sample {s}"
            );
        }

        // 7. FEC -> late primary upgrade on next slot (across wraparound).
        let next_seq = new_seq.wrapping_add(1);
        assert!(
            seqr.try_heal_with_fec(next_seq, &fec_payload),
            "seed={SEED:#x} case={case} next_seq={next_seq}: FEC heal on empty slot must succeed"
        );
        assert!(
            !seqr.has_primary(next_seq),
            "seed={SEED:#x} case={case} next_seq={next_seq}: FEC slot must not report has_primary"
        );
        assert!(
            !seqr.try_heal_with_fec(next_seq, &fec_payload),
            "seed={SEED:#x} case={case} next_seq={next_seq}: duplicate FEC must be rejected"
        );
        if rng.next_bool() {
            // Late primary upgrades FEC slot.
            assert!(
                seqr.push_primary(next_seq, &primary_payload),
                "seed={SEED:#x} case={case} next_seq={next_seq}: late primary must upgrade FEC slot"
            );
            let st = seqr.pop_next(next_seq, &mut out);
            assert_eq!(st, STATUS_PRIMARY_LOSSLESS);
        } else {
            // Pop FEC directly.
            let st = seqr.pop_next(next_seq, &mut out);
            assert_eq!(st, STATUS_HEALED_BY_FEC);
        }
        assert!(
            out.iter().all(|s| s.is_finite() && s.abs() <= 1.0e6),
            "seed={SEED:#x} case={case}: popped FEC/upgraded frame had non-finite sample"
        );

        // 8. Missing slot PLC + finalize_external_frame with non-finite input stays finite.
        let missing_seq = next_seq.wrapping_add(1);
        let st_plc = seqr.pop_next(missing_seq, &mut out);
        assert_eq!(st_plc, STATUS_EMPTY);
        assert!(
            out.iter().all(|s| s.is_finite() && s.abs() <= 1.0e6),
            "seed={SEED:#x} case={case}: PLC output had non-finite sample"
        );

        let mut ext = fill_subframe_f32(&mut rng, true);
        seqr.finalize_external_frame(&mut ext, rng.next_bool());
        assert!(
            ext.iter().all(|s| s.is_finite() && s.abs() <= 1.0e6),
            "seed={SEED:#x} case={case}: finalize_external_frame left non-finite sample"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 2: FeedbackReplayWindow & feedback_is_replay u32 wraparound
// Covers: BUG-PROTO-03, bh_w3_bug7
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ReplayOracle {
    initialized: bool,
    max_seq: u32,
    accepted: std::collections::HashSet<u32>,
}

impl ReplayOracle {
    fn check_and_accept(&mut self, authenticated: bool, seq: u32) -> bool {
        if !authenticated {
            return true;
        }
        if seq == 0 {
            return false;
        }
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.accepted.insert(seq);
            return true;
        }
        let diff = seq.wrapping_sub(self.max_seq) as i32;
        if diff > 0 {
            self.max_seq = seq;
            // Prune entries now >= 64 behind max_seq.
            let max_s = self.max_seq;
            self.accepted.retain(|&s| max_s.wrapping_sub(s) < 64);
            self.accepted.insert(seq);
            true
        } else {
            let delta = self.max_seq.wrapping_sub(seq);
            if delta < 64 && !self.accepted.contains(&seq) {
                self.accepted.insert(seq);
                true
            } else {
                false
            }
        }
    }
}

#[test]
fn prop_feedback_replay_window_and_is_replay_u32_wraparound() {
    const SEED: u64 = 0x5E02_C0DE_0002_0002;
    const CASES: usize = 2_000;
    let mut rng = Rng::from_seed(SEED);

    for case in 0..CASES {
        let mut win = FeedbackReplayWindow::default();
        let mut oracle = ReplayOracle::default();

        // Choose base near critical u32 boundaries.
        let base: u32 = match case % 5 {
            0 => u32::MAX.wrapping_sub(rng.next_u8() as u32),
            1 => rng.next_u8() as u32,
            2 => (i32::MAX as u32).wrapping_sub(32).wrapping_add(rng.next_u8() as u32 % 64),
            3 => 1,
            _ => rng.next_u32(),
        };

        // Run a sequence of 32 mixed arrivals per case (forward, reorder within 63, stale >= 64, dup, seq=0).
        let mut last_seq = 0u32;
        for step in 0..32usize {
            let authenticated = !rng.next_u8().is_multiple_of(8);
            let seq: u32 = match rng.next_u8() % 7 {
                0 => 0, // reserved
                1 => base.wrapping_add(step as u32),
                2 => base.wrapping_add(rng.next_u8() as u32 % 63),
                3 => base.wrapping_sub(rng.next_u8() as u32 % 63),
                4 => base.wrapping_sub(64 + (rng.next_u8() as u32)),
                5 => base.wrapping_add(64 + (rng.next_u16() as u32)),
                _ => last_seq, // duplicate
            };

            let got = win.check_and_accept(authenticated, seq);
            let exp = oracle.check_and_accept(authenticated, seq);
            assert_eq!(
                got, exp,
                "seed={SEED:#x} case={case} step={step} base={base} auth={authenticated} seq={seq}: window diverged from oracle"
            );

            // Check feedback_is_replay contract on the exact same (auth, seq, last_seq).
            let got_replay = feedback_is_replay(authenticated, seq, last_seq);
            let exp_replay = if !authenticated {
                false
            } else if seq == 0 {
                true
            } else {
                last_seq != 0 && (seq.wrapping_sub(last_seq) as i32) <= 0
            };
            assert_eq!(
                got_replay, exp_replay,
                "seed={SEED:#x} case={case} step={step} auth={authenticated} seq={seq} last_seq={last_seq}: feedback_is_replay mismatch"
            );

            if authenticated && !got_replay {
                last_seq = seq;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Property 3: Wire AEAD roundtrip, bit-flip tamper, trailing bytes, salt rotation
// Covers: bh_w3_bug2, BUG-PROTO-04, HYP-PROTO-03
// ---------------------------------------------------------------------------

#[test]
fn prop_wire_aead_roundtrip_tamper_and_trailing_bytes_rejected() {
    const SEED: u64 = 0x5E03_C0DE_0003_0003;
    const CASES: usize = 1_200;
    let mut rng = Rng::from_seed(SEED);

    // Derive two keys once (PBKDF2-65536 is intentionally slow) and rotate salts per case.
    let mut key = SessionKey::from_pin("8492");
    let wrong_key = SessionKey::from_pin("1337");
    let key_clone = key.clone();

    let modes = [
        CodecMode::StudioLosslessLpc,
        CodecMode::RawPcm16,
        CodecMode::CompressedLowDelay,
        CodecMode::SilenceHeartbeat,
        CodecMode::OpusRld,
    ];

    for case in 0..CASES {
        let mode = modes[rng.gen_range_usize(0, modes.len())];
        let subframe_count = if mode == CodecMode::SilenceHeartbeat {
            rng.next_u8() % 5 // 0..=4 valid for SilenceHeartbeat
        } else {
            1 + (rng.next_u8() % 4) // 1..=4 valid for audio
        };
        let encrypted = rng.next_bool();
        let max_payload = if encrypted {
            MAX_ENCRYPTED_PAYLOAD_LEN
        } else {
            MAX_SAFE_UDP_PAYLOAD - HEADER_LEN
        };

        let p_len = rng.gen_range_usize(0, (max_payload / 2).max(1) + 1);
        let rem1 = max_payload - p_len;
        let f1_len = rng.gen_range_usize(0, (rem1 / 2).max(1) + 1).min(rem1);
        let rem2 = rem1 - f1_len;
        let f2_len = rng.gen_range_usize(0, (rem2 / 2).max(1) + 1).min(rem2);

        let mut primary = vec![0u8; p_len];
        let mut fec1 = vec![0u8; f1_len];
        let mut fec2 = vec![0u8; f2_len];
        rng.fill_bytes(&mut primary);
        rng.fill_bytes(&mut fec1);
        rng.fill_bytes(&mut fec2);

        let hdr = WireHeader {
            mode,
            subframe_count,
            encrypted,
            sequence: rng.next_u16(),
            tx_timestamp_us: rng.next_u32(),
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: rng.next_u8(),
            stream_id: rng.next_u8(),
            header_crc16: 0,
        };

        let mut wire = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let len = if encrypted {
            pack_datagram_with_key(hdr, &primary, &fec1, &fec2, Some(&key), &mut wire)
                .unwrap_or_else(|e| {
                    panic!(
                        "seed={SEED:#x} case={case} p={p_len} f1={f1_len} f2={f2_len}: pack failed: {e:?}"
                    )
                })
        } else {
            pack_datagram(hdr, &primary, &fec1, &fec2, &mut wire).unwrap_or_else(|e| {
                panic!(
                    "seed={SEED:#x} case={case} p={p_len} f1={f1_len} f2={f2_len}: unencrypted pack failed: {e:?}"
                )
            })
        };

        let expected_len = HEADER_LEN + p_len + f1_len + f2_len + if encrypted { MAC_TAG_LEN } else { 0 };
        assert_eq!(len, expected_len, "seed={SEED:#x} case={case}: packed length mismatch");

        // 1. Exact roundtrip.
        let mut rx = wire[..len].to_vec();
        let parsed = ParsedPacket::parse_and_decrypt(
            &mut rx,
            if encrypted { Some(&key) } else { None },
        )
        .unwrap_or_else(|e| panic!("seed={SEED:#x} case={case}: valid packet rejected: {e:?}"));
        assert_eq!(parsed.header.mode, mode);
        assert_eq!(parsed.header.subframe_count, subframe_count);
        assert_eq!(parsed.header.encrypted, encrypted);
        assert_eq!(parsed.header.sequence, hdr.sequence);
        assert_eq!(parsed.header.tx_timestamp_us, hdr.tx_timestamp_us);
        assert_eq!(parsed.header.host_volume, hdr.host_volume);
        assert_eq!(parsed.header.stream_id, hdr.stream_id);
        assert_eq!(parsed.primary_payload, primary.as_slice());
        assert_eq!(parsed.fec_n1_payload, fec1.as_slice());
        assert_eq!(parsed.fec_n2_payload, fec2.as_slice());

        // 2. Trailing unauthenticated bytes MUST be rejected.
        let extra = 1 + (rng.next_u8() as usize % 8);
        let mut with_trailing = Vec::with_capacity(len + extra);
        with_trailing.extend_from_slice(&wire[..len]);
        with_trailing.resize(len + extra, rng.next_u8());
        let trailing_res = ParsedPacket::parse_and_decrypt(
            &mut with_trailing,
            if encrypted { Some(&key) } else { None },
        );
        assert!(
            matches!(
                trailing_res,
                Err(WireError::PayloadLengthMismatch | WireError::PacketExceedsMtu)
            ),
            "seed={SEED:#x} case={case} len={len} extra={extra}: trailing bytes not rejected"
        );

        // 3. Encrypted tamper rejection: bit-flip at a random byte anywhere in [0..len].
        if encrypted {
            let flip_idx = rng.gen_range_usize(0, len);
            let flip_mask = 1u8 << (rng.next_u8() % 8);
            let mut tampered = wire[..len].to_vec();
            tampered[flip_idx] ^= flip_mask;
            assert!(
                ParsedPacket::parse_and_decrypt(&mut tampered, Some(&key)).is_err(),
                "seed={SEED:#x} case={case} flip_idx={flip_idx} mask={flip_mask:#04x}: tampered encrypted packet accepted"
            );

            // Wrong key and missing key must fail AuthenticationFailed.
            let mut wrong_rx = wire[..len].to_vec();
            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut wrong_rx, Some(&wrong_key)).err(),
                Some(WireError::AuthenticationFailed)
            );
            let mut no_key_rx = wire[..len].to_vec();
            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut no_key_rx, None).err(),
                Some(WireError::AuthenticationFailed)
            );

            // Salt rotation must change salt, preserve key identity, and still decrypt with key_clone.
            if case % 8 == 0 {
                let old_salt = key.session_salt();
                key.rotate_session_salt();
                assert_ne!(
                    key.session_salt(),
                    old_salt,
                    "seed={SEED:#x} case={case}: rotate_session_salt did not change salt"
                );
                assert_eq!(key, key_clone);

                let mut wire2 = [0u8; MAX_SAFE_UDP_PAYLOAD];
                let len2 = pack_datagram_with_key(hdr, &primary, &fec1, &fec2, Some(&key), &mut wire2)
                    .expect("repack after salt rotation");
                assert_eq!(len2, len);
                let salt_off = HEADER_LEN + p_len + f1_len + f2_len;
                assert_ne!(
                    &wire[salt_off..salt_off + NONCE_SALT_LEN],
                    &wire2[salt_off..salt_off + NONCE_SALT_LEN]
                );
                let mut rx2 = wire2[..len2].to_vec();
                let parsed2 = ParsedPacket::parse_and_decrypt(&mut rx2, Some(&key_clone))
                    .expect("decrypt with rotated salt");
                assert_eq!(parsed2.primary_payload, primary.as_slice());
            }
        } else {
            // Unencrypted packet must be rejected when receiver expects a session key.
            let mut key_rx = wire[..len].to_vec();
            assert_eq!(
                ParsedPacket::parse_and_decrypt(&mut key_rx, Some(&key)).err(),
                Some(WireError::AuthenticationFailed)
            );
        }

        // 4. Invalid subframe_count (> 4 or 0 for non-heartbeat) must be rejected on pack.
        if case % 5 == 0 {
            let mut bad_hdr = hdr;
            bad_hdr.subframe_count = if mode != CodecMode::SilenceHeartbeat && rng.next_bool() {
                0
            } else {
                5 + (rng.next_u8() % 3)
            };
            assert_eq!(
                pack_datagram_with_key(bad_hdr, &primary, &fec1, &fec2, None, &mut wire),
                Err(WireError::InvalidSubframeCount),
                "seed={SEED:#x} case={case} sf={}: invalid subframe_count accepted",
                bad_hdr.subframe_count
            );
        }
    }
    let _ = AEAD_TAG_LEN;
}

// ---------------------------------------------------------------------------
// Property 4: LPC lossless & PCM24 bit-exact roundtrip + FEC/RED finiteness
// ---------------------------------------------------------------------------

#[test]
fn prop_lpc_lossless_and_pcm24_bit_exact_roundtrip() {
    const SEED: u64 = 0x5E04_C0DE_0004_0004;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    let mut enc16 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut dec16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut enc24 = [0u8; MAX_LOSSLESS_PCM24_BYTES];
    let mut dec24 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut enc_red = [0u8; MAX_LPC_RED_BYTES];
    let mut dec_red = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut enc_fec = [0u8; ADPCM_FEC_BYTES];
    let mut dec_fec = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    for case in 0..CASES {
        // Build diverse stereo i16 waveforms: noise, rails, impulses, silence, DC steps, correlated/anti-correlated.
        let mut pcm16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        let kind = case % 8;
        match kind {
            0 => {
                // Uniform full-range i16 white noise
                for s in pcm16.iter_mut() {
                    *s = rng.next_u16() as i16;
                }
            }
            1 => {
                // Alternating full-scale rails (+32767 / -32768)
                let flip = rng.next_bool();
                for (i, s) in pcm16.iter_mut().enumerate() {
                    *s = if ((i & 1) == 0) ^ flip {
                        i16::MAX
                    } else {
                        i16::MIN
                    };
                }
            }
            2 => {
                // Sparse high-amplitude impulse in silence
                let idx = rng.gen_range_usize(0, SUBFRAME_STEREO_SAMPLES);
                pcm16[idx] = if rng.next_bool() { i16::MAX } else { i16::MIN };
            }
            3 => {
                // Digital silence
            }
            4 => {
                // DC step halfway through subframe
                let v1 = rng.next_u16() as i16;
                let v2 = rng.next_u16() as i16;
                let split = rng.gen_range_usize(0, SUBFRAME_STEREO_SAMPLES);
                for (i, s) in pcm16.iter_mut().enumerate() {
                    *s = if i < split { v1 } else { v2 };
                }
            }
            5 => {
                // Correlated stereo sine (L == R)
                let freq = 0.01 + rng.next_f32_unit() * 0.4;
                let amp = rng.next_f32_unit() * 32767.0;
                for f in 0..SUBFRAME_FRAMES {
                    let v = ((TAU * freq * (f as f32)).sin() * amp).round() as i16;
                    pcm16[f * 2] = v;
                    pcm16[f * 2 + 1] = v;
                }
            }
            6 => {
                // Anti-correlated stereo (L == -R)
                for f in 0..SUBFRAME_FRAMES {
                    let v = rng.gen_range_i16(-32767, 32767);
                    pcm16[f * 2] = v;
                    pcm16[f * 2 + 1] = -v;
                }
            }
            _ => {
                // Small-amplitude residual + occasional spike
                for s in pcm16.iter_mut() {
                    *s = if rng.next_u8().is_multiple_of(32) {
                        rng.next_u16() as i16
                    } else {
                        rng.gen_range_i16(-64, 64)
                    };
                }
            }
        }

        // 1. 16-bit LPC lossless MUST be 100% bit-exact.
        let len16 = encode_lossless_subframe(&pcm16, &mut enc16);
        assert!(
            (1..=MAX_LOSSLESS_SUBFRAME_BYTES).contains(&len16),
            "seed={SEED:#x} case={case} kind={kind}: invalid len16={len16}"
        );
        decode_lossless_subframe(&enc16[..len16], &mut dec16).unwrap_or_else(|e| {
            panic!("seed={SEED:#x} case={case} kind={kind}: decode_lossless_subframe failed: {e}")
        });
        assert_eq!(
            dec16, pcm16,
            "seed={SEED:#x} case={case} kind={kind}: 16-bit lossless roundtrip not bit-exact"
        );

        // 2. 24-bit PCM lossless roundtrip (including full-scale ±1.0, 24-bit precision, and non-finite inputs).
        let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let inject_non_finite = (case % 10) == 9;
        for (i, slot) in pcm_f32.iter_mut().enumerate() {
            if inject_non_finite && (i % 17 == 0) {
                *slot = rng.next_maybe_non_finite_f32();
            } else if case % 6 == 0 {
                // Exact 24-bit integer multiples
                let s24 = ((rng.next_u32() & 0x00FF_FFFF) as i32) - 8_388_608;
                *slot = (s24 as f32) / 8_388_608.0;
            } else {
                *slot = (pcm16[i] as f32) / 32_768.0 + (rng.next_f32_signed() * 1.0e-5);
            }
        }
        let len24 = encode_lossless_pcm24_subframe(&pcm_f32, &mut enc24);
        assert!(
            (1..=MAX_LOSSLESS_PCM24_BYTES).contains(&len24),
            "seed={SEED:#x} case={case}: invalid len24={len24}"
        );
        if decode_lossless_pcm24_to_f32(&enc24[..len24], &mut dec24) {
            // Decoded via 24-bit path.
        } else {
            // Zero-LSB optimization fell back to 16-bit lossless frame.
            decode_lossless_subframe(&enc24[..len24], &mut dec16).unwrap_or_else(|e| {
                panic!("seed={SEED:#x} case={case}: pcm24 fallback decode failed: {e}")
            });
            for i in 0..SUBFRAME_STEREO_SAMPLES {
                dec24[i] = (dec16[i] as f32) / 32_768.0;
            }
        }
        for i in 0..SUBFRAME_STEREO_SAMPLES {
            assert!(
                dec24[i].is_finite() && dec24[i].abs() <= 1.0,
                "seed={SEED:#x} case={case} idx={i}: pcm24 decoded non-finite/out-of-range {}",
                dec24[i]
            );
            if pcm_f32[i].is_finite() {
                let expected_s24 = (pcm_f32[i].clamp(-1.0, 1.0) * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                let expected_f32 = (expected_s24 as f32) / 8_388_608.0;
                assert_eq!(
                    dec24[i].to_bits(),
                    expected_f32.to_bits(),
                    "seed={SEED:#x} case={case} idx={i}: pcm24 not bit-exact (got={}, exp={})",
                    dec24[i],
                    expected_f32
                );
            }
        }

        // 3. LPC-RED & IMA-ADPCM FEC encode/decode always produce finite bounded output.
        let red_budget = if rng.next_bool() {
            MAX_LPC_RED_BYTES
        } else {
            240
        };
        if let Some(len_red) = encode_lpc_red_subframe(&pcm16, Some(&enc16[..len16]), red_budget, &mut enc_red) {
            assert!(
                decode_lpc_red_to_f32(&enc_red[..len_red], &mut dec_red),
                "seed={SEED:#x} case={case}: decode_lpc_red_to_f32 failed"
            );
            assert!(
                dec_red.iter().all(|s| s.is_finite() && s.abs() <= 1.05),
                "seed={SEED:#x} case={case}: LPC-RED decoded non-finite/out-of-bounds"
            );
        }

        encode_fec_subframe(&pcm16, &mut enc_fec);
        decode_fec_subframe_to_f32(&enc_fec, &mut dec_fec);
        assert!(
            dec_fec.iter().all(|s| s.is_finite() && s.abs() <= 1.05),
            "seed={SEED:#x} case={case}: IMA-ADPCM FEC decoded non-finite/out-of-bounds"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 5: Opus codec non-finite sanitization, PLC, seq gating & reset_state
// Covers: HYP-PROTO-02, quick-win reset_state
// ---------------------------------------------------------------------------

#[test]
fn prop_opus_codec_non_finite_sanitized_and_reset_state_clean() {
    const SEED: u64 = 0x5E05_C0DE_0005_0005;
    const CASES: usize = 1_000;
    let mut rng = Rng::from_seed(SEED);

    let mut enc = OpusStreamEncoder::new(256).expect("OpusStreamEncoder::new");
    let mut dec = OpusStreamDecoder::new().expect("OpusStreamDecoder::new");
    let mut encoded = [0u8; MAX_OPUS_SUBFRAME_BYTES];
    let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    let bitrates = [96u16, 160, 256, 320, 510];
    let mut seq: u16 = u16::MAX.wrapping_sub(32); // cross u16::MAX early

    for case in 0..CASES {
        let kbps = bitrates[rng.gen_range_usize(0, bitrates.len())];
        let bundle_sf = [1u8, 2, 4][rng.gen_range_usize(0, 3)];
        let inject_bad = (case % 3) == 0;
        let input = fill_subframe_f32(&mut rng, inject_bad);

        let written = enc
            .encode_subframe_f32_for_bundle(&input, kbps, bundle_sf, &mut encoded)
            .unwrap_or_else(|| {
                panic!(
                    "seed={SEED:#x} case={case} kbps={kbps} sf={bundle_sf}: encode_subframe_f32_for_bundle returned None"
                )
            });
        assert!(
            (2..=MAX_OPUS_SUBFRAME_BYTES).contains(&written) && encoded[0] == TAG_OPUS_RLD,
            "seed={SEED:#x} case={case}: invalid opus packet len={written} tag={:#x}",
            encoded[0]
        );

        let action = rng.next_u8() % 10;
        if action == 0 {
            // Exercise PLC path on a dropped sequence.
            let ok = dec.decode_plc(seq, &mut decoded);
            assert!(ok, "seed={SEED:#x} case={case} seq={seq}: decode_plc failed");
            assert!(
                decoded.iter().all(|s| s.is_finite() && s.abs() <= 1.0e6),
                "seed={SEED:#x} case={case} seq={seq}: decode_plc produced non-finite sample"
            );
            // Duplicate PLC at same seq must be rejected.
            assert!(
                !dec.decode_plc(seq, &mut decoded),
                "seed={SEED:#x} case={case} seq={seq}: duplicate decode_plc must be rejected"
            );
        } else {
            let ok = dec.decode_subframe_at_seq(seq, &encoded[..written], &mut decoded);
            assert!(
                ok,
                "seed={SEED:#x} case={case} seq={seq}: decode_subframe_at_seq failed"
            );
            assert!(
                decoded.iter().all(|s| s.is_finite() && s.abs() <= 1.0e6),
                "seed={SEED:#x} case={case} seq={seq}: decoded frame had non-finite sample"
            );
            // Duplicate or stale seq must be rejected without corrupting state.
            assert!(
                !dec.decode_subframe_at_seq(seq, &encoded[..written], &mut decoded),
                "seed={SEED:#x} case={case} seq={seq}: duplicate decode_subframe_at_seq must be rejected"
            );
        }

        // Periodically exercise zero-alloc reset_state() on encoder and reset() on decoder.
        if case % 50 == 49 {
            assert!(
                enc.reset_state(),
                "seed={SEED:#x} case={case}: OpusStreamEncoder::reset_state failed"
            );
            assert!(
                dec.reset(),
                "seed={SEED:#x} case={case}: OpusStreamDecoder::reset failed"
            );
            // Immediately verify clean resumption after reset_state().
            let clean = fill_subframe_f32(&mut rng, false);
            let w2 = enc
                .encode_subframe_f32(&clean, kbps, &mut encoded)
                .expect("encode after reset_state");
            seq = seq.wrapping_add(1);
            assert!(
                dec.decode_subframe_at_seq(seq, &encoded[..w2], &mut decoded),
                "seed={SEED:#x} case={case}: decode after reset_state failed"
            );
            assert!(
                decoded.iter().all(|s| s.is_finite()),
                "seed={SEED:#x} case={case}: non-finite output after reset_state"
            );
        }

        seq = seq.wrapping_add(1);
    }
}

// ---------------------------------------------------------------------------
// Property 6: BurstDecouplerRing odd push/pop & request_clear stereo alignment
// Covers: bh_w3_bug3
// ---------------------------------------------------------------------------

#[test]
fn prop_dsp_burst_ring_odd_push_pop_and_clear_stereo_aligned() {
    const SEED: u64 = 0x5E06_C0DE_0006_0006;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    let ring = BurstDecouplerRing::new();
    let mut dither_rng = 0x1234_5678u32;

    for case in 0..CASES {
        let op = rng.next_u8() % 10;
        if op < 5 {
            // Push arbitrary length (including odd lengths: 1, 3, 5, ..., 513).
            let len = rng.gen_range_usize(1, 514);
            let mut buf = vec![0.0f32; len];
            // Tag Left channel positive (+1.0) and Right channel negative (-1.0).
            for (i, slot) in buf.iter_mut().enumerate() {
                *slot = if i % 2 == 0 { 0.75 } else { -0.75 };
            }
            let written = ring.push_samples(&buf);
            assert_eq!(
                written % 2,
                0,
                "seed={SEED:#x} case={case} len={len}: push_samples returned odd count {written}"
            );
            assert!(written <= len);
        } else if op < 9 {
            // Pop arbitrary length (including odd lengths: 1, 3, ..., 513).
            let len = rng.gen_range_usize(1, 514);
            let mut out = vec![99.0f32; len];
            let avail_before = ring.available_samples();
            assert_eq!(
                avail_before % 2,
                0,
                "seed={SEED:#x} case={case}: available_samples was odd ({avail_before})"
            );
            let full_hit = ring.pop_exact_or_dither(&mut out, &mut dither_rng);
            assert!(
                out.iter().all(|s| s.is_finite()),
                "seed={SEED:#x} case={case} len={len}: pop produced non-finite sample"
            );
            // Trailing odd element must be zeroed on full/partial hit, or comfort-dithered on empty underrun.
            if len % 2 == 1 {
                if full_hit {
                    assert_eq!(
                        out[len - 1],
                        0.0,
                        "seed={SEED:#x} case={case} len={len}: trailing odd slot not zeroed on full hit"
                    );
                } else {
                    assert!(
                        out[len - 1].abs() <= 1.0e-3,
                        "seed={SEED:#x} case={case} len={len}: trailing odd slot out of dither range ({})",
                        out[len - 1]
                    );
                }
            }
            // On a full hit of >= 2 samples, verify L >= 0 and R <= 0 (recovery fade scales by [0, 1], never flips sign).
            if full_hit && len >= 2 {
                let even_len = len & !1;
                for frame in 0..(even_len / 2) {
                    let l = out[frame * 2];
                    let r = out[frame * 2 + 1];
                    assert!(
                        l >= 0.0 && r <= 0.0,
                        "seed={SEED:#x} case={case} len={len} frame={frame}: stereo L/R swapped or corrupted (L={l}, R={r})"
                    );
                }
            }
        } else if rng.next_bool() {
            ring.request_clear();
            assert_eq!(
                ring.available_samples(),
                0,
                "seed={SEED:#x} case={case}: available_samples must be 0 immediately after request_clear"
            );
        } else {
            ring.clear_when_quiescent();
            assert_eq!(
                ring.available_samples(),
                0,
                "seed={SEED:#x} case={case}: available_samples must be 0 after clear_when_quiescent"
            );
        }

        let avail = ring.available_samples();
        assert_eq!(
            avail % 2,
            0,
            "seed={SEED:#x} case={case}: available_samples became odd ({avail})"
        );
        assert!(
            avail <= ring.capacity_samples(),
            "seed={SEED:#x} case={case}: available_samples ({avail}) exceeded capacity ({})",
            ring.capacity_samples()
        );
    }
}

// ---------------------------------------------------------------------------
// Property 7: Resampler, Limiter, soft_limit, ClockLoop, and ChannelRoles
// Covers: bh_w3_bug5, bh_w3_bug6, bh_w3_bug8
// ---------------------------------------------------------------------------

#[test]
fn prop_dsp_resampler_limiter_clock_loop_and_channel_roles_always_finite() {
    const SEED: u64 = 0x5E07_C0DE_0007_0007;
    const CASES: usize = 1_200;
    let mut rng = Rng::from_seed(SEED);

    let rates = [8_000u32, 16_000, 44_100, 48_000, 88_200, 96_000, 192_000];
    let roles = [
        ChannelRole::Stereo,
        ChannelRole::LeftMono,
        ChannelRole::RightMono,
        ChannelRole::CenterDialogue,
        ChannelRole::SurroundAmbient,
    ];

    let mut resampler = ClockDriftResampler::new();
    let mut limiter = TruePeakLimiter::new(0.0);
    let mut blender = ChannelRoleBlender::new();

    for case in 0..CASES {
        // 1. Resampler across arbitrary sample-rate pairs & extreme/non-finite inputs.
        if case % 20 == 0 {
            let in_r = rates[rng.gen_range_usize(0, rates.len())];
            let out_r = rates[rng.gen_range_usize(0, rates.len())];
            resampler.set_sample_rates(in_r, out_r);
            resampler.set_low_jitter_fast_acq(rng.next_bool());
        }

        // Feed clock loop with arbitrary queue observations including NaN/Inf/spikes.
        let q_obs = if case % 7 == 0 {
            rng.next_maybe_non_finite_f32()
        } else {
            rng.next_f32_unit() * 40.0
        };
        let target = if case % 11 == 0 {
            rng.next_maybe_non_finite_f32()
        } else {
            2.0 + rng.next_f32_unit() * 12.0
        };
        resampler.update_clock_loop(q_obs, target);
        assert!(
            resampler.ratio.is_finite() && resampler.ratio > 0.0,
            "seed={SEED:#x} case={case}: resampler.ratio corrupted ({})",
            resampler.ratio
        );
        let rel = resampler.ratio / resampler.base_ratio;
        // Steady-state drift authority is [-600 ppm, +600 ppm], with sustained excess drain up to +1100 ppm.
        assert!(
            (0.999_39..=1.001_11).contains(&rel),
            "seed={SEED:#x} case={case}: resampler ratio drift out of bounds (rel={rel})"
        );

        let out_frames = rng.gen_range_usize(1, 64);
        let needed_in = resampler.needed_input_frames(out_frames);
        let mut in_buf = vec![0.0f32; needed_in * 2];
        for s in in_buf.iter_mut() {
            *s = if case % 4 == 0 && rng.next_u8().is_multiple_of(8) {
                rng.next_maybe_non_finite_f32()
            } else {
                rng.next_f32_signed() * 1.5
            };
        }
        let mut out_buf = vec![0.0f32; out_frames * 2];
        let produced = resampler.process_pull(&in_buf, &mut out_buf);
        assert_eq!(produced, out_frames);
        assert!(
            out_buf.iter().all(|s| s.is_finite()),
            "seed={SEED:#x} case={case}: resampler process_pull emitted non-finite sample"
        );

        // 2. ClockDriftResampler dedicated ±600 ppm clamp check on single-window extreme spike.
        if case % 60 == 0 {
            let mut clk = ClockDriftResampler::new();
            let spike_sign = if rng.next_bool() { 100.0f32 } else { -100.0f32 };
            for _ in 0..200 {
                clk.update_clock_loop(spike_sign, 4.0);
            }
            let drift_ppm = (clk.ratio - clk.base_ratio) / clk.base_ratio * 1_000_000.0;
            assert!(
                drift_ppm.abs() <= 600.1,
                "seed={SEED:#x} case={case}: single-window clock drift exceeded ±600 ppm ({drift_ppm})"
            );
        }

        // 3. TruePeakLimiter with arbitrary gain_db (including NaN/Inf/extreme) + extreme inputs.
        let gain_db = if case % 9 == 0 {
            rng.next_maybe_non_finite_f32()
        } else {
            rng.next_f32_signed() * 30.0
        };
        limiter.set_gain_db(gain_db);
        let mut lim_buf = fill_subframe_f32(&mut rng, true);
        limiter.process_in_place(&mut lim_buf);
        assert!(
            lim_buf.iter().all(|s| s.is_finite()),
            "seed={SEED:#x} case={case} gain_db={gain_db}: TruePeakLimiter emitted non-finite sample"
        );

        // 4. soft_limit_post_resample: bit-transparent <= 0.988, strictly < 0.999 for finite, 0.0 for non-finite.
        let mut soft_buf = fill_subframe_f32(&mut rng, true);
        let soft_orig = soft_buf;
        soft_limit_post_resample(&mut soft_buf);
        for (i, (&orig, &out)) in soft_orig.iter().zip(soft_buf.iter()).enumerate() {
            assert!(
                out.is_finite() && out.abs() <= 0.999,
                "seed={SEED:#x} case={case} idx={i} orig={orig}: soft_limit out-of-bounds {out}"
            );
            if !orig.is_finite() {
                assert_eq!(out, 0.0);
            } else if orig.abs() <= 0.988 {
                assert_eq!(
                    out.to_bits(),
                    orig.to_bits(),
                    "seed={SEED:#x} case={case} idx={i}: soft_limit altered bit-transparent sample {orig} -> {out}"
                );
            }
        }

        // 5. ChannelRole & ChannelRoleBlender always finite and algebraically exact.
        let role = roles[rng.gen_range_usize(0, roles.len())];
        let mut role_buf = fill_subframe_f32(&mut rng, true);
        let role_orig = role_buf;
        role.apply_in_place(&mut role_buf);
        assert!(
            role_buf.iter().all(|s| s.is_finite()),
            "seed={SEED:#x} case={case} role={role:?}: ChannelRole::apply_in_place emitted non-finite"
        );
        // Check algebraic identity on first stereo pair when both inputs are normal finite values.
        if role_orig[0].is_finite()
            && role_orig[1].is_finite()
            && role_orig[0].abs() <= 1.0
            && role_orig[1].abs() <= 1.0
        {
            match role {
                ChannelRole::Stereo => {
                    assert_eq!(role_buf[0], role_orig[0]);
                    assert_eq!(role_buf[1], role_orig[1]);
                }
                ChannelRole::LeftMono => {
                    assert_eq!(role_buf[0], role_orig[0]);
                    assert_eq!(role_buf[1], role_orig[0]);
                }
                ChannelRole::RightMono => {
                    assert_eq!(role_buf[0], role_orig[1]);
                    assert_eq!(role_buf[1], role_orig[1]);
                }
                ChannelRole::CenterDialogue => {
                    let mid = (role_orig[0] + role_orig[1]) * 0.5;
                    assert!((role_buf[0] - mid).abs() < 1e-6);
                    assert!((role_buf[1] - mid).abs() < 1e-6);
                }
                ChannelRole::SurroundAmbient => {
                    let side = (role_orig[0] - role_orig[1]) * 0.5;
                    assert!((role_buf[0] - side).abs() < 1e-6);
                    assert!((role_buf[1] + side).abs() < 1e-6);
                }
            }
        }

        let mut blend_buf = fill_subframe_f32(&mut rng, true);
        blender.process_in_place(role, &mut blend_buf);
        assert!(
            blend_buf.iter().all(|s| s.is_finite()),
            "seed={SEED:#x} case={case} role={role:?}: ChannelRoleBlender emitted non-finite"
        );
    }
}

// ---------------------------------------------------------------------------
// Property 8: CRC-16-CCITT error detection & LatencySonar chirp invariants
// ---------------------------------------------------------------------------

#[test]
fn prop_crc16_and_latency_sonar_chirp_invariants() {
    const SEED: u64 = 0x5E08_C0DE_0008_0008;
    const CASES: usize = 1_500;
    let mut rng = Rng::from_seed(SEED);

    for case in 0..CASES {
        // 1. CRC-16-CCITT: deterministic, 1-bit flip and 2-bit flip ALWAYS change CRC.
        let mut hdr16 = [0u8; HEADER_AAD_LEN];
        rng.fill_bytes(&mut hdr16);
        let crc_a = WireHeader::compute_crc16(&hdr16);
        let crc_b = WireHeader::compute_crc16(&hdr16);
        assert_eq!(crc_a, crc_b, "seed={SEED:#x} case={case}: CRC-16 not deterministic");

        // Single-bit flip anywhere in 128 bits.
        let bit1 = rng.gen_range_usize(0, HEADER_AAD_LEN * 8);
        let mut flipped1 = hdr16;
        flipped1[bit1 / 8] ^= 1u8 << (bit1 % 8);
        assert_ne!(
            WireHeader::compute_crc16(&flipped1),
            crc_a,
            "seed={SEED:#x} case={case} bit1={bit1}: 1-bit flip collided in CRC-16"
        );

        // Two-bit flip anywhere in 128 bits.
        let mut bit2 = rng.gen_range_usize(0, HEADER_AAD_LEN * 8);
        if bit2 == bit1 {
            bit2 = (bit1 + 1) % (HEADER_AAD_LEN * 8);
        }
        let mut flipped2 = flipped1;
        flipped2[bit2 / 8] ^= 1u8 << (bit2 % 8);
        assert_ne!(
            WireHeader::compute_crc16(&flipped2),
            crc_a,
            "seed={SEED:#x} case={case} bit1={bit1} bit2={bit2}: 2-bit flip collided in CRC-16"
        );

        // 2. LatencySonar chirp detection vs pure tones, clicks, silence, and DC.
        if case % 4 == 0 {
            // Positive case: injected chirp scaled by gain in [0.25, 1.25] + tiny noise.
            let mut chirp = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            LatencySonar::inject_chirp(&mut chirp);
            let gain = 0.25 + rng.next_f32_unit() * 1.0;
            for s in chirp.iter_mut() {
                *s = *s * gain + rng.next_f32_signed() * 0.01;
            }
            assert!(
                LatencySonar::detect_chirp_return(&chirp),
                "seed={SEED:#x} case={case} gain={gain}: valid sonar chirp not detected"
            );
        } else if case % 4 == 1 {
            // Negative case: pure single-frequency tone (100 Hz .. 12 kHz) must NOT trigger.
            let freq = 100.0 + rng.next_f32_unit() * 11_900.0;
            let phase0 = rng.next_f32_unit() * TAU;
            let amp = 0.2 + rng.next_f32_unit() * 0.75;
            let mut tone = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for i in 0..SUBFRAME_FRAMES {
                let v = (phase0 + TAU * freq * (i as f32) / 48_000.0).sin() * amp;
                tone[i * 2] = v;
                tone[i * 2 + 1] = v;
            }
            assert!(
                !LatencySonar::detect_chirp_return(&tone),
                "seed={SEED:#x} case={case} freq={freq} amp={amp}: pure tone false-triggered sonar detector"
            );
        } else if case % 4 == 2 {
            // Negative case: single-sample click / impulse or DC offset must NOT trigger.
            let mut click = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if rng.next_bool() {
                let pos = rng.gen_range_usize(0, SUBFRAME_FRAMES);
                let amp = if rng.next_bool() { 0.9 } else { -0.9 };
                click[pos * 2] = amp;
                click[pos * 2 + 1] = amp;
            } else {
                let dc = rng.next_f32_signed() * 0.9;
                click.fill(dc);
            }
            assert!(
                !LatencySonar::detect_chirp_return(&click),
                "seed={SEED:#x} case={case}: click or DC false-triggered sonar detector"
            );
        } else {
            // Negative case: silence / low-level floor must NOT trigger.
            let mut quiet = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            for s in quiet.iter_mut() {
                *s = rng.next_f32_signed() * 0.08;
            }
            assert!(
                !LatencySonar::detect_chirp_return(&quiet),
                "seed={SEED:#x} case={case}: quiet noise false-triggered sonar detector"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Property 8 (INV-11): Wire v3 bundled Opus + two RED blobs always fit <= 1380 B MTU
// ---------------------------------------------------------------------------

#[test]
fn prop_wire_v3_bundled_opus_mtu_invariant() {
    const SEED: u64 = 0x5E08_C0DE_0011_0011;
    const CASES: usize = 1_000;
    let mut rng = Rng::from_seed(SEED);

    let key = SessionKey::from_pin("4829");
    let mut enc = OpusStreamEncoder::new(510).expect("OpusStreamEncoder::new");
    let mut hist = OpusRedHistory::new();
    let mut datagram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut encoded_sfs = [[0u8; MAX_OPUS_SUBFRAME_BYTES]; 4];
    let mut sf_lens = [0usize; 4];

    let bitrates = [96u16, 160, 256, 320, 510];
    let strides: [(usize, usize); 4] = [(1, 2), (1, 3), (1, 4), (2, 5)];
    let mut seq: u16 = u16::MAX.wrapping_sub(64);

    for case in 0..CASES {
        let sf = [1u8, 2, 3, 4][rng.gen_range_usize(0, 4)];
        let cap = max_opus_subframe_bytes_for_bundle(sf);
        let encrypted = rng.next_bool();
        let (d1, d2) = strides[rng.gen_range_usize(0, strides.len())];

        let use_worst_case_cap = case % 4 == 0;
        let kbps = bitrates[rng.gen_range_usize(0, bitrates.len())];

        let mut primary = Vec::with_capacity(512);
        for i in 0..sf as usize {
            let len = if use_worst_case_cap {
                encoded_sfs[i][0] = TAG_OPUS_RLD;
                for b in &mut encoded_sfs[i][1..cap] {
                    *b = rng.next_u8();
                }
                cap
            } else {
                let pcm = fill_subframe_f32(&mut rng, case % 9 == 0);
                let w = enc
                    .encode_subframe_f32_for_bundle(&pcm, kbps, sf, &mut encoded_sfs[i])
                    .unwrap_or_else(|| {
                        panic!(
                            "seed={SEED:#x} case={case} sf={sf} kbps={kbps}: encode_subframe_f32_for_bundle returned None"
                        )
                    });
                assert!(
                    w <= cap,
                    "seed={SEED:#x} case={case} sf={sf}: encoded len {w} exceeded bundle cap {cap}"
                );
                w
            };
            sf_lens[i] = len;
            if sf == 1 {
                primary.extend_from_slice(&encoded_sfs[i][..len]);
            } else {
                primary.extend_from_slice(&(len as u16).to_le_bytes());
                primary.extend_from_slice(&encoded_sfs[i][..len]);
            }
        }

        let (fec_n1, fec_n2) = hist.fec_slices_with_strides(d1, d2);
        let hdr = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: sf,
            encrypted,
            sequence: seq,
            tx_timestamp_us: rng.next_u32(),
            primary_len: primary.len() as u16,
            fec_n1_len: fec_n1.len() as u16,
            fec_n2_len: fec_n2.len() as u16,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };

        let packed_len = pack_datagram_with_key(
            hdr,
            &primary,
            fec_n1,
            fec_n2,
            if encrypted { Some(&key) } else { None },
            &mut datagram,
        )
        .unwrap_or_else(|e| {
            panic!(
                "seed={SEED:#x} case={case} sf={sf} cap={cap} enc={encrypted} primary={} n1={} n2={}: pack_datagram_with_key failed: {e:?}",
                primary.len(),
                fec_n1.len(),
                fec_n2.len()
            )
        });
        assert!(
            packed_len <= MAX_SAFE_UDP_PAYLOAD,
            "seed={SEED:#x} case={case} sf={sf}: packed_len={packed_len} > {MAX_SAFE_UDP_PAYLOAD}"
        );

        // Verify wire round-trip and RED blob decodability.
        let mut rx_buf = datagram[..packed_len].to_vec();
        let parsed = ParsedPacket::parse_and_decrypt(
            &mut rx_buf,
            if encrypted { Some(&key) } else { None },
        )
        .unwrap_or_else(|e| {
            panic!("seed={SEED:#x} case={case} sf={sf}: parse_and_decrypt failed: {e:?}")
        });
        assert_eq!(parsed.primary_payload, primary.as_slice());
        if !parsed.fec_n1_payload.is_empty() {
            let mut count = 0usize;
            assert!(
                unpack_opus_red_blob(parsed.fec_n1_payload, |_, _| count += 1),
                "seed={SEED:#x} case={case}: invalid fec_n1 RED blob"
            );
            assert!((1..=4).contains(&count));
        }
        if !parsed.fec_n2_payload.is_empty() {
            let mut count = 0usize;
            assert!(
                unpack_opus_red_blob(parsed.fec_n2_payload, |_, _| count += 1),
                "seed={SEED:#x} case={case}: invalid fec_n2 RED blob"
            );
            assert!((1..=4).contains(&count));
        }

        // Push current packet into RED history for subsequent packets.
        let sf_slices: Vec<&[u8]> = (0..sf as usize).map(|i| &encoded_sfs[i][..sf_lens[i]]).collect();
        hist.push_packet(seq, &sf_slices);
        seq = seq.wrapping_add(u16::from(sf));
    }
}
