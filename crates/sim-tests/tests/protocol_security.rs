//! Adversarial protocol tests: authentication, replay, malformed input,
//! sequence wraparound, AEAD AAD/salt integrity, salt rotation, and key
//! zeroization. These exercise security invariants without needing hardware or
//! network access.

use audioshare_protocol::crypto::{
    SessionKey, ZeroizingSessionKey, AEAD_TAG_LEN, NONCE_SALT_LEN, RECOMMENDED_SALT_ROTATION_SECS,
};
use audioshare_protocol::sequencer::{ZeroJitterSequencer, STATUS_PRIMARY_LOSSLESS};
use audioshare_protocol::wire::{
    feedback_is_replay, pack_datagram_with_key, ClientFeedbackPacket, CodecMode, ParsedPacket,
    WireError, WireHeader, CONTROL_FEEDBACK_LEN, HEADER_LEN,
};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};

fn feedback(seq: u32, mode: u8) -> ClientFeedbackPacket {
    ClientFeedbackPacket {
        fec_rate_permille: 0,
        bluetooth_delay_ms: 0,
        client_volume: 100,
        requested_mode: mode,
        hardware_delay_ms: 0,
        feedback_seq: seq,
        auth_tag: [0u8; AEAD_TAG_LEN],
        ..Default::default()
    }
}

fn signed_bytes(key: &SessionKey, packet: &ClientFeedbackPacket) -> [u8; CONTROL_FEEDBACK_LEN] {
    let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
    packet.encode_signed(Some(key), &mut buf);
    buf
}

fn audio_header(seq: u16, tx_timestamp_us: u32, stream_id: u8, payload_len: u16) -> WireHeader {
    WireHeader {
        mode: CodecMode::StudioLosslessLpc,
        subframe_count: 1,
        encrypted: true,
        sequence: seq,
        tx_timestamp_us,
        primary_len: payload_len,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id,
        header_crc16: 0,
    }
}

/// p4-C2: two phones joining with the same PIN both start at feedback_seq = 1.
/// With the old Poly1305 construction this reused the one-time auth key on
/// different bodies. HMAC-SHA256 must authenticate both independently.
#[test]
fn two_clients_same_pin_and_seq_authenticate_independently() {
    let pin = "4829";
    let key_a = SessionKey::from_pin(pin);
    let key_b = SessionKey::from_pin(pin);
    assert_eq!(key_a, key_b, "same PIN must derive the same authentication key");

    // Two phones, same PIN, same seq, different feedback bodies (VBR vs Opus).
    let tag_a = key_a.sign_feedback(&[0u8; 32], 1);
    let tag_b = key_b.sign_feedback(&[1u8; 32], 1);
    assert_ne!(tag_a, tag_b, "different bodies must produce different tags");

    // Each tag verifies against its own body under either client's key.
    assert!(key_a.verify_feedback(&[0u8; 32], 1, &tag_a));
    assert!(key_b.verify_feedback(&[0u8; 32], 1, &tag_a));
    assert!(key_a.verify_feedback(&[1u8; 32], 1, &tag_b));
    // ...and neither may be transplanted onto the other's body.
    assert!(!key_a.verify_feedback(&[1u8; 32], 1, &tag_a));
    assert!(!key_b.verify_feedback(&[0u8; 32], 1, &tag_b));
}

#[test]
fn feedback_tag_is_bound_to_sequence_and_body() {
    let key = SessionKey::from_pin("1234");
    let body = [7u8; 32];
    let tag = key.sign_feedback(&body, 42);

    assert!(key.verify_feedback(&body, 42, &tag));
    assert!(!key.verify_feedback(&body, 43, &tag), "seq must be bound");
    assert!(!key.verify_feedback(&[8u8; 32], 42, &tag), "body must be bound");

    let mut forged = tag;
    forged[0] ^= 0x01;
    assert!(!key.verify_feedback(&body, 42, &forged), "bit flip must fail");

    let wrong = SessionKey::from_pin("9999");
    assert!(!wrong.verify_feedback(&body, 42, &tag), "wrong PIN must fail");
}

#[test]
fn encoded_feedback_rejects_forged_and_wrong_pin() {
    let key = SessionKey::from_pin("1234");
    let good = signed_bytes(&key, &feedback(7, 20));

    assert!(ClientFeedbackPacket::decode_verified(&good, Some(&key)).is_some());

    let mut tampered = good;
    tampered[CONTROL_FEEDBACK_LEN - 1] ^= 0x80;
    assert!(ClientFeedbackPacket::decode_verified(&tampered, Some(&key)).is_none());

    let wrong = SessionKey::from_pin("9999");
    assert!(ClientFeedbackPacket::decode_verified(&good, Some(&wrong)).is_none());
}

/// P1 / Patch A: replay guard must reject older sequences and accept fresh
/// ones, including the seq=1 restart after a kick.
#[test]
fn replay_guard_accepts_fresh_and_rejects_stale_sequences() {
    assert!(!feedback_is_replay(true, 1, 0), "first seq=1 must be accepted");
    assert!(!feedback_is_replay(true, 5, 0), "higher first seq accepted");
    assert!(feedback_is_replay(true, 5, 5), "duplicate seq rejected");
    assert!(feedback_is_replay(true, 4, 5), "older seq rejected");
    assert!(!feedback_is_replay(true, 6, 5), "newer seq accepted");
    // Unauthenticated LAN/party mode is intentionally replay-tolerant.
    assert!(!feedback_is_replay(false, 1, 5));
}

/// Fuzz every public decoder with deterministic random and truncated input.
/// A malformed packet must never panic or allocate wildly.
#[test]
fn malformed_packets_never_panic() {
    let key = SessionKey::from_pin("4829");
    let mut rng = 0x1234_5678u32;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };

    for len in 0..256 {
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = next() as u8;
        }
        let _ = WireHeader::decode(&buf);
        let _ = ClientFeedbackPacket::decode(&buf);
        let _ = ClientFeedbackPacket::decode_verified(&buf, Some(&key));
        let mut mutable = buf.clone();
        let _ = ParsedPacket::parse_and_decrypt(&mut mutable, Some(&key));

        // Truncations of a structurally plausible wire header.
        if len >= HEADER_LEN {
            let mut hdr = [0u8; HEADER_LEN];
            hdr.copy_from_slice(&buf[..HEADER_LEN]);
            let mut out = [0u8; HEADER_LEN];
            if let Ok(h) = WireHeader::decode(&hdr) {
                h.encode(&mut out);
            }
        }
    }
}

/// u16 sequence wraparound: the sequencer uses wrapping arithmetic; pushing
/// across 65535 -> 0 must not lose or alias slots.
#[test]
fn sequencer_handles_u16_sequence_wrap() {
    let mut seq = ZeroJitterSequencer::new();
    let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];
    for s in [65534u16, 65535, 0, 1, 2] {
        assert!(seq.push_primary(s, &frame), "push failed at seq {s}");
    }
    for s in [65534u16, 65535, 0, 1, 2] {
        assert!(seq.has_primary(s), "slot {s} lost across wrap");
    }
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for s in [65534u16, 65535, 0, 1, 2] {
        assert_eq!(
            seq.pop_next(s, &mut out),
            STATUS_PRIMARY_LOSSLESS,
            "wrong status at seq {s}"
        );
    }
}

/// Stage 3: AEAD binds the 14-byte header (even if an attacker recomputes
/// header_crc16), the 4-byte wire salt, and the ciphertext payload.
#[test]
fn encrypted_datagram_rejects_header_crc_forged_salt_and_downgrade_attacks() {
    let tx_key = SessionKey::from_pin("4829");
    let rx_key = SessionKey::from_pin("4829");
    let wrong_key = SessionKey::from_pin("0000");
    let plaintext = [0x5Au8; 96];
    let hdr = audio_header(12, 123_456, 1, plaintext.len() as u16);

    let mut wire = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len = pack_datagram_with_key(hdr, &plaintext, &[], &[], Some(&tx_key), &mut wire)
        .expect("pack encrypted datagram");

    // 1. Valid packet decrypts cleanly with a peer key derived from the same PIN.
    let mut ok_buf = wire[..len].to_vec();
    let parsed = ParsedPacket::parse_and_decrypt(&mut ok_buf, Some(&rx_key))
        .expect("valid encrypted packet must decrypt");
    assert_eq!(parsed.primary_payload, &plaintext[..]);

    // 2. Attacker mutates host_volume in header AND recomputes CRC16 so
    // WireHeader::decode passes; AEAD AAD must still reject it.
    let mut forged_hdr_buf = wire[..len].to_vec();
    let mut forged_hdr = WireHeader::decode(&forged_hdr_buf).expect("decode original header");
    forged_hdr.host_volume = forged_hdr.host_volume.wrapping_sub(10);
    let mut reencoded = [0u8; HEADER_LEN];
    forged_hdr.encode(&mut reencoded);
    forged_hdr_buf[..HEADER_LEN].copy_from_slice(&reencoded);
    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut forged_hdr_buf, Some(&rx_key)).err(),
        Some(WireError::AuthenticationFailed)
    );

    // 3. Attacker flips a bit in the 4-byte wire salt trailer.
    let mut bad_salt_buf = wire[..len].to_vec();
    let salt_idx = HEADER_LEN + plaintext.len();
    bad_salt_buf[salt_idx] ^= 0x01;
    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut bad_salt_buf, Some(&rx_key)).err(),
        Some(WireError::AuthenticationFailed)
    );

    // 4. Attacker flips a bit in the Poly1305 tag trailer.
    let mut bad_tag_buf = wire[..len].to_vec();
    bad_tag_buf[len - 1] ^= 0x80;
    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut bad_tag_buf, Some(&rx_key)).err(),
        Some(WireError::AuthenticationFailed)
    );

    // 5. Wrong PIN must fail authentication.
    let mut wrong_pin_buf = wire[..len].to_vec();
    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut wrong_pin_buf, Some(&wrong_key)).err(),
        Some(WireError::AuthenticationFailed)
    );

    // 6. Unencrypted downgrade attack against an authenticated receiver must fail.
    let mut plain_wire = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let plain_len = pack_datagram_with_key(hdr, &plaintext, &[], &[], None, &mut plain_wire)
        .expect("pack unencrypted datagram");
    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut plain_wire[..plain_len], Some(&rx_key)).err(),
        Some(WireError::AuthenticationFailed)
    );
}

/// Stage 3: Rotating session_salt mid-stream prevents nonce reuse across the
/// 71.58-minute u32 microsecond wrap while staying wire-compatible with an
/// unrotated receiver key.
#[test]
fn mid_stream_salt_rotation_prevents_two_time_pad_and_decrypts_cleanly() {
    const {
        assert!(
            RECOMMENDED_SALT_ROTATION_SECS < 4_294,
            "recommended rotation interval must stay below the ~71.58 min u32 microsecond wrap"
        );
    }

    let mut tx_key = ZeroizingSessionKey::from_pin("4829");
    let rx_key = ZeroizingSessionKey::from_pin("4829");
    let plaintext = [0x33u8; 80];
    // Simulate identical (seq, tx_timestamp_us) after a wraparound.
    let hdr = audio_header(0, 0, 1, plaintext.len() as u16);

    let mut wire_before = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len_before = pack_datagram_with_key(hdr, &plaintext, &[], &[], Some(&tx_key), &mut wire_before)
        .expect("pack before rotation");

    let salt_before = tx_key.session_salt();
    tx_key.rotate_session_salt();
    assert_ne!(tx_key.session_salt(), salt_before);

    let mut wire_after = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len_after = pack_datagram_with_key(hdr, &plaintext, &[], &[], Some(&tx_key), &mut wire_after)
        .expect("pack after rotation");

    assert_eq!(len_before, len_after);
    // Ciphertext and trailer salt must both differ after salt rotation.
    assert_ne!(
        &wire_before[HEADER_LEN..len_before],
        &wire_after[HEADER_LEN..len_after],
        "rotated salt must produce distinct ciphertext for identical (seq, ts, plaintext)"
    );
    let salt_offset = HEADER_LEN + plaintext.len();
    assert_ne!(
        &wire_before[salt_offset..salt_offset + NONCE_SALT_LEN],
        &wire_after[salt_offset..salt_offset + NONCE_SALT_LEN]
    );

    // Unrotated receiver decrypts both packets seamlessly.
    let p1 = ParsedPacket::parse_and_decrypt(&mut wire_before[..len_before], Some(&rx_key))
        .expect("decrypt pre-rotation packet");
    assert_eq!(p1.primary_payload, &plaintext[..]);

    let p2 = ParsedPacket::parse_and_decrypt(&mut wire_after[..len_after], Some(&rx_key))
        .expect("decrypt post-rotation packet");
    assert_eq!(p2.primary_payload, &plaintext[..]);
}

/// Stage 3: Calling zeroize() on disconnect invalidates the SessionKey so it
/// can no longer decrypt packets or verify feedback tags from the old session.
#[test]
fn zeroized_session_key_cannot_decrypt_or_verify_prior_session() {
    let mut key = SessionKey::from_pin("4829");
    let plaintext = [0x77u8; 64];
    let hdr = audio_header(5, 10_000, 1, plaintext.len() as u16);

    let mut wire = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len = pack_datagram_with_key(hdr, &plaintext, &[], &[], Some(&key), &mut wire)
        .expect("pack encrypted datagram");
    let signed_fb = signed_bytes(&key, &feedback(1, 20));

    key.zeroize();
    assert_eq!(key.session_salt(), [0u8; NONCE_SALT_LEN]);

    assert_eq!(
        ParsedPacket::parse_and_decrypt(&mut wire[..len], Some(&key)).err(),
        Some(WireError::AuthenticationFailed)
    );
    assert!(ClientFeedbackPacket::decode_verified(&signed_fb, Some(&key)).is_none());
}
