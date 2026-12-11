//! Wave 1A (`W1A-SIMS`) empirical validation suite for AudioShare Ultra v1.1:
//! - Legacy v2/v3 wire & feedback mismatch detection
//! - 48 B `ASULCTR3` HMAC-SHA256 security, telemetry roundtrip & replay window
//! - MTU 1380 B boundary & `u16` `TAG_OPUS_RED` stress (>255 B native frames)
//! - Native 5 ms / 10 ms Opus CELT + `u16` `TAG_OPUS_RED` vs PLC loss recovery sim
//! - Adaptive LPC (`TAG_LPC_ADAPTIVE`) bit-exactness + Hybrid Exact/9-bit LPC-RED sim
//! - Studio DSP integration (`vu_peak_lr_packed`, 30 s `AudioSnapshotRing` WAV, `PingChimeGenerator`)
//! - Delayed uplink feedback queue under Wi-Fi congestion & USB profiles

use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::{
    unpack_vu_lr, vu_peak_lr_packed, AudioSnapshotRing, SNAPSHOT_RING_SAMPLES,
};
use audioshare_protocol::lpc_lossless::{
    decode_lossless_subframe, decode_lpc_red_to_f32, encode_lossless_subframe,
    encode_lpc_red_subframe, MAX_LOSSLESS_SUBFRAME_BYTES, TAG_LPC_ADAPTIVE, TAG_LPC_RED,
};
use audioshare_protocol::opus_codec::{
    pack_opus_red_blob, unpack_opus_red_blob, OpusFrameSize, OpusStreamDecoder, OpusStreamEncoder,
    MAX_OPUS_NATIVE_FRAME_BYTES, MAX_OPUS_RED_BYTES, TAG_OPUS_RED, TAG_OPUS_RLD,
};
use audioshare_protocol::sync_and_eq::{ChannelRole, PingChimeGenerator, PING_CHIME_FRAMES};
use audioshare_protocol::wire::{
    is_legacy_v2_feedback, is_legacy_v2_packet, pack_datagram_with_key, ClientFeedbackPacket,
    CodecMode, FeedbackReplayWindow, ParsedPacket, WireError, WireHeader, CONTROL_FEEDBACK_LEN,
    CONTROL_FEEDBACK_MAGIC, CONTROL_FEEDBACK_MAGIC_V2, HEADER_LEN, MAC_TAG_LEN,
    MAX_ENCRYPTED_PAYLOAD_LEN, WIRE_MAGIC, WIRE_MAGIC_V2,
};
use audioshare_protocol::{
    CHANNELS, MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};
use audioshare_sim_tests::engine_sim::{
    run_sim, CodecChoice, SimConfig, SimEventKind, TransportMode,
};
use audioshare_sim_tests::signals::SignalKind;

/// Standard CRC-16-CCITT (poly 0x1021, init 0xFFFF) for constructing legacy v2 test headers.
fn crc16_ccitt(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Deterministic xorshift64* PRNG for repeatable Gilbert-Elliott bursty loss masks.
struct SimRng(u64);

impl SimRng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

/// Generate a deterministic Gilbert-Elliott bursty loss mask (`true` = lost).
/// `p_bg` controls average burst length (`mean_burst = 1 / p_bg`); `desired_loss`
/// sets the steady-state drop fraction.
fn gilbert_elliott_loss_mask(
    len: usize,
    desired_loss: f64,
    p_bg: f64,
    warmup: usize,
    seed: u64,
) -> Vec<bool> {
    let mut rng = SimRng::new(seed);
    let p_gb = desired_loss * p_bg / (1.0 - desired_loss);
    let mut in_bad = false;
    let mut mask = vec![false; len];
    for slot in mask.iter_mut().skip(warmup) {
        if in_bad {
            *slot = true;
            in_bad = rng.next_f64() >= p_bg;
        } else {
            in_bad = rng.next_f64() < p_gb;
            *slot = in_bad;
        }
    }
    mask
}

/// Compute SNR in dB between aligned reference and test signals.
fn compute_snr_db(reference: &[f32], test: &[f32]) -> f64 {
    assert_eq!(reference.len(), test.len());
    let mut sig_pow = 0.0f64;
    let mut err_pow = 0.0f64;
    for (&r, &t) in reference.iter().zip(test.iter()) {
        let rf = r as f64;
        let diff = rf - (t as f64);
        sig_pow += rf * rf;
        err_pow += diff * diff;
    }
    if err_pow <= 1e-20 {
        return 120.0;
    }
    10.0 * (sig_pow / err_pow).log10()
}

/// Synthesize rich multi-tone + transient stereo `i16` audio at 48 kHz.
fn synth_music_transient_i16(frame_offset: usize, frames_per_ch: usize) -> Vec<i16> {
    let mut out = vec![0i16; frames_per_ch * CHANNELS];
    for i in 0..frames_per_ch {
        let idx = frame_offset + i;
        let t = (idx as f64) / (SAMPLE_RATE as f64);
        // Multi-tone harmonic bed
        let base_l = 0.28 * (std::f64::consts::TAU * 220.0 * t).sin()
            + 0.18 * (std::f64::consts::TAU * 554.37 * t).sin()
            + 0.12 * (std::f64::consts::TAU * 1318.5 * t).sin();
        let base_r = 0.26 * (std::f64::consts::TAU * 261.63 * t).sin()
            + 0.19 * (std::f64::consts::TAU * 659.25 * t).sin()
            + 0.11 * (std::f64::consts::TAU * 1760.0 * t).sin();
        // Periodic percussive transient every 4800 frames (100 ms)
        let phase_in_beat = idx % 4_800;
        let transient = if phase_in_beat < 120 {
            let env = (-(phase_in_beat as f64) / 28.0).exp();
            0.35 * env * (std::f64::consts::TAU * 3_100.0 * t).sin()
        } else {
            0.0
        };
        let l = (base_l + transient).clamp(-0.98, 0.98);
        let r = (base_r - 0.8 * transient).clamp(-0.98, 0.98);
        out[i * 2] = (l * 32_767.0).round() as i16;
        out[i * 2 + 1] = (r * 32_767.0).round() as i16;
    }
    out
}

// =============================================================================
// 1. Legacy v2/v3 Mismatch Detection
// =============================================================================

#[test]
fn v1_1_legacy_v2_v3_mismatch_detection() {
    // Construct a valid legacy v2 audio packet: 0xA4 + 13-byte body + 2-byte CRC-16 over 0..14.
    let mut legacy_v2_audio = [0u8; 48];
    legacy_v2_audio[0] = WIRE_MAGIC_V2;
    legacy_v2_audio[1] = 0x10; // mode=0, sf=2
    legacy_v2_audio[2..14].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    let v2_crc = crc16_ccitt(&legacy_v2_audio[..14]).to_be_bytes();
    legacy_v2_audio[14] = v2_crc[0];
    legacy_v2_audio[15] = v2_crc[1];
    assert!(
        is_legacy_v2_packet(&legacy_v2_audio),
        "valid 0xA4 + CRC-16 v2 audio packet must be detected"
    );

    // Corrupted v2 CRC must be rejected.
    let mut bad_v2_crc = legacy_v2_audio;
    bad_v2_crc[15] ^= 0x01;
    assert!(
        !is_legacy_v2_packet(&bad_v2_crc),
        "0xA4 packet with corrupted CRC-16 must be rejected"
    );

    // Short slices and random garbage must be rejected.
    assert!(!is_legacy_v2_packet(&[]));
    assert!(!is_legacy_v2_packet(&legacy_v2_audio[..15]));
    assert!(!is_legacy_v2_packet(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB]));

    // Valid wire v3 (0xA5) packet must NOT be misclassified as legacy v2.
    let key = SessionKey::from_pin("7391");
    let header = WireHeader {
        mode: CodecMode::OpusRld,
        subframe_count: 2,
        encrypted: true,
        sequence: 42,
        tx_timestamp_us: 123_456,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 1,
        header_crc16: 0,
    };
    let mut v3_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let v3_len = pack_datagram_with_key(header, &[TAG_OPUS_RLD, 1, 2, 3], &[], &[], Some(&key), &mut v3_buf)
        .expect("pack valid v3 packet");
    assert_eq!(v3_buf[0], WIRE_MAGIC);
    assert!(
        !is_legacy_v2_packet(&v3_buf[..v3_len]),
        "valid 0xA5 v3 packet must never trigger legacy v2 detector"
    );

    // Legacy v2 feedback (`ASULCTR2`, >= 36 B) detection vs rejections.
    let mut legacy_v2_fb = [0u8; 36];
    legacy_v2_fb[0..8].copy_from_slice(CONTROL_FEEDBACK_MAGIC_V2);
    assert!(
        is_legacy_v2_feedback(&legacy_v2_fb),
        "36 B ASULCTR2 feedback must be detected as legacy v2"
    );
    assert!(
        !is_legacy_v2_feedback(&legacy_v2_fb[..35]),
        "short 35 B ASULCTR2 slice must be rejected"
    );
    assert!(!is_legacy_v2_feedback(&[]));
    assert!(!is_legacy_v2_feedback(b"RANDOM_GARBAGE_BYTES_OVER_36_BYTES_LONG!!!!"));

    // Valid 48 B ASULCTR3 feedback must NOT trigger legacy v2 feedback detector.
    let fb_v3 = ClientFeedbackPacket {
        fec_rate_permille: 25,
        feedback_seq: 1,
        ..Default::default()
    };
    let mut fb_v3_buf = [0u8; CONTROL_FEEDBACK_LEN];
    fb_v3.encode_signed(Some(&key), &mut fb_v3_buf);
    assert_eq!(&fb_v3_buf[0..8], CONTROL_FEEDBACK_MAGIC);
    assert!(
        !is_legacy_v2_feedback(&fb_v3_buf),
        "48 B ASULCTR3 feedback must never trigger legacy v2 detector"
    );
}

// =============================================================================
// 2. 48 B ASULCTR3 HMAC-SHA256 Security & Telemetry Roundtrip
// =============================================================================

#[test]
fn v1_1_asulctr3_hmac_security_and_telemetry_roundtrip() {
    assert_eq!(CONTROL_FEEDBACK_LEN, 48);
    let key = SessionKey::from_pin("4829");
    let wrong_key = SessionKey::from_pin("9999");

    for &gradient in &[-325i16, 0i16, 418i16] {
        let pkt = ClientFeedbackPacket {
            fec_rate_permille: 74,
            bluetooth_delay_ms: 145,
            client_volume: 82,
            requested_mode: 21,
            hardware_delay_ms: 18,
            feedback_seq: 0x0012_3456,
            true_loss_permille: 19,
            late_drop_permille: 7,
            jitter_p95_us: 14_820,
            owd_gradient_ms_x10: gradient,
            echo_tx_timestamp_us: 0xABCD_1234,
            auth_tag: [0u8; 16],
        };

        let mut wire = [0u8; CONTROL_FEEDBACK_LEN];
        pkt.encode_signed(Some(&key), &mut wire);
        assert_eq!(&wire[0..8], CONTROL_FEEDBACK_MAGIC);

        let decoded = ClientFeedbackPacket::decode_verified(&wire, Some(&key))
            .expect("valid signed ASULCTR3 must verify");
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

        // Wrong session key or unencrypted receiver must reject signed feedback.
        assert!(ClientFeedbackPacket::decode_verified(&wire, Some(&wrong_key)).is_none());
        assert!(ClientFeedbackPacket::decode_verified(&wire, None).is_none());

        // Single-bit tampering across EVERY byte and EVERY bit of the 48-byte packet must fail.
        for byte_idx in 0..CONTROL_FEEDBACK_LEN {
            for bit in 0..8u8 {
                let mut tampered = wire;
                tampered[byte_idx] ^= 1u8 << bit;
                assert!(
                    ClientFeedbackPacket::decode_verified(&tampered, Some(&key)).is_none(),
                    "tampering byte {byte_idx} bit {bit} must be rejected"
                );
            }
        }
    }

    // Sliding replay window accepts bounded reordering and rejects duplicates/stale packets.
    let mut replay = FeedbackReplayWindow::default();
    assert!(!replay.check_and_accept(true, 0), "seq 0 is reserved");
    assert!(replay.check_and_accept(true, 10));
    assert!(replay.check_and_accept(true, 12));
    assert!(replay.check_and_accept(true, 11), "in-window reorder must pass");
    assert!(!replay.check_and_accept(true, 11), "duplicate must be rejected");
    assert!(!replay.check_and_accept(true, 10), "replay must be rejected");
}

// =============================================================================
// 3. MTU 1380 B Boundary & u16 RED Stress
// =============================================================================

#[test]
fn v1_1_mtu_1380_boundary_and_u16_red_stress() {
    assert_eq!(HEADER_LEN, 18);
    assert_eq!(MAC_TAG_LEN, 20);
    assert_eq!(MAX_ENCRYPTED_PAYLOAD_LEN, 1342);
    assert_eq!(HEADER_LEN + MAC_TAG_LEN + MAX_ENCRYPTED_PAYLOAD_LEN, MAX_SAFE_UDP_PAYLOAD);
    assert_eq!(MAX_SAFE_UDP_PAYLOAD, 1380);

    let key = SessionKey::from_pin("5150");
    let base_hdr = WireHeader {
        mode: CodecMode::OpusRld,
        subframe_count: 1,
        encrypted: true,
        sequence: 100,
        tx_timestamp_us: 999_000,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 95,
        stream_id: 2,
        header_crc16: 0,
    };

    // Exact 1380 B boundary: 18 B header + 20 B AEAD + 1342 B payload (600 + 371 + 371).
    let primary = vec![0x5Au8; 600];
    let fec1 = vec![0xA5u8; 371];
    let fec2 = vec![0x3Cu8; 371];
    assert_eq!(primary.len() + fec1.len() + fec2.len(), 1342);

    let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let packed_len = pack_datagram_with_key(base_hdr, &primary, &fec1, &fec2, Some(&key), &mut dgram)
        .expect("exact 1380 B encrypted datagram must pack");
    assert_eq!(packed_len, 1380);

    let mut dgram_rx = dgram;
    let parsed = ParsedPacket::parse_and_decrypt(&mut dgram_rx[..packed_len], Some(&key))
        .expect("exact 1380 B encrypted datagram must parse and verify");
    assert_eq!(parsed.primary_payload, primary.as_slice());
    assert_eq!(parsed.fec_n1_payload, fec1.as_slice());
    assert_eq!(parsed.fec_n2_payload, fec2.as_slice());

    // 1381 B payload (1343 B net) must be rejected by packer.
    let over_primary = vec![0x5Au8; 601];
    let err = pack_datagram_with_key(base_hdr, &over_primary, &fec1, &fec2, Some(&key), &mut dgram)
        .expect_err("1381 B datagram must be rejected");
    assert_eq!(err, WireError::PacketExceedsMtu);

    // 1381 B raw slice must also be rejected by parser.
    let mut over_wire = vec![0u8; MAX_SAFE_UDP_PAYLOAD + 1];
    over_wire[..MAX_SAFE_UDP_PAYLOAD].copy_from_slice(&dgram);
    assert!(matches!(
        ParsedPacket::parse_and_decrypt(&mut over_wire, Some(&key)),
        Err(WireError::PacketExceedsMtu)
    ));

    // u16 TAG_OPUS_RED stress with 510 kbps native 5 ms and 10 ms Opus CELT frames (> 255 B).
    let mut enc = OpusStreamEncoder::new(510).expect("create 510 kbps Opus encoder");
    for &(frame_size, label) in &[
        (OpusFrameSize::Ms5, "5ms_510k"),
        (OpusFrameSize::Ms10, "10ms_510k"),
    ] {
        let mut frame_buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let mut encoded_len = 0usize;
        // Encode several frames so VBR/CELT reaches steady-state 510 kbps frame size.
        for idx in 0..8 {
            let pcm = synth_music_transient_i16(idx * frame_size.frames_per_channel(), frame_size.frames_per_channel());
            encoded_len = enc
                .encode_frame(&pcm, frame_size, 510, &mut frame_buf)
                .expect("encode 510 kbps native Opus frame");
        }
        assert_eq!(frame_buf[0], TAG_OPUS_RLD);
        assert!(
            encoded_len > 255,
            "{label} encoded frame must exceed legacy 255 B cap (got {encoded_len} B)"
        );

        let mut red_buf = [0u8; MAX_OPUS_RED_BYTES];
        let red_len = pack_opus_red_blob(0xBEEF, &[&frame_buf[..encoded_len]], &mut red_buf)
            .expect("pack >255 B u16 TAG_OPUS_RED blob");
        assert_eq!(red_buf[0], TAG_OPUS_RED);
        assert!(red_len > 255, "{label} RED blob must exceed 255 B (got {red_len} B)");

        let mut unpacked: Vec<(u16, Vec<u8>)> = Vec::new();
        assert!(
            unpack_opus_red_blob(&red_buf[..red_len], |seq, payload| {
                unpacked.push((seq, payload.to_vec()));
            }),
            "unpack {label} >255 B RED blob"
        );
        assert_eq!(unpacked.len(), 1);
        assert_eq!(unpacked[0].0, 0xBEEF);
        assert_eq!(unpacked[0].1.as_slice(), &frame_buf[..encoded_len]);

        // Verify >255 B RED blob fits into wire v3 u16 fec_n1 alongside primary and parses back.
        let pkt_len = pack_datagram_with_key(
            base_hdr,
            &frame_buf[..encoded_len],
            &red_buf[..red_len],
            &[],
            Some(&key),
            &mut dgram,
        )
        .expect("pack wire v3 datagram with >255 B primary + >255 B fec_n1");
        assert!(pkt_len <= MAX_SAFE_UDP_PAYLOAD);
        let parsed_red = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], Some(&key))
            .expect("parse wire v3 datagram with >255 B RED");
        assert_eq!(parsed_red.fec_n1_payload, &red_buf[..red_len]);
    }
}

// =============================================================================
// 4. Native 5 ms / 10 ms Opus CELT + Loss Recovery Sim (PLC vs u16 TAG_OPUS_RED)
// =============================================================================

#[test]
fn v1_1_native_opus_5ms_10ms_loss_recovery_plc_vs_red() {
    for &(frame_size, kbps, num_frames) in &[
        (OpusFrameSize::Ms5, 256u16, 260usize),
        (OpusFrameSize::Ms10, 320u16, 180usize),
    ] {
        let frames_per_ch = frame_size.frames_per_channel();
        let stereo_samples = frame_size.stereo_samples();

        // Pre-encode all source frames and build wire v3 packets carrying [P-1] and [P-2] RED.
        let mut enc = OpusStreamEncoder::new(kbps).expect("create Opus encoder");
        let lookahead_samples = enc.lookahead_samples() * CHANNELS;
        let mut ref_f32: Vec<f32> = Vec::with_capacity(num_frames * stereo_samples);
        let mut encoded_frames: Vec<Vec<u8>> = Vec::with_capacity(num_frames);
        let mut red_blobs: Vec<Vec<u8>> = Vec::with_capacity(num_frames);
        let mut enc_buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let mut red_buf = [0u8; MAX_OPUS_RED_BYTES];

        for i in 0..num_frames {
            let pcm = synth_music_transient_i16(i * frames_per_ch, frames_per_ch);
            for &s in &pcm {
                ref_f32.push(s as f32 / 32_768.0);
            }
            let len = enc
                .encode_frame(&pcm, frame_size, kbps, &mut enc_buf)
                .expect("encode native Opus frame");
            encoded_frames.push(enc_buf[..len].to_vec());

            let rlen = pack_opus_red_blob(i as u16, &[&enc_buf[..len]], &mut red_buf)
                .expect("pack native Opus RED blob");
            red_blobs.push(red_buf[..rlen].to_vec());
        }

        for &(loss_rate, p_bg, seed) in &[(0.05, 0.70, 0x5110_0005), (0.12, 0.65, 0x5110_0012)] {
            let loss_mask = gilbert_elliott_loss_mask(num_frames, loss_rate, p_bg, 12, seed);
            let total_lost = loss_mask.iter().filter(|&&l| l).count();
            assert!(
                total_lost >= 4,
                "loss mask at {loss_rate:.0}% must drop packets to test recovery"
            );

            // Simulate receiver-side slot recovery using [P-1] and [P-2] RED from later packets.
            let mut recovered_slots: Vec<Option<Vec<u8>>> = vec![None; num_frames];
            for i in 0..num_frames {
                if !loss_mask[i] {
                    recovered_slots[i] = Some(encoded_frames[i].clone());
                    // Unpack piggybacked [P-1] and [P-2] RED blobs carried by arriving packet `i`.
                    for lag in [1usize, 2usize] {
                        if i >= lag {
                            let target_idx = i - lag;
                            let blob = &red_blobs[target_idx];
                            assert!(unpack_opus_red_blob(blob, |seq, payload| {
                                let idx = seq as usize;
                                if recovered_slots[idx].is_none() {
                                    recovered_slots[idx] = Some(payload.to_vec());
                                }
                            }));
                        }
                    }
                }
            }

            let red_healed = (0..num_frames)
                .filter(|&i| loss_mask[i] && recovered_slots[i].is_some())
                .count();
            assert!(
                red_healed * 2 >= total_lost,
                "u16 TAG_OPUS_RED ({frame_size:?}, {:.0}% loss) must heal at least 50% of drops (healed {red_healed}/{total_lost})",
                loss_rate * 100.0
            );

            // Decode stream A (raw PLC only) vs stream B (u16 RED + PLC fallback).
            let mut dec_plc = OpusStreamDecoder::new().expect("create PLC decoder");
            let mut dec_red = OpusStreamDecoder::new().expect("create RED decoder");
            let mut out_plc: Vec<f32> = Vec::with_capacity(num_frames * stereo_samples);
            let mut out_red: Vec<f32> = Vec::with_capacity(num_frames * stereo_samples);
            let mut frame_out = vec![0.0f32; stereo_samples];

            for i in 0..num_frames {
                if loss_mask[i] {
                    assert!(dec_plc.decode_plc_frames(frame_size, &mut frame_out));
                } else {
                    let dec_frames = dec_plc
                        .decode_frame(&encoded_frames[i], &mut frame_out)
                        .expect("decode primary native frame");
                    assert_eq!(dec_frames, frames_per_ch);
                }
                out_plc.extend_from_slice(&frame_out);

                if let Some(ref payload) = recovered_slots[i] {
                    let dec_frames = dec_red
                        .decode_frame(payload, &mut frame_out)
                        .expect("decode RED-recovered native frame");
                    assert_eq!(dec_frames, frames_per_ch);
                } else {
                    assert!(dec_red.decode_plc_frames(frame_size, &mut frame_out));
                }
                out_red.extend_from_slice(&frame_out);
            }

            // Skip initial warmup (12 frames) and align by CELT lookahead.
            let skip = 12 * stereo_samples;
            let len = ref_f32.len() - skip - lookahead_samples;
            let ref_slice = &ref_f32[skip..skip + len];
            let plc_slice = &out_plc[skip + lookahead_samples..skip + lookahead_samples + len];
            let red_slice = &out_red[skip + lookahead_samples..skip + lookahead_samples + len];

            let snr_plc = compute_snr_db(ref_slice, plc_slice);
            let snr_red = compute_snr_db(ref_slice, red_slice);
            assert!(
                snr_red > snr_plc + 3.0,
                "{frame_size:?} @ {:.0}% bursty loss: RED SNR ({snr_red:.2} dB) must beat raw PLC ({snr_plc:.2} dB) by >3 dB",
                loss_rate * 100.0
            );
        }
    }
}

// =============================================================================
// 5. Adaptive LPC (TAG_LPC_ADAPTIVE) + Stateless Hybrid Exact/9-bit LPC-RED Sim
// =============================================================================

#[test]
fn v1_1_adaptive_lpc_and_stateless_lpc_red_sim() {
    const NUM_SF: usize = 400; // 1.0 s at 48 kHz (2.5 ms subframes)
    let mut source_subframes: Vec<[i16; SUBFRAME_STEREO_SAMPLES]> = Vec::with_capacity(NUM_SF);
    let mut encoded_subframes: Vec<Vec<u8>> = Vec::with_capacity(NUM_SF);
    let mut adaptive_count = 0usize;

    let mut enc_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut dec_buf = [0i16; SUBFRAME_STEREO_SAMPLES];

    // Part A: 100% bit-exact lossless roundtrip on multi-tone music + transients.
    for sf in 0..NUM_SF {
        let pcm_vec = synth_music_transient_i16(sf * SUBFRAME_FRAMES, SUBFRAME_FRAMES);
        let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
        pcm.copy_from_slice(&pcm_vec);

        let len = encode_lossless_subframe(&pcm, &mut enc_buf);
        assert!(len > 0 && len <= MAX_LOSSLESS_SUBFRAME_BYTES);
        if enc_buf[0] == TAG_LPC_ADAPTIVE {
            adaptive_count += 1;
        }

        decode_lossless_subframe(&enc_buf[..len], &mut dec_buf)
            .expect("decode_lossless_subframe must succeed");
        assert_eq!(
            dec_buf, pcm,
            "subframe {sf} must roundtrip 100% bit-exact"
        );

        source_subframes.push(pcm);
        encoded_subframes.push(enc_buf[..len].to_vec());
    }
    assert!(
        adaptive_count > NUM_SF / 2,
        "TAG_LPC_ADAPTIVE should be selected on majority of music subframes (got {adaptive_count}/{NUM_SF})"
    );

    // Part B: 5% and 10% bursty loss with Hybrid Exact (shift=0) and 9-bit (shift=7) LPC-RED.
    for &(loss_rate, max_red_budget, seed) in &[
        (0.05, 600usize, 0x1BC0_0005u64), // generous budget -> hybrid exact + 9-bit
        (0.10, 260usize, 0x1BC0_0010u64), // tight budget -> forces 9-bit LPC-RED fallback
    ] {
        let loss_mask = gilbert_elliott_loss_mask(NUM_SF, loss_rate, 0.75, 4, seed);
        let mut exact_red_used = 0usize;
        let mut nine_bit_red_used = 0usize;

        let mut red_packets: Vec<Vec<u8>> = Vec::with_capacity(NUM_SF);
        let mut red_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
        for sf in 0..NUM_SF {
            let rlen = encode_lpc_red_subframe(
                &source_subframes[sf],
                Some(&encoded_subframes[sf]),
                max_red_budget,
                &mut red_buf,
            )
            .expect("encode_lpc_red_subframe must fit budget");
            assert_eq!(red_buf[0], TAG_LPC_RED);
            if red_buf[1] == 0 {
                exact_red_used += 1;
            } else {
                assert_eq!(red_buf[1], 7);
                nine_bit_red_used += 1;
            }
            red_packets.push(red_buf[..rlen].to_vec());
        }

        if max_red_budget >= 600 {
            assert!(exact_red_used > 0, "generous budget should emit shift=0 exact LPC-RED");
        } else {
            assert!(nine_bit_red_used > 0, "tight budget should exercise shift=7 9-bit LPC-RED");
        }

        // Reconstruct stream: primary if received, else [N-1]/[N-2] RED from a later received packet.
        let mut ref_all: Vec<f32> = Vec::with_capacity(NUM_SF * SUBFRAME_STEREO_SAMPLES);
        let mut out_all: Vec<f32> = Vec::with_capacity(NUM_SF * SUBFRAME_STEREO_SAMPLES);
        let mut recovered_via_red = 0usize;
        let mut unrecovered_drops = 0usize;

        for sf in 0..NUM_SF {
            let ref_sf: [f32; SUBFRAME_STEREO_SAMPLES] =
                std::array::from_fn(|k| source_subframes[sf][k] as f32 / 32_768.0);
            ref_all.extend_from_slice(&ref_sf);

            if !loss_mask[sf] {
                let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
                decode_lossless_subframe(&encoded_subframes[sf], &mut pcm)
                    .expect("primary decode");
                let out_sf: [f32; SUBFRAME_STEREO_SAMPLES] =
                    std::array::from_fn(|k| pcm[k] as f32 / 32_768.0);

                // Verify zero stateless drift: immediately after any lost subframe,
                // the next received subframe is 100% bit-exact (0.0 error).
                if sf > 0 && loss_mask[sf - 1] {
                    let max_err = out_sf
                        .iter()
                        .zip(ref_sf.iter())
                        .map(|(a, b)| (a - b).abs())
                        .fold(0.0f32, f32::max);
                    assert_eq!(
                        max_err, 0.0,
                        "stateless LPC-RED must leave zero drift on post-loss subframe {sf}"
                    );
                }
                out_all.extend_from_slice(&out_sf);
            } else {
                let can_heal = (sf + 1 < NUM_SF && !loss_mask[sf + 1])
                    || (sf + 2 < NUM_SF && !loss_mask[sf + 2]);
                let mut out_sf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                if can_heal {
                    assert!(
                        decode_lpc_red_to_f32(&red_packets[sf], &mut out_sf),
                        "decode_lpc_red_to_f32 must succeed on healed subframe {sf}"
                    );
                    recovered_via_red += 1;
                } else {
                    unrecovered_drops += 1;
                }
                out_all.extend_from_slice(&out_sf);
            }
        }

        assert!(recovered_via_red > 0, "must exercise LPC-RED recovery path");
        if unrecovered_drops == 0 {
            let snr = compute_snr_db(&ref_all, &out_all);
            assert!(
                snr >= 48.0,
                "LPC-RED recovery SNR ({snr:.2} dB, budget={max_red_budget}) must stay >= 48 dB"
            );
        } else {
            // Measure SNR strictly on all healed + intact subframes to verify LPC-RED fidelity.
            let mut healed_ref = Vec::new();
            let mut healed_out = Vec::new();
            for sf in 0..NUM_SF {
                let can_heal = !loss_mask[sf]
                    || (sf + 1 < NUM_SF && !loss_mask[sf + 1])
                    || (sf + 2 < NUM_SF && !loss_mask[sf + 2]);
                if can_heal {
                    let s = sf * SUBFRAME_STEREO_SAMPLES;
                    healed_ref.extend_from_slice(&ref_all[s..s + SUBFRAME_STEREO_SAMPLES]);
                    healed_out.extend_from_slice(&out_all[s..s + SUBFRAME_STEREO_SAMPLES]);
                }
            }
            let snr = compute_snr_db(&healed_ref, &healed_out);
            assert!(
                snr >= 48.0,
                "LPC-RED healed-stream SNR ({snr:.2} dB, budget={max_red_budget}) must stay >= 48 dB"
            );
        }
    }
}

// =============================================================================
// 6. Studio DSP Integration Sim (VU Meter, 30s Snapshot Ring WAV, Ping Chime)
// =============================================================================

#[test]
fn v1_1_studio_dsp_vu_snapshot_ring_and_ping_chime() {
    // 6a. vu_peak_lr_packed accuracy, clamping, and NaN/Inf sanitization.
    assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&[])), (0, 0));
    let mut vu_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    vu_buf[0] = 0.42;
    vu_buf[1] = -0.87;
    vu_buf[2] = f32::NAN;
    vu_buf[3] = f32::INFINITY;
    vu_buf[4] = f32::NEG_INFINITY;
    vu_buf[5] = 0.15;
    assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&vu_buf)), (42, 87));
    assert_eq!(unpack_vu_lr(vu_peak_lr_packed(&[1.75, -2.5])), (100, 100));

    // 6b. 30-second AudioSnapshotRing wrap + valid 44-byte RIFF/WAVE export.
    let mut ring = AudioSnapshotRing::new();
    assert_eq!(ring.capacity_samples(), SNAPSHOT_RING_SAMPLES);
    const SUBFRAMES_IN_30S: usize = SNAPSHOT_RING_SAMPLES / SUBFRAME_STEREO_SAMPLES;
    assert_eq!(SUBFRAMES_IN_30S, 12_000);

    // Push 12,050 subframes (30.125 s) so the ring wraps by 50 subframes.
    let total_pushed = SUBFRAMES_IN_30S + 50;
    let mut sf_buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for idx in 0..total_pushed {
        // Encode a deterministic distinct amplitude for the first & last surviving subframes.
        let val = if idx == 50 {
            0.25f32
        } else if idx == total_pushed - 1 {
            -0.50f32
        } else {
            0.0f32
        };
        sf_buf.fill(val);
        ring.push_subframe(&sf_buf);
    }
    assert_eq!(ring.len_samples(), SNAPSHOT_RING_SAMPLES);

    let mut wav = Vec::new();
    ring.export_wav(&mut wav);
    let expected_data_bytes = (SNAPSHOT_RING_SAMPLES * 2) as u32;
    assert_eq!(wav.len(), 44 + expected_data_bytes as usize);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 36 + expected_data_bytes);
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
    assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
    assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), CHANNELS as u16);
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), SAMPLE_RATE);
    assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), SAMPLE_RATE * 4);
    assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 4);
    assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), expected_data_bytes);

    // Check chronological wrap order: oldest surviving sample is idx=50 (+0.25),
    // newest sample is idx=total_pushed-1 (-0.50).
    let first_sample = i16::from_le_bytes([wav[44], wav[45]]);
    let last_sample = i16::from_le_bytes([wav[wav.len() - 2], wav[wav.len() - 1]]);
    assert!((first_sample - (0.25 * 32_767.0) as i16).abs() <= 1);
    assert!((last_sample - (-0.50 * 32_767.0) as i16).abs() <= 1);

    // 6c. PingChimeGenerator channel isolation across all 5 ChannelRole variants.
    let roles = [
        ChannelRole::Stereo,
        ChannelRole::LeftMono,
        ChannelRole::RightMono,
        ChannelRole::CenterDialogue,
        ChannelRole::SurroundAmbient,
    ];
    let chime_subframes = PING_CHIME_FRAMES.div_ceil(SUBFRAME_FRAMES);
    let mut chime = PingChimeGenerator::new();

    for role in roles {
        chime.trigger(role);
        assert!(chime.is_active());

        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;
        let mut max_diff_same = 0.0f32;
        let mut max_diff_anti = 0.0f32;

        for _ in 0..chime_subframes {
            let mut buf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            chime.mix_into_subframe(&mut buf);
            for &frame in buf.as_chunks::<2>().0 {
                let (l, r) = (frame[0], frame[1]);
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
                max_diff_same = max_diff_same.max((l - r).abs());
                max_diff_anti = max_diff_anti.max((l + r).abs());
            }
        }
        assert!(!chime.is_active(), "chime must finish after PING_CHIME_FRAMES");
        assert!(peak_l <= 0.5001 && peak_r <= 0.5001, "chime must stay <= 0.50 peak");

        match role {
            ChannelRole::Stereo | ChannelRole::CenterDialogue => {
                assert!(peak_l > 0.45 && peak_r > 0.45);
                assert!(max_diff_same < 1e-6, "{role:?} must be identical L==R");
            }
            ChannelRole::LeftMono => {
                assert!(peak_l > 0.45, "LeftMono must drive left channel");
                assert_eq!(peak_r, 0.0, "LeftMono must strictly isolate right channel");
            }
            ChannelRole::RightMono => {
                assert_eq!(peak_l, 0.0, "RightMono must strictly isolate left channel");
                assert!(peak_r > 0.45, "RightMono must drive right channel");
            }
            ChannelRole::SurroundAmbient => {
                assert!(peak_l > 0.45 && peak_r > 0.45);
                assert!(max_diff_anti < 1e-6, "SurroundAmbient must be exact anti-phase L==-R");
            }
        }
    }
}

// =============================================================================
// 7. Delayed Uplink Feedback Sim under Wi-Fi Congestion & USB
// =============================================================================

#[test]
fn v1_1_delayed_uplink_feedback_wifi_congestion_and_usb() {
    // 7a. Wi-Fi moderate with realistic 5-15 ms uplink feedback latency.
    let wifi_mod = run_sim(&SimConfig {
        name: "v1_1_delayed_fb_wifi_mod".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiModerate,
        codec: CodecChoice::SmartAuto,
        duration_sec: 14.0,
        uplink_feedback_delay_ms: Some((5.0, 15.0)),
        ..Default::default()
    });
    assert_eq!(
        wifi_mod.report.click_count_major, 0,
        "delayed uplink feedback (5-15 ms) on WifiModerate must produce 0 major clicks"
    );
    assert_eq!(
        wifi_mod.report.switch_clicks, 0,
        "delayed uplink feedback (5-15 ms) on WifiModerate must produce 0 switch clicks"
    );
    assert!(
        wifi_mod.report.tracked_snr_db >= 15.0,
        "delayed uplink feedback on WifiModerate tracked_snr_db regressed: {:.2} dB",
        wifi_mod.report.tracked_snr_db
    );

    // 7b. Wi-Fi clean -> congested transition with elevated 10-25 ms uplink feedback delay:
    // verify zero click/oscillation regressions against instantaneous (0 ms) baseline.
    let wifi_cong_base = run_sim(&SimConfig {
        name: "v1_1_zero_fb_wifi_cong".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiClean35ToCongested10,
        codec: CodecChoice::SmartAuto,
        duration_sec: 45.0,
        uplink_feedback_delay_ms: Some((0.0, 0.0)),
        ..Default::default()
    });
    let wifi_cong = run_sim(&SimConfig {
        name: "v1_1_delayed_fb_wifi_cong".into(),
        signal: SignalKind::SlowHighDuo,
        transport: TransportMode::WifiClean35ToCongested10,
        codec: CodecChoice::SmartAuto,
        duration_sec: 45.0,
        uplink_feedback_delay_ms: Some((10.0, 25.0)),
        ..Default::default()
    });
    let base_switches = wifi_cong_base
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    let codec_switches = wifi_cong
        .events
        .iter()
        .filter(|e| matches!(e.kind, SimEventKind::CodecSwitch { .. }))
        .count();
    assert!(
        wifi_cong.report.click_count_major <= wifi_cong_base.report.click_count_major + 1,
        "delayed uplink feedback (10-25 ms) regressed major clicks: delayed={} vs base={}",
        wifi_cong.report.click_count_major,
        wifi_cong_base.report.click_count_major
    );
    assert_eq!(
        wifi_cong.report.switch_clicks, 0,
        "delayed uplink feedback (10-25 ms) under Wi-Fi congestion must produce 0 switch clicks"
    );
    assert!(
        codec_switches <= base_switches + 2 && codec_switches <= 6,
        "delayed uplink feedback must not cause SmartAuto codec oscillation (delayed={codec_switches}, base={base_switches})"
    );
    assert!(
        wifi_cong.report.tracked_snr_db >= 15.0,
        "delayed uplink feedback under Wi-Fi congestion tracked_snr_db regressed: {:.2} dB",
        wifi_cong.report.tracked_snr_db
    );

    // 7c. USB profile with realistic 0.5-1.5 ms uplink feedback latency.
    let usb_out = run_sim(&SimConfig {
        name: "v1_1_delayed_fb_usb".into(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::UsbCoalescingStall,
        codec: CodecChoice::Lossless24,
        subframes_per_pkt: 1,
        cap_period_ms: 2.5,
        hal_period_ms: 2.5,
        duration_sec: 10.0,
        uplink_feedback_delay_ms: Some((0.5, 1.5)),
        ..Default::default()
    });
    assert_eq!(
        usb_out.report.click_count_major, 0,
        "USB delayed uplink feedback (0.5-1.5 ms) must produce 0 major clicks"
    );
    assert_eq!(
        usb_out.report.counters.resync_stops, 0,
        "USB delayed uplink feedback must not trigger stream resyncs"
    );
    assert!(
        usb_out.report.tracked_snr_db >= 18.0,
        "USB Lossless24 with delayed uplink feedback tracked_snr_db regressed: {:.2} dB",
        usb_out.report.tracked_snr_db
    );
}
