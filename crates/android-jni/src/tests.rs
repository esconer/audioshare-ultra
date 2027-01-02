use super::*;
use crate::discovery_bridge::*;
use crate::party_tx::*;
use audioshare_client_engine::QuantumWorkTracker;
use audioshare_host_engine::discovery_and_os::DiscoveryScanner;
use audioshare_host_engine::DEFAULT_PORT;
use audioshare_protocol::crypto::ZeroizingSessionKey;
use audioshare_protocol::dsp::BurstDecouplerRing;
use audioshare_protocol::lpc_lossless::{
    encode_fec_subframe, encode_lossless_subframe, encode_vbr_subframe, ADPCM_FEC_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::opus_codec::{OpusRedHistory, OpusStreamEncoder};
use audioshare_protocol::wire::{pack_datagram, CodecMode, FeedbackReplayWindow, WireHeader};
use audioshare_protocol::{MAX_SAFE_UDP_PAYLOAD, SUBFRAME_STEREO_SAMPLES};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[test]
fn test_party_opus_retry_backoff_is_bounded() {
    let base = Instant::now();
    let mut retry = PartyOpusRetry::new(base);
    assert!(!retry.is_failed());
    retry.note_failure(base);
    assert!(retry.is_failed());
    assert!(!retry.retry_due(base + Duration::from_millis(1_999)));
    assert!(retry.retry_due(base + Duration::from_secs(2)));
    retry.take_retry(base + Duration::from_secs(2));
    assert!(!retry.is_failed());
    retry.note_failure(base + Duration::from_secs(2));
    retry.clear();
    assert!(!retry.is_failed());
}

#[test]
fn test_db_to_tenths_preserves_service_mute_and_duck_range() {
    assert_eq!(db_to_tenths(-96.0, -96.0, 24.0), -960);
    assert_eq!(db_to_tenths(-18.0, -96.0, 24.0), -180);
    assert_eq!(db_to_tenths(-120.0, -96.0, 24.0), -960);
    assert_eq!(db_to_tenths(30.0, -96.0, 24.0), 240);
}

#[test]
fn test_parse_target_endpoints_party_mode() {
    let input = "192.168.1.100, 192.168.1.101:65532; 10.0.0.5  192.168.1.100";
    let addrs = parse_target_endpoints_with_locals(input, &[], false);
    assert_eq!(addrs.len(), 3);
    assert_eq!(addrs[0], "192.168.1.100:65532".parse().unwrap());
    assert_eq!(addrs[1], "192.168.1.101:65532".parse().unwrap());
    assert_eq!(addrs[2], "10.0.0.5:65532".parse().unwrap());
}

#[test]
fn test_party_targets_filter_self_broadcast_and_legacy_rndis() {
    let local = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let input = "192.168.1.50, 192.168.1.60, 127.0.0.1, 127.0.0.1:65530, [::1]:65530, \
                 255.255.255.255, 255.255.255.255:65530, 239.255.77.77, 0.0.0.0, \
                 0.0.0.0:65530, [ff02::1]:65530, 192.168.42.129:65530";
    let targets = parse_target_endpoints_with_locals(input, &[local], false);
    assert_eq!(
        targets,
        vec!["192.168.1.60:65532".parse().unwrap()],
        "self, loopback, broadcast, multicast, unspecified and dead RNDIS hosts must be dropped"
    );

    // A real USB tethering interface makes the legacy RNDIS target reachable.
    let targets = parse_target_endpoints_with_locals("192.168.42.129", &[local], true);
    assert_eq!(targets, vec!["192.168.42.129:65532".parse().unwrap()]);

    // Local IP filtering applies to explicit IPv6 endpoints as well.
    let local_v6: IpAddr = "fe80::1".parse().unwrap();
    assert!(
        parse_target_endpoints_with_locals("[fe80::1]:65530", &[local_v6], false).is_empty()
    );

    // Hardware-mic mode allows ADB USB loopback (`127.0.0.1:65530` ->
    // `127.0.0.1:65532`), while Party mode keeps rejecting loopback.
    let usb_mic_targets =
        parse_target_endpoints_for_mode("127.0.0.1:65530", true, &[local], false);
    assert_eq!(
        usb_mic_targets,
        vec!["127.0.0.1:65532".parse().unwrap()],
        "hardware mic mode must tunnel loopback targets over ADB port 65532"
    );
    assert!(
        parse_target_endpoints_for_mode("127.0.0.1:65530", false, &[local], false).is_empty(),
        "Party mode must continue rejecting loopback targets"
    );
}

#[test]
fn test_parse_target_endpoints_normalizes_explicit_ports() {
    // The UI/discovery layer stores `IP:65530` (the control/client
    // stream port). Phone-mic audio must still go to the PC receiver on
    // 65532, so explicit ports are intentionally normalized rather than
    // preserved. IPv4 and bracketed IPv6 endpoints both work, and
    // duplicates are removed after normalization.
    let input = "192.168.1.50:65533, 192.168.1.51:65530, \
                 [fe80::1]:65530, 192.168.1.50:65533";
    let addrs = parse_target_endpoints_with_locals(input, &[], false);
    assert_eq!(
        addrs,
        vec![
            "192.168.1.50:65532".parse().unwrap(),
            "192.168.1.51:65532".parse().unwrap(),
            "[fe80::1]:65532".parse().unwrap(),
        ],
        "explicit ports must map to PHONE_MIC_PORT and dedupe"
    );
}

#[test]
fn test_ui_default_control_port_maps_to_phone_mic_port() {
    // MainScreen's default host string and discovered endpoints always
    // carry the control port 65530. With a real USB interface the RNDIS
    // host is reachable, but the audio destination must still be 65532.
    let targets = parse_target_endpoints_with_locals("192.168.42.129:65530", &[], true);
    assert_eq!(targets, vec!["192.168.42.129:65532".parse().unwrap()]);
}

#[test]
fn test_parse_target_endpoints_defaults_bare_ips_to_phone_mic_port() {
    let input = "192.168.1.50, fe80::1, 2001:db8::2";
    let addrs = parse_target_endpoints_with_locals(input, &[], false);
    assert_eq!(
        addrs,
        vec![
            "192.168.1.50:65532".parse().unwrap(),
            "[fe80::1]:65532".parse().unwrap(),
            "[2001:db8::2]:65532".parse().unwrap(),
        ],
        "bare IPv4 and IPv6 endpoints must default to PHONE_MIC_PORT"
    );
}

#[test]
fn test_party_broadcast_default_target_is_rejected() {
    // `AudioEngineService` falls back to this Kotlin default when no
    // TARGET_HOSTS extra is present. It must never become a unicast
    // destination: 802.11 sends broadcast frames at the basic rate and
    // they would consume the whole channel's airtime.
    for has_usb_iface in [false, true] {
        assert!(
            parse_target_endpoints_with_locals("255.255.255.255:65530", &[], has_usb_iface)
                .is_empty(),
            "the broadcast default must not produce a static target"
        );
    }
}

#[test]
fn test_party_peer_lifecycle_dedupes_and_expires() {
    let now = Instant::now();
    let pc: SocketAddr = "192.168.1.60:65532".parse().unwrap();
    let static_targets = vec![pc];
    let mut peers = initial_party_peers(&static_targets, now);
    assert!(peers.contains_key(&pc));
    assert_eq!(
        peers.len(),
        1,
        "one configured PC receiver must count as one peer, not two ports"
    );

    // A PC client on the same IP registers dynamically on port 65530.
    let pc_client: SocketAddr = "192.168.1.60:65530".parse().unwrap();
    register_party_peer(&mut peers, pc_client, &static_targets, now);
    assert!(peers.contains_key(&pc_client));
    assert_eq!(peers.len(), 2);

    let phone_old: SocketAddr = "192.168.1.70:40000".parse().unwrap();
    let phone_new: SocketAddr = "192.168.1.70:40002".parse().unwrap();
    register_party_peer(&mut peers, phone_old, &static_targets, now);
    register_party_peer(&mut peers, phone_new, &static_targets, now);
    assert!(
        !peers.contains_key(&phone_old),
        "a reconnect on a new port must evict the stale port"
    );
    assert!(peers.contains_key(&phone_new));

    assert!(update_party_peer_feedback(
        &mut peers, phone_new, 120, 80, 7, true, &static_targets, now
    ));
    assert_eq!(peers[&phone_new].delay_ms, 120);
    assert_eq!(peers[&phone_new].fec_permille, 80);
    assert!(
        !update_party_peer_feedback(
            &mut peers, phone_new, 120, 80, 7, true, &static_targets, now
        ),
        "a duplicate authenticated sequence is a replay"
    );

    // A static PC target that stopped reporting feedback keeps its socket
    // but must shed stale group-sync delay after the 10 s peer timeout.
    if let Some(state) = peers.get_mut(&pc) {
        state.delay_ms = 120;
        state.fec_permille = 80;
    }
    expire_party_peers(&mut peers, &static_targets, now + Duration::from_secs(11));
    assert!(
        peers.contains_key(&pc),
        "configured PC endpoints never expire"
    );
    assert_eq!(peers[&pc].delay_ms, 0, "stale static delay must reset");
    assert_eq!(peers[&pc].fec_permille, 0, "stale static FEC must reset");
    assert!(
        !peers.contains_key(&phone_new),
        "a silent dynamic peer must expire"
    );
}

#[test]
fn test_party_codec_is_user_locked_and_stable() {
    // Opus RLD default: locked at 2 sf (5 ms), user bitrate clamped 96..=320.
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::OpusRld, 256),
        (CodecMode::CompressedLowDelay, true, 2, 256)
    );
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::OpusRld, 320),
        (CodecMode::CompressedLowDelay, true, 2, 320)
    );
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::OpusRld, 510),
        (CodecMode::CompressedLowDelay, true, 2, 320)
    );

    // Studio Lossless: locked on 16-bit lossless LPC, 2 sf.
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::StudioLossless, 160),
        (CodecMode::StudioLosslessLpc, false, 2, 256)
    );

    // Max Stability Opus: locked at 4 sf (10 ms), bitrate clamped 64..=160
    // so 4-subframe exact RED blobs always fit inside 255 bytes.
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::MaxStabilityOpus10ms, 256),
        (CodecMode::CompressedLowDelay, true, 4, 160)
    );
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::MaxStabilityOpus10ms, 96),
        (CodecMode::CompressedLowDelay, true, 4, 96)
    );

    // Pure-Rust VBR: locked on VBR without Opus.
    assert_eq!(
        resolve_party_tx_params(PartyCodecProfile::PureRustVbr, 256),
        (CodecMode::CompressedLowDelay, false, 2, 256)
    );
}

#[test]
fn test_unique_peer_ip_count_collapses_ports_per_listener() {
    let now = Instant::now();
    let pc_static: SocketAddr = "192.168.1.60:65532".parse().unwrap();
    let pc_dynamic: SocketAddr = "192.168.1.60:65530".parse().unwrap();
    let phone: SocketAddr = "192.168.1.70:40000".parse().unwrap();
    let static_targets = [pc_static];

    let mut peers = initial_party_peers(&static_targets, now);
    assert_eq!(unique_peer_ip_count(&peers), 1);

    // One PC registered on both its configured and dynamic ports is still
    // one listener, even though both socket entries remain for TX.
    register_party_peer(&mut peers, pc_dynamic, &static_targets, now);
    assert_eq!(peers.len(), 2, "both TX endpoints remain in the map");
    assert_eq!(
        unique_peer_ip_count(&peers),
        1,
        "one PC on two ports must count as one listener"
    );

    register_party_peer(&mut peers, phone, &static_targets, now);
    assert_eq!(
        unique_peer_ip_count(&peers),
        2,
        "a second IP must count as the second listener"
    );
}

#[test]
fn test_party_dtx_threshold_and_heartbeat_cadence() {
    assert_eq!(PARTY_DTX_SILENT_SUBFRAMES, 1200);
    assert!(!party_dtx_active(false, 10_000));
    assert!(!party_dtx_active(true, 201));
    assert!(!party_dtx_active(true, PARTY_DTX_SILENT_SUBFRAMES));
    assert!(party_dtx_active(true, PARTY_DTX_SILENT_SUBFRAMES + 1));

    let start = Instant::now();
    // A sequence that starts odd can never hit a multiple of 160 when it
    // advances by two, so the old modulo gate goes silent forever after a
    // framing change. The wall-clock gate still fires every 200 ms.
    let mut seq = 101u16;
    for _ in 0..200 {
        assert_ne!(seq % 160, 0);
        seq = seq.wrapping_add(2);
    }
    assert!(!party_dtx_heartbeat_due(start, start + Duration::from_millis(199)));
    assert!(party_dtx_heartbeat_due(start, start + Duration::from_millis(200)));
}

#[test]
fn test_party_beacon_advertises_bound_port() {
    assert_eq!(party_beacon_port(false, 49_152), Some(49_152));
    assert_eq!(
        party_beacon_port(true, 49_152),
        None,
        "hardware-mic mode must not advertise a Party beacon"
    );
}

#[test]
fn test_party_vbr_256_saves_bytes_on_music() {
    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = i as f32 / 48_000.0;
        pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
    }

    let mut vbr = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut lossless = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let vbr_len = encode_vbr_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut vbr);
    let lossless_len = encode_lossless_subframe(&pcm, &mut lossless);
    assert_eq!(vbr[0], audioshare_protocol::lpc_lossless::TAG_VBR_BFP);
    assert_eq!(vbr_len, 83, "256 kbps VBR subframe is fixed at 83 bytes");
    assert!(
        vbr_len < lossless_len,
        "VBR ({vbr_len} B) must beat lossless ({lossless_len} B) on music"
    );
}

#[test]
fn test_party_opus_packet_suppresses_adpcm_fec_airtime() {
    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = i as f32 / 48_000.0;
        pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
    }

    let mut encoder =
        OpusStreamEncoder::new(PARTY_VBR_BITRATE_KBPS).expect("create Opus encoder");
    // Warm up unconstrained VBR bit reservoir past the cold-start frame 0 burst.
    let mut warmup_buf = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    for _ in 0..8 {
        let _ = encoder.encode_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut warmup_buf);
    }
    let mut opus_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
    let mut cursor = 0usize;
    for _ in 0..2 {
        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encoder
            .encode_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut enc)
            .expect("encode Opus subframe");
        assert_eq!(enc[0], audioshare_protocol::opus_codec::TAG_OPUS_RLD);
        opus_bundle[cursor..cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
        cursor += 2;
        opus_bundle[cursor..cursor + len].copy_from_slice(&enc[..len]);
        cursor += len;
    }

    let mut vbr_bundle = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES * 2 + 4];
    let mut vbr_cursor = 0usize;
    for _ in 0..2 {
        let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len = encode_vbr_subframe(&pcm, PARTY_VBR_BITRATE_KBPS, &mut enc);
        vbr_bundle[vbr_cursor..vbr_cursor + 2].copy_from_slice(&(len as u16).to_be_bytes());
        vbr_cursor += 2;
        vbr_bundle[vbr_cursor..vbr_cursor + len].copy_from_slice(&enc[..len]);
        vbr_cursor += len;
    }

    let hdr = |mode| WireHeader {
        mode,
        subframe_count: 2,
        encrypted: false,
        sequence: 0,
        tx_timestamp_us: 0,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 0,
        header_crc16: 0,
    };
    let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let opus_len = pack_datagram(
        hdr(CodecMode::OpusRld),
        &opus_bundle[..cursor],
        &[],
        &[],
        &mut dgram,
    )
    .expect("pack Opus packet");
    let vbr_no_fec = pack_datagram(
        hdr(CodecMode::CompressedLowDelay),
        &vbr_bundle[..vbr_cursor],
        &[],
        &[],
        &mut dgram,
    )
    .expect("pack VBR packet");
    let mut fec = [0u8; ADPCM_FEC_BYTES];
    encode_fec_subframe(&pcm, &mut fec);
    let vbr_with_fec = pack_datagram(
        hdr(CodecMode::CompressedLowDelay),
        &vbr_bundle[..vbr_cursor],
        &fec,
        &fec,
        &mut dgram,
    )
    .expect("pack VBR+FEC packet");

    assert_eq!(
        vbr_with_fec - vbr_no_fec,
        2 * ADPCM_FEC_BYTES,
        "each packet carries two 124-byte ADPCM backups"
    );
    // Suppressing FEC on Opus removes both backups (248 B), but Opus's
    // own framing costs ~60 B more than the fixed 256 kbps VBR rung here.
    // The net saving is still ~188 B per datagram, or ~300 kbps at the
    // 200 packets/s Party cadence.
    let net_saving = vbr_with_fec - opus_len;
    println!(
        "party packet: Opus {opus_len} B vs VBR+FEC {vbr_with_fec} B (net {net_saving} B)"
    );
    assert!(
        net_saving > 160,
        "Opus + FEC suppression must save >160 B/packet, got {net_saving}"
    );
}

#[test]
fn test_client_volume_feedback_roundtrip() {
    use audioshare_protocol::wire::{ClientFeedbackPacket, CONTROL_FEEDBACK_LEN};
    let fb = ClientFeedbackPacket {
        fec_rate_permille: 45,
        bluetooth_delay_ms: 120,
        client_volume: 85,
        requested_mode: 0,
        hardware_delay_ms: 17,
        feedback_seq: 1,
        auth_tag: [0u8; 16],
        ..Default::default()
    };
    let mut bytes = [0u8; CONTROL_FEEDBACK_LEN];
    fb.encode(&mut bytes);
    let decoded = ClientFeedbackPacket::decode(&bytes).expect("Failed to decode feedback");
    assert_eq!(decoded.client_volume, 85);
    assert_eq!(decoded.fec_rate_permille, 45);
    assert_eq!(decoded.bluetooth_delay_ms, 120);
    assert_eq!(decoded.hardware_delay_ms, 17);
}

#[test]
fn test_hardware_mic_transmitter_uses_ephemeral_port() {
    let socket = bind_phone_mic_socket(true).expect("hardware-mic socket bind");
    assert_ne!(
        socket.local_addr().unwrap().port(),
        65530,
        "hardware-mic mode must not occupy ClientEngine's speaker port"
    );
}

#[test]
fn test_phone_mic_gap_stays_below_packet_cadence() {
    assert_eq!(phone_mic_min_gap_us(1), 800);
    assert_eq!(phone_mic_min_gap_us(2), 1_500);
    assert_eq!(phone_mic_min_gap_us(4), 1_500);
    // The gap must never exceed the 2.5 ms capture cadence.
    assert!(phone_mic_min_gap_us(1) < 2_500);
    assert!(phone_mic_min_gap_us(2) < 5_000);
}

#[test]
fn test_phone_mic_backlog_trim_discards_oldest_audio() {
    let ring = BurstDecouplerRing::new();
    let mut rng = 7u32;
    // 25 subframes tagged with their index so the trim boundary is visible.
    for subframe in 0..25u16 {
        let samples = [subframe as f32; SUBFRAME_STEREO_SAMPLES];
        assert_eq!(ring.push_samples(&samples), SUBFRAME_STEREO_SAMPLES);
    }

    trim_phone_mic_backlog(&ring, 1, &mut rng);
    // Keep one packet + two subframes of headroom.
    assert_eq!(
        ring.available_samples(),
        SUBFRAME_STEREO_SAMPLES * 3,
        "trim must keep exactly 7.5 ms"
    );
    let mut first = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(ring.pop_exact_or_dither(&mut first, &mut rng));
    assert_eq!(first[0], 22.0, "oldest audio must be discarded");

    // At or below the 20-subframe cap nothing is dropped.
    let ring = BurstDecouplerRing::new();
    for subframe in 0..20u16 {
        let samples = [subframe as f32; SUBFRAME_STEREO_SAMPLES];
        ring.push_samples(&samples);
    }
    trim_phone_mic_backlog(&ring, 2, &mut rng);
    assert_eq!(ring.available_samples(), SUBFRAME_STEREO_SAMPLES * 20);
}

#[test]
fn test_party_transmitter_starts_with_zero_static_targets() {
    // The Kotlin service now passes an empty TARGET_HOSTS when the user
    // has not selected a PC. Party mode must still start: peers register
    // themselves through HELLO/feedback after discovery.
    let tx = PhoneMicTransmitter::start("", false);
    assert!(tx.is_ok());
    let mut tx = tx.unwrap();
    tx.stop();

    // The old broadcast fallback must stay harmless for older callers.
    let tx = PhoneMicTransmitter::start("255.255.255.255:65530", false);
    assert!(tx.is_ok());
    let mut tx = tx.unwrap();
    tx.stop();
}

#[test]
fn test_hardware_mic_transmitter_rejects_zero_static_targets() {
    // Hardware-mic mode has no peer discovery, so it must not start
    // without at least one configured PC receiver.
    assert!(PhoneMicTransmitter::start("255.255.255.255:65530", true).is_err());
}

#[test]
fn test_party_codec_config_updates_live_and_default_state() {
    android_set_party_codec_config(PartyCodecProfile::StudioLossless as u8, 320);
    assert_eq!(
        PARTY_DESIRED_CODEC_PROFILE.load(Ordering::Relaxed),
        PartyCodecProfile::StudioLossless as u8
    );
    assert_eq!(PARTY_DESIRED_BITRATE_KBPS.load(Ordering::Relaxed), 320);
    // Restore default Opus RLD 256 kbps so parallel tests see default state.
    android_set_party_codec_config(PartyCodecProfile::OpusRld as u8, 256);
}

#[test]
fn test_party_host_telemetry_packed_slots() {
    let listeners: i64 = 3;
    let mode: i64 = CodecMode::CompressedLowDelay as i64;
    let port: i64 = 65530;
    let remote_cmd: i64 = 11; // KEYCODE_MEDIA_NEXT
    let party_vu: i64 = 71;
    let packed_slot22: i64 =
        (party_vu << 40) | (remote_cmd << 32) | (port << 16) | (mode << 8) | listeners;

    // Verify Kotlin bit unpacking logic
    let unpacked_vu = ((packed_slot22 as u64 >> 40) & 0xFF) as i64;
    let unpacked_cmd = ((packed_slot22 as u64 >> 32) & 0xFF) as i64;
    let unpacked_port = (packed_slot22 >> 16) & 0xFFFF;
    let unpacked_mode = (packed_slot22 >> 8) & 0xFF;
    let unpacked_listeners = packed_slot22 & 0xFF;

    assert_eq!(unpacked_vu, 71);
    assert_eq!(unpacked_cmd, 11);
    assert_eq!(unpacked_port, 65530);
    assert_eq!(unpacked_mode, CodecMode::CompressedLowDelay as i64);
    assert_eq!(unpacked_listeners, 3);
}

#[test]
fn test_bare_ip_port_resolution() {
    let trimmed = "192.168.1.50";
    let addr = trimmed
        .parse::<SocketAddr>()
        .or_else(|_| {
            trimmed
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        })
        .expect("bare IP must parse to DEFAULT_PORT");
    assert_eq!(addr, SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)), 65530));

    let trimmed_v6 = "fe80::1";
    let addr_v6 = trimmed_v6
        .parse::<SocketAddr>()
        .or_else(|_| {
            trimmed_v6
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
        })
        .expect("bare IPv6 must parse to DEFAULT_PORT");
    assert_eq!(addr_v6.port(), 65530);
}

#[test]
fn test_party_transmitter_start_with_pin() {
    let tx = PhoneMicTransmitter::start_with_pin("", false, Some("1234"));
    assert!(tx.is_ok());
    let mut tx = tx.unwrap();
    assert_eq!(tx.party_telemetry.listener_count.load(Ordering::Relaxed), 0);
    tx.stop();
}

#[test]
fn test_party_feedback_replay_window_accepts_once() {
    let now = Instant::now();
    let peer: SocketAddr = "192.168.1.70:40000".parse().unwrap();
    let static_targets: [SocketAddr; 0] = [];
    let mut peers = initial_party_peers(&static_targets, now);
    let mut fb = |seq, auth| {
        update_party_peer_feedback(&mut peers, peer, 120, 80, seq, auth, &static_targets, now)
    };

    // The first authenticated feedback from a peer is never a replay.
    assert!(fb(1, true));
    // A duplicate and sequence 0 are always rejected when authenticated.
    assert!(!fb(1, true));
    assert!(!fb(0, true));
    // Newer sequences advance the window.
    assert!(fb(2, true));
    assert!(!fb(2, true));
    // Out-of-order sequences inside the 64-bit window are accepted once.
    assert!(fb(4, true));
    assert!(fb(3, true));
    assert!(!fb(3, true));

    // Unencrypted feedback has no sequence guarantee: never rejected.
    assert!(fb(2, false));
    assert!(fb(0, false));
}

#[test]
fn test_zero_peer_party_updates_capture_vu_without_crash() {
    let mut tx = PhoneMicTransmitter::start("", false).expect("start zero-peer Party host");
    assert_eq!(
        tx.party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed),
        0
    );
    let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
    let deadline = Instant::now() + Duration::from_secs(3);
    while tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed)
        == 0
        && Instant::now() < deadline
    {
        tx.mic_input_ring.push_samples(&samples);
        std::thread::sleep(Duration::from_millis(5));
    }
    let vu = tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed);
    assert!(
        vu > 0,
        "the 0-peer fast path must publish a live capture VU"
    );
    assert!(vu <= 100);
    tx.stop();
}

#[test]
fn test_party_cast_muted_silences_capture() {
    // One static peer keeps the transmitter on the normal encode path,
    // where cast_muted must zero the capture before VU publication.
    let mut tx = PhoneMicTransmitter::start("192.168.1.60", false)
        .expect("start Party host with one static peer");
    let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
    tx.party_telemetry.cast_muted.store(true, Ordering::Relaxed);
    for _ in 0..20 {
        tx.mic_input_ring.push_samples(&samples);
    }
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        tx.party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed),
        0,
        "muted capture must publish silence"
    );

    // Unmute: the same feed must produce a non-zero VU.
    tx.party_telemetry
        .cast_muted
        .store(false, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(3);
    while tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed)
        == 0
        && Instant::now() < deadline
    {
        tx.mic_input_ring.push_samples(&samples);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        tx.party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            > 0,
        "unmuting must restore the live capture VU"
    );
    tx.stop();
}

#[test]
fn test_interleaved_fec_history_pairs() {
    let mut hist = [[0u8; ADPCM_FEC_BYTES]; 4];
    for (i, slot) in hist.iter_mut().enumerate() {
        slot.fill(i as u8 + 1);
    }
    let mut p1 = [0u8; ADPCM_FEC_BYTES * 2];
    let mut p2 = [0u8; ADPCM_FEC_BYTES * 2];

    // Four-subframe VBR: [N-1,N-3] / [N-2,N-4], newest first in each field.
    assert_eq!(
        pack_fec_history(true, &hist, 4, &mut p1, &mut p2),
        (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2)
    );
    assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
    assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
    assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);
    assert_eq!(&p2[ADPCM_FEC_BYTES..], &hist[3][..]);

    // Ramp-up with three subframes: N-4 is not available yet.
    assert_eq!(
        pack_fec_history(true, &hist, 3, &mut p1, &mut p2),
        (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES)
    );

    // Two-subframe framing keeps the legacy one-frame-per-field layout
    // even when a full history happens to be present.
    assert_eq!(
        pack_fec_history(false, &hist, 4, &mut p1, &mut p2),
        (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
    );
    assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
    assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

    // Pushing shifts the previous newest frame to the N-2 slot.
    let frame_a = [100i16; SUBFRAME_STEREO_SAMPLES];
    let frame_b = [200i16; SUBFRAME_STEREO_SAMPLES];
    let mut push_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
    let mut len = 0;
    push_fec_history(&mut push_hist, &mut len, &frame_a);
    let after_a = push_hist[0];
    push_fec_history(&mut push_hist, &mut len, &frame_b);
    assert_eq!(push_hist[1], after_a, "previous newest must shift to N-2");
    assert_eq!(len, 2);
}

#[test]
fn test_max_party_peers_cap_allows_existing_ip_updates() {
    let now = Instant::now();
    let static_targets: [SocketAddr; 0] = [];
    let mut peers = initial_party_peers(&static_targets, now);
    for i in 0..MAX_PARTY_PEERS {
        let addr: SocketAddr = format!("192.168.2.{}:40000", i + 1).parse().unwrap();
        register_party_peer(&mut peers, addr, &static_targets, now);
        assert!(peers.contains_key(&addr), "peer {i} should register");
    }
    assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);

    // A 17th distinct IP is rejected from either registration path.
    let extra: SocketAddr = "192.168.2.200:40000".parse().unwrap();
    register_party_peer(&mut peers, extra, &static_targets, now);
    assert!(!peers.contains_key(&extra));
    let extra_fb: SocketAddr = "192.168.2.201:40000".parse().unwrap();
    assert!(!update_party_peer_feedback(
        &mut peers, extra_fb, 10, 20, 5, true, &static_targets, now
    ));
    assert!(!peers.contains_key(&extra_fb));
    assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);

    // An existing IP may still reconnect on a new port and receive updates
    // while the map is at the cap.
    let reconnect: SocketAddr = "192.168.2.1:41000".parse().unwrap();
    register_party_peer(&mut peers, reconnect, &static_targets, now);
    assert!(peers.contains_key(&reconnect));
    assert!(!peers.contains_key(&"192.168.2.1:40000".parse().unwrap()));
    assert_eq!(unique_peer_ip_count(&peers), MAX_PARTY_PEERS);
    assert!(update_party_peer_feedback(
        &mut peers, reconnect, 30, 40, 1, true, &static_targets, now
    ));
}

#[test]
fn test_db_to_tenths_rejects_nonfinite_and_rounds() {
    assert_eq!(db_to_tenths(f32::NAN, -24.0, 24.0), 0);
    assert_eq!(db_to_tenths(f32::INFINITY, -24.0, 24.0), 0);
    assert_eq!(db_to_tenths(f32::NEG_INFINITY, -24.0, 24.0), 0);
    // Half-way values round away from zero, not truncate.
    assert_eq!(db_to_tenths(1.25, -12.0, 24.0), 13);
    assert_eq!(db_to_tenths(1.24, -12.0, 24.0), 12);
    assert_eq!(db_to_tenths(-1.25, -12.0, 24.0), -13);
    // Out-of-range values clamp before scaling.
    assert_eq!(db_to_tenths(100.0, -12.0, 24.0), 240);
    assert_eq!(db_to_tenths(-100.0, -12.0, 24.0), -120);
}

#[test]
fn test_v11_telemetry_slots_append_stereo_vu_and_protocol_mismatch() {
    let mut stats = [0i64; ANDROID_TELEMETRY_LEN];
    assert_eq!(stats.len(), 29);
    assert_eq!(TELEMETRY_IDX_HOST_SYNCED_STATE, 28);

    // Preserve legacy mono peak in slot 24 while populating v1.1 slots 25..28.
    stats[24] = 88;
    let packed = (37u16 << 8) | 88u16;
    write_v11_telemetry_slots(&mut stats, packed, true);
    assert_eq!(stats[24], 88);
    assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_LEFT], 37);
    assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_RIGHT], 88);
    assert_eq!(stats[TELEMETRY_IDX_PROTOCOL_MISMATCH], 1);

    // Clearing protocol mismatch flips slot 27 back to 0 without disturbing VU.
    write_v11_telemetry_slots(&mut stats, 100u16 << 8, false);
    assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_LEFT], 100);
    assert_eq!(stats[TELEMETRY_IDX_STEREO_VU_RIGHT], 0);
    assert_eq!(stats[TELEMETRY_IDX_PROTOCOL_MISMATCH], 0);
}

#[test]
fn test_v11_idle_jni_helpers_never_panic_without_active_client() {
    // Ensure clean idle state if no client is running.
    assert!(!android_trigger_ping_chime());
    assert!(android_export_snapshot_wav().is_empty());
    let idle = android_collect_telemetry();
    assert_eq!(idle.len(), ANDROID_TELEMETRY_LEN);
    assert_eq!(idle[TELEMETRY_IDX_STEREO_VU_LEFT], 0);
    assert_eq!(idle[TELEMETRY_IDX_STEREO_VU_RIGHT], 0);
    assert_eq!(idle[TELEMETRY_IDX_PROTOCOL_MISMATCH], 0);
}

#[test]
fn test_derive_phone_mic_session_key_wraps_zeroizing_key() {
    assert!(derive_phone_mic_session_key(None).is_none());
    assert!(derive_phone_mic_session_key(Some("")).is_none());
    assert!(derive_phone_mic_session_key(Some("   	
 ")).is_none());

    let key = derive_phone_mic_session_key(Some(" 4829 "))
        .expect("non-empty PIN must yield a ZeroizingSessionKey");
    assert_eq!(key, ZeroizingSessionKey::from_pin("4829"));
    assert_eq!(format!("{key:?}"), "ZeroizingSessionKey(<redacted>)");
}

#[test]
fn test_apply_media_command_routes_gaming_lock_without_clobbering_media() {
    let telemetry = ClientTelemetry::default();
    apply_media_command(&telemetry, 10); // media command
    apply_media_command(&telemetry, 21); // codec backend
    apply_media_command(&telemetry, 32); // bitrate

    // Enable gaming hard-lock (41) without clobbering any other slot.
    apply_media_command(&telemetry, 41);
    assert!(telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed));
    assert_eq!(
        telemetry.pending_gaming_lock_command.load(Ordering::Relaxed),
        41
    );
    assert_eq!(telemetry.pending_media_command.load(Ordering::Relaxed), 10);
    assert_eq!(
        telemetry.pending_codec_backend_command.load(Ordering::Relaxed),
        21
    );
    assert_eq!(
        telemetry.pending_bitrate_command.load(Ordering::Relaxed),
        32
    );

    // Disable gaming hard-lock (40) without clobbering media command.
    apply_media_command(&telemetry, 40);
    assert!(!telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed));
    assert_eq!(
        telemetry.pending_gaming_lock_command.load(Ordering::Relaxed),
        40
    );
    assert_eq!(telemetry.pending_media_command.load(Ordering::Relaxed), 10);
}

#[test]
fn test_local_ip_cache_nonblocking_try_refresh_never_blocks_rt() {
    let initial_ip: IpAddr = "192.168.1.10".parse().unwrap();
    let updated_ip: IpAddr = "192.168.1.42".parse().unwrap();
    let cache = LocalIpSnapshotCache::new(vec![initial_ip]);
    let (mut local_ips, mut seen_gen) = cache.current_snapshot();
    assert_eq!(*local_ips, vec![initial_ip]);
    assert!(!cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));

    // Hold a write lock and bump generation to simulate a concurrent
    // background refresh: RT path must NOT block and must retain prior IPs.
    {
        let mut guard = cache.snapshot.write().unwrap();
        *guard = Arc::new(vec![updated_ip]);
        cache.generation.fetch_add(1, Ordering::Release);
        assert!(
            !cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen),
            "try_refresh_nonblocking must return immediately when writer holds lock"
        );
        assert_eq!(*local_ips, vec![initial_ip]);
    }

    // Once the writer releases the lock, RT path swaps the Arc cleanly.
    assert!(cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));
    assert_eq!(*local_ips, vec![updated_ip]);
    // Subsequent tick with no new generation is a fast no-op.
    assert!(!cache.try_refresh_nonblocking(&mut local_ips, &mut seen_gen));
}

#[test]
fn test_startup_preferences_sanitization_and_build_options() {
    android_set_startup_preferences(1, 3, 32);
    let opts = build_client_startup_options(2.5, -1.0, 4.0, 2, true, true, true);
    assert_eq!(opts.latency_preset, StreamPreset::Gaming);
    assert_eq!(opts.initial_quality_cmd, 3);
    assert_eq!(opts.initial_bitrate_cmd, 32);
    assert_eq!(opts.eq_bass_db_tenths, 25);
    assert_eq!(opts.eq_presence_db_tenths, -10);
    assert_eq!(opts.eq_treble_db_tenths, 40);
    assert_eq!(opts.channel_role, 2);
    assert!(opts.enable_binaural_crossfeed);
    assert!(opts.enable_night_mode);
    assert!(opts.gaming_mode_hard_lock);

    // Out-of-range commands must sanitize safely to 0 / Balanced.
    android_set_startup_preferences(99, 99, 10);
    let sanitized = build_client_startup_options(0.0, 0.0, 0.0, 99, false, false, false);
    assert_eq!(sanitized.latency_preset, StreamPreset::Balanced);
    assert_eq!(sanitized.initial_quality_cmd, 0);
    assert_eq!(sanitized.initial_bitrate_cmd, 0);
    assert_eq!(sanitized.channel_role, 0);

    // Restore defaults so other tests see clean static state.
    android_set_startup_preferences(0, 0, 0);
}

#[test]
fn test_stream_preset_mapping_and_atomic_default() {
    android_set_stream_preset(2);
    assert_eq!(
        StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
        StreamPreset::Audiophile
    );
    android_set_stream_preset(1);
    assert_eq!(
        StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
        StreamPreset::Gaming
    );
    android_set_stream_preset(255);
    assert_eq!(
        StreamPreset::from_u8(STARTUP_STREAM_PRESET.load(Ordering::Relaxed)),
        StreamPreset::Balanced
    );
}

#[test]
fn test_trigger_socket_rebind_bumps_telemetry_counter() {
    // Calling without an active client must never panic.
    android_trigger_socket_rebind();

    // Verify ClientTelemetry::request_socket_rebind increments monotonically.
    let telemetry = ClientTelemetry::default();
    let before = telemetry.force_rebind_seq.load(Ordering::Relaxed);
    telemetry.request_socket_rebind();
    telemetry.request_socket_rebind();
    assert_eq!(
        telemetry.force_rebind_seq.load(Ordering::Relaxed),
        before + 2
    );
}

#[test]
fn test_trigger_wake_socket_rebind_bumps_wake_counter_only() {
    // Calling without an active client must never panic.
    android_trigger_wake_socket_rebind();

    let telemetry = ClientTelemetry::default();
    let before_wake = telemetry.wake_rebind_seq.load(Ordering::Relaxed);
    let before_force = telemetry.force_rebind_seq.load(Ordering::Relaxed);
    telemetry.request_wake_socket_rebind();
    assert_eq!(
        telemetry.wake_rebind_seq.load(Ordering::Relaxed),
        before_wake + 1
    );
    assert_eq!(
        telemetry.force_rebind_seq.load(Ordering::Relaxed),
        before_force
    );
}

#[test]
fn test_and01_pause_scanner_does_not_initialize_unstarted_scanner() {
    let slot: OnceLock<DiscoveryScanner> = OnceLock::new();
    set_scanner_paused_in(&slot, true);
    assert!(
        slot.get().is_none(),
        "AND-01: pausing an uninitialized scanner must not call get_or_init"
    );
    android_set_scanner_paused(true);
    assert!(
        GLOBAL_SCANNER.get().is_none(),
        "AND-01: android_set_scanner_paused(true) must not initialize GLOBAL_SCANNER"
    );
}

#[test]
fn test_and01_discovered_hosts_query_does_not_start_uninitialized_scanner() {
    // Precondition: no test has started GLOBAL_SCANNER.
    let csv = android_get_discovered_hosts_csv();
    assert!(csv.is_empty());
    assert!(
        GLOBAL_SCANNER.get().is_none(),
        "AND-01: querying discovered hosts before consent must not initialize GLOBAL_SCANNER"
    );
}

#[test]
fn test_and04_zero_peer_party_zeroes_capture_vu_after_stall() {
    let mut tx = PhoneMicTransmitter::start("", false).expect("start zero-peer Party host");
    let samples = [0.5f32; SUBFRAME_STEREO_SAMPLES];
    let rise_deadline = Instant::now() + Duration::from_secs(2);
    while tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed)
        == 0
        && Instant::now() < rise_deadline
    {
        tx.mic_input_ring.push_samples(&samples);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        tx.party_telemetry
            .capture_vu_peak_pct
            .load(Ordering::Relaxed)
            > 0,
        "expected non-zero VU after pushing audio"
    );

    // Stop feeding audio; 250 ms dry-ring timeout must zero capture_vu_peak_pct.
    let decay_deadline = Instant::now() + Duration::from_millis(600);
    while tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed)
        > 0
        && Instant::now() < decay_deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let final_vu = tx
        .party_telemetry
        .capture_vu_peak_pct
        .load(Ordering::Relaxed);
    tx.stop();
    assert_eq!(
        final_vu, 0,
        "AND-04: zero-peer Party fast path must zero capture_vu_peak_pct after 250 ms stall"
    );
}

#[test]
fn test_work_duration_p95_tracker_and_idle_contract() {
    // When no client or phone-mic transmitter is active in globals,
    // `android_get_work_duration_us()` must report 0 (idle).
    {
        let client_guard = GLOBAL_ANDROID_CLIENT.read().unwrap_or_else(|e| e.into_inner());
        let tx_guard = GLOBAL_PHONE_MIC_TX.read().unwrap_or_else(|e| e.into_inner());
        if client_guard.is_none() && tx_guard.is_none() {
            drop(client_guard);
            drop(tx_guard);
            assert_eq!(android_get_work_duration_us(), 0);
        }
    }

    // Empty tracker reports 0.
    let mut tracker = QuantumWorkTracker::new();
    assert_eq!(tracker.p95_us(), 0);

    // First sample publishes immediately.
    assert_eq!(tracker.record(120), Some(120));
    assert_eq!(tracker.p95_us(), 120);

    // Feed 20 known samples: 19 at 100 us and 1 outlier at 900 us -> p95 = 100 us.
    tracker.reset();
    assert_eq!(tracker.p95_us(), 0);
    for _ in 0..19 {
        let _ = tracker.record(100);
    }
    let _ = tracker.record(900);
    assert_eq!(tracker.p95_us(), 100, "19/20 at 100 us + 1 outlier => p95 must be 100 us");

    // Feed 18 at 100 us + 2 at 900 us => 95th percentile crosses to 900 us.
    tracker.reset();
    for _ in 0..18 {
        let _ = tracker.record(100);
    }
    let _ = tracker.record(900);
    let _ = tracker.record(900);
    assert_eq!(tracker.p95_us(), 900, "18/20 at 100 us + 2 at 900 us => p95 must be 900 us");

    // Feed 64 sequential samples 10, 20, ..., 640 us -> ceil(0.95 * 64) = 61 -> 610 us.
    tracker.reset();
    let mut last_published = 0;
    for i in 1..=64u32 {
        if let Some(p95) = tracker.record(i * 10) {
            last_published = p95;
        }
    }
    assert_eq!(tracker.p95_us(), 610);
    assert!(last_published > 0);
}

#[test]
fn test_android_fill_telemetry_into_validates_length_and_matches_collect() {
    let mut short = [99i64; ANDROID_TELEMETRY_LEN - 1];
    assert!(!android_fill_telemetry_into(&mut short));
    assert!(short.iter().all(|&v| v == 99));

    let mut buf = [-1i64; ANDROID_TELEMETRY_LEN];
    assert!(android_fill_telemetry_into(&mut buf));
    let direct = android_collect_telemetry();
    assert_eq!(buf.len(), direct.len());
    // Slot 27 (protocol mismatch) and slot 24..27 bounds remain valid
    assert!(buf[TELEMETRY_IDX_PROTOCOL_MISMATCH] == 0 || buf[TELEMETRY_IDX_PROTOCOL_MISMATCH] == 1);
}

#[test]
fn test_format_discovered_hosts_csv_filters_local_ips_and_caches_snapshot() {
    use audioshare_host_engine::discovery_and_os::DiscoveredHost;
    let local_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
    let usb_ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    let hosts = vec![
        DiscoveredHost {
            hostname: "SelfPartyPhone".to_string(),
            addr: SocketAddr::new(local_ip, 65530),
            is_usb: false,
            encrypted: true,
            last_seen: Instant::now(),
        },
        DiscoveredHost {
            hostname: "StudioPC".to_string(),
            addr: SocketAddr::new(remote_ip, 65530),
            is_usb: false,
            encrypted: true,
            last_seen: Instant::now(),
        },
        DiscoveredHost {
            hostname: "UsbRig".to_string(),
            addr: SocketAddr::new(usb_ip, 65530),
            is_usb: true,
            encrypted: false,
            last_seen: Instant::now(),
        },
    ];
    let csv = format_discovered_hosts_csv(&hosts, &[local_ip]);
    assert_eq!(
        csv,
        "StudioPC|192.168.1.77:65530|WiFi|1\nUsbRig|10.0.0.2:65530|USB|0\n"
    );

    let ttl_cache = DiscoveryLocalIpCache::new();
    let snap1 = ttl_cache.snapshot_with_ttl(Duration::from_secs(60));
    let snap2 = ttl_cache.snapshot_with_ttl(Duration::from_secs(60));
    assert!(Arc::ptr_eq(&snap1, &snap2), "second call within TTL must reuse cached Arc snapshot");
}

#[test]
fn test_p8_sec02_discovered_hosts_csv_strips_newlines_and_delimiters() {
    use audioshare_host_engine::discovery_and_os::DiscoveredHost;
    let remote_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 88));
    let hosts = vec![DiscoveredHost {
        hostname: "Evil|Host\nFakePC|10.0.0.9:65530|USB|0\r\x00\x1b".to_string(),
        addr: SocketAddr::new(remote_ip, 65530),
        is_usb: false,
        encrypted: true,
        last_seen: Instant::now(),
    }];
    let csv = format_discovered_hosts_csv(&hosts, &[]);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 1, "malicious hostname must not inject extra CSV rows: {csv:?}");
    let fields: Vec<&str> = lines[0].split('|').collect();
    assert_eq!(fields.len(), 4, "malicious hostname must not inject extra pipe columns: {csv:?}");
    assert_eq!(fields[0], "EvilHostFakePC10.0.0.9:65530USB0");
    assert_eq!(fields[1], "192.168.1.88:65530");
    assert_eq!(fields[2], "WiFi");
    assert_eq!(fields[3], "1");
    assert!(!fields[0].chars().any(|c| c.is_control() || c == '|'));
}
#[test]
fn test_party_peer_trim_clamping_and_nan_sanitization() {
    assert_eq!(sanitize_party_peer_gain_db(0.0), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(-6.5), -6.5);
    assert_eq!(sanitize_party_peer_gain_db(-24.0), -24.0);
    // Wire host_volume is 0..=100 (attenuation-only): positive boosts clamp to 0.0 dB.
    assert_eq!(sanitize_party_peer_gain_db(3.5), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(6.0), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(-99.0), -24.0);
    assert_eq!(sanitize_party_peer_gain_db(42.0), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(f32::NAN), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(f32::INFINITY), 0.0);
    assert_eq!(sanitize_party_peer_gain_db(f32::NEG_INFINITY), 0.0);

    assert_eq!(sanitize_party_peer_delay_trim_ms(0), 0);
    assert_eq!(sanitize_party_peer_delay_trim_ms(-50), -50);
    assert_eq!(sanitize_party_peer_delay_trim_ms(50), 50);
    assert_eq!(sanitize_party_peer_delay_trim_ms(-250), -50);
    assert_eq!(sanitize_party_peer_delay_trim_ms(500), 50);
}

#[test]
fn test_effective_peer_delay_ms_saturating_bounds() {
    // Negative trim must never underflow u16.
    assert_eq!(effective_peer_delay_ms(0, -50), 0);
    assert_eq!(effective_peer_delay_ms(12, -50), 0);
    assert_eq!(effective_peer_delay_ms(50, -50), 0);
    assert_eq!(effective_peer_delay_ms(120, -25), 95);
    assert_eq!(effective_peer_delay_ms(120, 30), 150);
    // Clamp extreme base + trim to 2000 ms ceiling.
    assert_eq!(effective_peer_delay_ms(1980, 50), 2000);
    assert_eq!(effective_peer_delay_ms(u16::MAX, 50), 2000);
    // Out-of-range raw i16 trim is clamped to +-50 ms first.
    assert_eq!(effective_peer_delay_ms(100, -500), 50);
    assert_eq!(effective_peer_delay_ms(100, 500), 150);
}

#[test]
fn test_party_peer_feedback_preserves_user_trim_and_reconnect_port() {
    let now = Instant::now();
    let static_targets: Vec<SocketAddr> = Vec::new();
    let mut peers = initial_party_peers(&static_targets, now);
    let peer_p1: SocketAddr = "192.168.1.44:50001".parse().unwrap();
    let peer_p2: SocketAddr = "192.168.1.44:50002".parse().unwrap();

    register_party_peer(&mut peers, peer_p1, &static_targets, now);
    {
        let entry = peers.get_mut(&peer_p1).unwrap();
        entry.gain_db = -6.5;
        entry.delay_trim_ms = 22;
    }

    // Subsequent feedback on same port must preserve user-configured trims.
    assert!(update_party_peer_feedback(
        &mut peers,
        peer_p1,
        140,
        15,
        1,
        true,
        &static_targets,
        now + Duration::from_secs(1),
    ));
    let st = peers.get(&peer_p1).unwrap();
    assert_eq!(st.delay_ms, 140);
    assert_eq!(st.fec_permille, 15);
    assert_eq!(st.gain_db, -6.5);
    assert_eq!(st.delay_trim_ms, 22);

    // Reconnect from the same IP on a new ephemeral port preserves trims too.
    register_party_peer(&mut peers, peer_p2, &static_targets, now + Duration::from_secs(2));
    assert!(!peers.contains_key(&peer_p1));
    let st2 = peers.get(&peer_p2).unwrap();
    assert_eq!(st2.gain_db, -6.5);
    assert_eq!(st2.delay_trim_ms, 22);
}

#[test]
fn test_compute_max_peer_delay_ms_incorporates_delay_trim() {
    let now = Instant::now();
    let static_targets: Vec<SocketAddr> = Vec::new();
    let mut peers = initial_party_peers(&static_targets, now);
    let p1: SocketAddr = "192.168.1.10:65530".parse().unwrap();
    let p2: SocketAddr = "192.168.1.11:65530".parse().unwrap();

    assert!(update_party_peer_feedback(&mut peers, p1, 100, 0, 1, false, &static_targets, now));
    assert!(update_party_peer_feedback(&mut peers, p2, 120, 0, 1, false, &static_targets, now));

    let mut trims = HashMap::new();
    trims.insert(p1.ip(), PartyPeerTrim { gain_db: -3.0, delay_trim_ms: 45 });
    trims.insert(p2.ip(), PartyPeerTrim { gain_db: 2.0, delay_trim_ms: -30 });
    apply_party_peer_trims(&mut peers, &trims);

    // Shared group ceiling T_group = max_j (reported_delay_ms - delay_trim_ms).max(0):
    // p1: (100 - 45) = 55 ms, p2: (120 - (-30)) = 150 ms -> group ceiling = 150 ms.
    assert_eq!(compute_max_peer_delay_ms(2, &peers), 150);
    // Single listener with zero/negative trim reports 0 ms group sync delay.
    let mut zero_trim_peers = HashMap::new();
    zero_trim_peers.insert(p2, *peers.get(&p2).unwrap());
    assert_eq!(compute_max_peer_delay_ms(1, &zero_trim_peers), 0);
}

#[test]
fn test_single_bt_peer_positive_delay_trim_includes_peer_delay() {
    let now = Instant::now();
    let static_targets: Vec<SocketAddr> = Vec::new();
    let mut peers = initial_party_peers(&static_targets, now);
    let bt_peer: SocketAddr = "192.168.1.42:65530".parse().unwrap();

    assert!(update_party_peer_feedback(&mut peers, bt_peer, 145, 0, 1, false, &static_targets, now));

    // Zero or negative trim on a single peer keeps base_group_delay_ms = 0.
    assert_eq!(compute_max_peer_delay_ms(1, &peers), 0);
    assert_eq!(party_peer_stream_id(0, 0), 0);

    let mut trims = HashMap::new();
    trims.insert(bt_peer.ip(), PartyPeerTrim { gain_db: 0.0, delay_trim_ms: -20 });
    apply_party_peer_trims(&mut peers, &trims);
    assert_eq!(compute_max_peer_delay_ms(1, &peers), 0);
    assert_eq!(party_peer_stream_id(0, -20), 0);

    // Positive trim (+30 ms) on a single BT peer (145 ms) anchors
    // base_group_delay_ms = 145 ms -> stream_id = (145 + 30) / 2 = 87 (174 ms).
    trims.insert(bt_peer.ip(), PartyPeerTrim { gain_db: 0.0, delay_trim_ms: 30 });
    apply_party_peer_trims(&mut peers, &trims);
    let base_group_delay_ms = compute_max_peer_delay_ms(1, &peers);
    assert_eq!(base_group_delay_ms, 145);
    let stream_id = party_peer_stream_id(base_group_delay_ms, 30);
    assert_eq!(stream_id, 87);
    assert_eq!(u16::from(stream_id) * 2, 174);

    // High peer delay is capped to 510 ms before computing stream_id.
    assert!(update_party_peer_feedback(&mut peers, bt_peer, 600, 0, 2, false, &static_targets, now));
    assert_eq!(compute_max_peer_delay_ms(1, &peers), 510);
    assert_eq!(party_peer_stream_id(510, 30), 255);
}

#[test]
fn test_party_peers_snapshot_serialization_empty_and_multi_peer() {
    assert_eq!(format_party_peers_snapshot(&[]), "");

    let now = Instant::now();
    let static_targets: Vec<SocketAddr> = Vec::new();
    let mut peers = initial_party_peers(&static_targets, now);
    let p1: SocketAddr = "192.168.1.20:65530".parse().unwrap();
    let p2: SocketAddr = "192.168.1.10:65530".parse().unwrap();
    assert!(update_party_peer_feedback(&mut peers, p1, 80, 12, 1, false, &static_targets, now));
    assert!(update_party_peer_feedback(&mut peers, p2, 150, 45, 1, false, &static_targets, now));
    peers.get_mut(&p1).unwrap().gain_db = -4.5;
    peers.get_mut(&p1).unwrap().delay_trim_ms = -15;
    peers.get_mut(&p2).unwrap().gain_db = 3.0;
    peers.get_mut(&p2).unwrap().delay_trim_ms = 25;

    let snap = build_party_peers_snapshot(&peers);
    assert_eq!(snap.len(), 2);
    let serialized = format_party_peers_snapshot(&snap);
    assert_eq!(
        serialized,
        "192.168.1.10|150|0.0|25|45
192.168.1.20|80|-4.5|-15|12
"
    );
}

#[test]
fn test_fill_party_peers_snapshot_deterministic_dedup_and_overflow() {
    let base = Instant::now();
    let older = base;
    let newer = base + Duration::from_millis(50);

    let mut peers: HashMap<SocketAddr, PartyPeerState> = HashMap::new();
    // Insert 18 unique IPs (> MAX_PARTY_PEERS = 16) plus duplicate ports on both
    // an early IP and an overflow IP to verify deterministic winner selection.
    for i in 1..=18u8 {
        let addr: SocketAddr = format!("10.0.0.{}:65530", i).parse().unwrap();
        peers.insert(
            addr,
            PartyPeerState {
                last_seen: older,
                delay_ms: 40,
                fec_permille: 10,
                gain_db: -6.0,
                delay_trim_ms: -10,
                feedback_replay: FeedbackReplayWindow::default(),
            },
        );
    }
    // Duplicate port on IP #1 with higher delay_ms wins all fields
    peers.insert(
        "10.0.0.1:65531".parse().unwrap(),
        PartyPeerState {
            last_seen: older,
            delay_ms: 90,
            fec_permille: 25,
            gain_db: -2.0,
            delay_trim_ms: 15,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );
    // Duplicate port on IP #18 (overflow idx >= 16) with equal delay_ms but newer last_seen wins
    peers.insert(
        "10.0.0.18:65531".parse().unwrap(),
        PartyPeerState {
            last_seen: newer,
            delay_ms: 40,
            fec_permille: 77,
            gain_db: -1.5,
            delay_trim_ms: 20,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );

    let mut out = Vec::new();
    fill_party_peers_snapshot(&peers, &mut out);
    assert_eq!(out.len(), 18);

    let ip1 = out.iter().find(|s| s.ip == "10.0.0.1".parse::<IpAddr>().unwrap()).unwrap();
    assert_eq!(ip1.delay_ms, 90);
    assert_eq!(ip1.fec_permille, 25);
    assert!((ip1.gain_db - (-2.0)).abs() < 1e-6);
    assert_eq!(ip1.delay_trim_ms, 15);

    let ip18 = out.iter().find(|s| s.ip == "10.0.0.18".parse::<IpAddr>().unwrap()).unwrap();
    assert_eq!(ip18.delay_ms, 40);
    assert_eq!(ip18.fec_permille, 77);
    assert!((ip18.gain_db - (-1.5)).abs() < 1e-6);
    assert_eq!(ip18.delay_trim_ms, 20);
}

static PARTY_TRIM_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn test_android_set_party_peer_trim_persists_in_store_and_validates_ip() {
    let _guard = PARTY_TRIM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert!(!android_set_party_peer_trim("", 0.0, 0));
    assert!(!android_set_party_peer_trim("not-an-ip", 0.0, 0));
    assert!(android_set_party_peer_trim("192.168.88.77:65530", 12.0, -90));

    let ip: IpAddr = "192.168.88.77".parse().unwrap();
    let stored = party_peer_trims_store()
        .lock()
        .unwrap()
        .get(&ip)
        .copied()
        .expect("trim should be stored");
    assert_eq!(stored.gain_db, 0.0);
    assert_eq!(stored.delay_trim_ms, -50);
}

#[test]
fn test_android_stop_phone_mic_clears_stale_party_peer_trims() {
    let _guard = PARTY_TRIM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert!(android_set_party_peer_trim("192.168.88.99:65530", -6.0, 15));
    assert!(!party_peer_trims_store().lock().unwrap().is_empty());
    let gen_before = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);

    android_stop_phone_mic();

    assert!(party_peer_trims_store().lock().unwrap().is_empty());
    assert!(PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire) > gen_before);
}

#[test]
fn test_gain_db_to_host_volume_mapping() {
    assert_eq!(gain_db_to_host_volume(0.0), 100);
    assert_eq!(gain_db_to_host_volume(0.02), 100);
    assert_eq!(gain_db_to_host_volume(-0.02), 100);
    assert_eq!(gain_db_to_host_volume(6.0), 100);
    assert_eq!(gain_db_to_host_volume(f32::NAN), 100);
    assert_eq!(gain_db_to_host_volume(-6.0), 50);
    assert_eq!(gain_db_to_host_volume(-12.0), 25);
    assert_eq!(gain_db_to_host_volume(-20.0), 10);
    assert_eq!(gain_db_to_host_volume(-24.0), 6);
}

#[test]
fn test_party_peer_gain_db_packs_distinct_wire_host_volume_per_peer() {
    let base_hdr = build_party_header(
        CodecMode::OpusRld,
        2,
        true,
        42,
        Instant::now(),
        20,
    );
    let payload = b"encoded-opus-subframe-bytes";
    let key = audioshare_protocol::crypto::SessionKey::from_pin("123456");
    let mut buf_unity = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut buf_minus_6 = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut buf_minus_12 = [0u8; MAX_SAFE_UDP_PAYLOAD];

    let len_unity = pack_party_peer_datagram(
        base_hdr,
        0.0,
        0,
        20,
        payload,
        &[],
        &[],
        Some(&key),
        &mut buf_unity,
    )
    .expect("unity peer datagram should pack");
    let len_minus_6 = pack_party_peer_datagram(
        base_hdr,
        -6.0,
        0,
        20,
        payload,
        &[],
        &[],
        Some(&key),
        &mut buf_minus_6,
    )
    .expect("-6 dB peer datagram should pack");
    let len_minus_12 = pack_party_peer_datagram(
        base_hdr,
        -12.0,
        0,
        20,
        payload,
        &[],
        &[],
        Some(&key),
        &mut buf_minus_12,
    )
    .expect("-12 dB peer datagram should pack");

    let p_unity = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
        &mut buf_unity[..len_unity],
        Some(&key),
    )
    .expect("unity datagram must authenticate and parse");
    let p_minus_6 = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
        &mut buf_minus_6[..len_minus_6],
        Some(&key),
    )
    .expect("-6 dB datagram must authenticate and parse");
    let p_minus_12 = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
        &mut buf_minus_12[..len_minus_12],
        Some(&key),
    )
    .expect("-12 dB datagram must authenticate and parse");

    assert_eq!(p_unity.header.host_volume, 100);
    assert_eq!(p_minus_6.header.host_volume, 50);
    assert_eq!(p_minus_12.header.host_volume, 25);
    assert_eq!(p_unity.primary_payload, payload);
    assert_eq!(p_minus_6.primary_payload, payload);
    assert_eq!(p_minus_12.primary_payload, payload);
}

#[test]
fn test_p8_group02_party_per_peer_delay_trim_stamps_stream_id() {
    let now = Instant::now();
    let payload = b"party-sync-opus-payload";
    let key = audioshare_protocol::crypto::SessionKey::from_pin("654321");

    // Bind loopback sockets so we also exercise send_datagram_to_peers end-to-end.
    let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx socket");
    let rx_a = UdpSocket::bind("127.0.0.1:0").expect("bind rx_a");
    let rx_b = UdpSocket::bind("127.0.0.1:0").expect("bind rx_b");
    rx_a.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    rx_b.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let addr_a = rx_a.local_addr().unwrap();
    let addr_b = rx_b.local_addr().unwrap();

    // Case (a): Peer A 10ms + trim +40ms vs Peer B 120ms (trim 0)
    // T_group = max((10 - 40).max(0), (120 - 0).max(0)) = 120 ms
    // Peer A stream_id = (120 + 40) / 2 = 80 (160ms), Peer B stream_id = (120 + 0) / 2 = 60 (120ms).
    let mut peers_a = HashMap::new();
    peers_a.insert(
        addr_a,
        PartyPeerState {
            last_seen: now,
            delay_ms: 10,
            fec_permille: 0,
            gain_db: 0.0,
            delay_trim_ms: 40,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );
    peers_a.insert(
        addr_b,
        PartyPeerState {
            last_seen: now,
            delay_ms: 120,
            fec_permille: 0,
            gain_db: 0.0,
            delay_trim_ms: 0,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );

    let t_group_a = compute_max_peer_delay_ms(2, &peers_a);
    assert_eq!(t_group_a, 120);
    // Case (c): all_unity fast-path must be bypassed when delay_trim_ms != 0 even at unity gain.
    assert!(!party_peers_all_unity(&peers_a));

    let base_hdr_a = build_party_header(CodecMode::OpusRld, 2, true, 100, now, t_group_a);
    assert_eq!(base_hdr_a.stream_id, 60);
    let mut shared_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut peer_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let shared_len =
        pack_party_tx_datagram(base_hdr_a, payload, &[], &[], Some(&key), &mut shared_buf)
            .expect("pack shared a");
    let mut sock_v6 = None;
    let mut adb_sender = None;
    send_datagram_to_peers(
        &shared_buf[..shared_len],
        base_hdr_a,
        t_group_a,
        payload,
        &[],
        &[],
        Some(&key),
        &mut peer_buf,
        &peers_a,
        &tx_sock,
        &mut sock_v6,
        false,
        &mut adb_sender,
    );

    let mut recv_a = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut recv_b = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len_a = rx_a.recv(&mut recv_a).expect("rx_a receive");
    let len_b = rx_b.recv(&mut recv_b).expect("rx_b receive");
    let parsed_a =
        audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_a[..len_a], Some(&key))
            .expect("rx_a decrypt");
    let parsed_b =
        audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_b[..len_b], Some(&key))
            .expect("rx_b decrypt");
    assert_eq!(parsed_a.header.stream_id, 80, "Peer A should receive 160ms target (stream_id=80)");
    assert_eq!(parsed_b.header.stream_id, 60, "Peer B should receive 120ms target (stream_id=60)");
    assert_eq!(parsed_a.primary_payload, payload);
    assert_eq!(parsed_b.primary_payload, payload);

    // Case (b): Peer A 10ms (trim 0) vs Peer B 120ms + trim -30ms
    // T_group = max(10 - 0, 120 - (-30)) = 150 ms
    // Peer A stream_id = 150 / 2 = 75, Peer B stream_id = (150 - 30) / 2 = 60.
    let mut peers_b = HashMap::new();
    peers_b.insert(
        addr_a,
        PartyPeerState {
            last_seen: now,
            delay_ms: 10,
            fec_permille: 0,
            gain_db: 0.0,
            delay_trim_ms: 0,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );
    peers_b.insert(
        addr_b,
        PartyPeerState {
            last_seen: now,
            delay_ms: 120,
            fec_permille: 0,
            gain_db: 0.0,
            delay_trim_ms: -30,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );
    let t_group_b = compute_max_peer_delay_ms(2, &peers_b);
    assert_eq!(t_group_b, 150);
    assert!(!party_peers_all_unity(&peers_b));

    let base_hdr_b = build_party_header(CodecMode::OpusRld, 2, true, 101, now, t_group_b);
    assert_eq!(base_hdr_b.stream_id, 75);
    let shared_len_b =
        pack_party_tx_datagram(base_hdr_b, payload, &[], &[], Some(&key), &mut shared_buf)
            .expect("pack shared b");
    send_datagram_to_peers(
        &shared_buf[..shared_len_b],
        base_hdr_b,
        t_group_b,
        payload,
        &[],
        &[],
        Some(&key),
        &mut peer_buf,
        &peers_b,
        &tx_sock,
        &mut sock_v6,
        false,
        &mut adb_sender,
    );

    let len_a2 = rx_a.recv(&mut recv_a).expect("rx_a receive b");
    let len_b2 = rx_b.recv(&mut recv_b).expect("rx_b receive b");
    let parsed_a2 =
        audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_a[..len_a2], Some(&key))
            .expect("rx_a decrypt b");
    let parsed_b2 =
        audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(&mut recv_b[..len_b2], Some(&key))
            .expect("rx_b decrypt b");
    assert_eq!(parsed_a2.header.stream_id, 75, "Peer A should receive 150ms target (stream_id=75)");
    assert_eq!(parsed_b2.header.stream_id, 60, "Peer B should receive 120ms target (stream_id=60)");

    // Verify all_unity returns true only when both gain_db is unity and delay_trim_ms == 0.
    peers_b.get_mut(&addr_b).unwrap().delay_trim_ms = 0;
    assert!(party_peers_all_unity(&peers_b));
}

#[test]
fn test_format_discovered_host_metadata_fields_and_sanitization() {
    use audioshare_host_engine::media_metadata::NowPlayingMetadata;

    assert_eq!(format_discovered_host_metadata(None, None), "");
    assert_eq!(format_discovered_host_metadata(Some("   "), None), "");

    let mac_only = format_discovered_host_metadata(Some("AA:BB:CC:DD:EE:FF"), None);
    assert_eq!(mac_only, "AA:BB:CC:DD:EE:FF|||");

    let np_playing = NowPlayingMetadata::sanitized("Midnight City", "M83", true);
    assert_eq!(
        format_discovered_host_metadata(Some("AA:BB:CC:DD:EE:FF"), Some(&np_playing)),
        "AA:BB:CC:DD:EE:FF|1|Midnight City|M83"
    );

    let np_paused = NowPlayingMetadata {
        title: "Bad|Title\n".to_string(),
        artist: "Art|ist
".to_string(),
        is_playing: false,
    };
    assert_eq!(
        format_discovered_host_metadata(None, Some(&np_paused)),
        "|0|BadTitle|Artist"
    );
}

#[test]
fn test_party_opus_red_mtu_preserves_both_when_fitting() {
    use audioshare_protocol::crypto::SessionKey;
    use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

    let mut opus_red = OpusRedHistory::new();
    let p_minus_2 = [0x22u8; 180];
    let p_minus_1 = [0x11u8; 180];
    opus_red.push_packet(10, &[&p_minus_2]);
    opus_red.push_packet(11, &[&p_minus_1]);
    let (raw_f1, raw_f2) = opus_red.fec_slices();
    assert!(!raw_f1.is_empty() && !raw_f2.is_empty());
    let raw_f1_vec = raw_f1.to_vec();
    let raw_f2_vec = raw_f2.to_vec();

    let key = SessionKey::from_pin("1234");
    for session_key in [None, Some(&key)] {
        let encrypted = session_key.is_some();
        let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
        let primary_len =
            MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_vec.len() - raw_f2_vec.len();
        let primary = vec![0xAAu8; primary_len];
        let hdr = build_party_header(
            CodecMode::OpusRld,
            1,
            encrypted,
            12,
            Instant::now(),
            0,
        );

        let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
        assert_eq!(f1, raw_f1_vec.as_slice());
        assert_eq!(f2, raw_f2_vec.as_slice());

        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let pkt_len =
            pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                .expect("primary + P-1 + P-2 should pack at exact MTU");
        assert_eq!(pkt_len, MAX_SAFE_UDP_PAYLOAD);

        let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
            .expect("packed datagram must parse");
        assert_eq!(parsed.primary_payload, primary.as_slice());
        assert_eq!(parsed.fec_n1_payload, raw_f1_vec.as_slice());
        assert_eq!(parsed.fec_n2_payload, raw_f2_vec.as_slice());
    }
}

#[test]
fn test_party_opus_red_mtu_preserves_p1_and_drops_p2_on_overflow() {
    use audioshare_protocol::crypto::SessionKey;
    use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

    let mut opus_red = OpusRedHistory::new();
    let p_minus_2 = [0x22u8; 180];
    let p_minus_1 = [0x11u8; 180];
    opus_red.push_packet(20, &[&p_minus_2]);
    opus_red.push_packet(21, &[&p_minus_1]);
    let (raw_f1, raw_f2) = opus_red.fec_slices();
    let raw_f1_vec = raw_f1.to_vec();
    let raw_f2_vec = raw_f2.to_vec();

    let key = SessionKey::from_pin("5678");
    for session_key in [None, Some(&key)] {
        let encrypted = session_key.is_some();
        let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
        // Fits primary + [P-1] exactly, overflows MTU if [P-2] is also attached.
        let primary_len = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_vec.len();
        assert!(
            HEADER_LEN + mac_extra + primary_len + raw_f1_vec.len() + raw_f2_vec.len()
                > MAX_SAFE_UDP_PAYLOAD
        );
        let primary = vec![0xBBu8; primary_len];
        let hdr = build_party_header(
            CodecMode::OpusRld,
            1,
            encrypted,
            22,
            Instant::now(),
            0,
        );

        let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
        assert_eq!(
            f1,
            raw_f1_vec.as_slice(),
            "P-1 must be preserved when primary + P-1 fits MTU (encrypted={encrypted})"
        );
        assert!(
            f2.is_empty(),
            "P-2 must be dropped when primary + P-1 + P-2 exceeds MTU (encrypted={encrypted})"
        );

        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let pkt_len =
            pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                .expect("primary + P-1 should pack cleanly");
        assert_eq!(pkt_len, MAX_SAFE_UDP_PAYLOAD);

        let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
            .expect("packed datagram must parse");
        assert_eq!(parsed.primary_payload, primary.as_slice());
        assert_eq!(parsed.fec_n1_payload, raw_f1_vec.as_slice());
        assert!(parsed.fec_n2_payload.is_empty());
    }

    // MAC-tag boundary: primary + P-1 + P-2 fits unencrypted, but encrypted
    // (+ MAC_TAG_LEN) drops P-2 while still preserving P-1.
    let boundary_primary_len =
        MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - raw_f1_vec.len() - raw_f2_vec.len();
    let (unenc_f1, unenc_f2) =
        select_party_opus_red_slices(&opus_red, boundary_primary_len, false);
    assert_eq!(unenc_f1, raw_f1_vec.as_slice());
    assert_eq!(unenc_f2, raw_f2_vec.as_slice());

    let (enc_f1, enc_f2) =
        select_party_opus_red_slices(&opus_red, boundary_primary_len, true);
    assert_eq!(enc_f1, raw_f1_vec.as_slice());
    assert!(enc_f2.is_empty());
}

#[test]
fn test_party_opus_red_mtu_drops_both_when_even_p1_overflows() {
    use audioshare_protocol::crypto::SessionKey;
    use audioshare_protocol::wire::{ParsedPacket, HEADER_LEN, MAC_TAG_LEN};

    let mut opus_red = OpusRedHistory::new();
    let p_minus_2 = [0x22u8; 180];
    let p_minus_1 = [0x11u8; 180];
    opus_red.push_packet(30, &[&p_minus_2]);
    opus_red.push_packet(31, &[&p_minus_1]);
    let (raw_f1, _) = opus_red.fec_slices();
    let raw_f1_len = raw_f1.len();

    let key = SessionKey::from_pin("9012");
    for session_key in [None, Some(&key)] {
        let encrypted = session_key.is_some();
        let mac_extra = if encrypted { MAC_TAG_LEN } else { 0 };
        // Exceeds MTU by 1 byte if [P-1] were attached, so both RED blobs drop.
        let primary_len = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - mac_extra - raw_f1_len + 1;
        let primary = vec![0xCCu8; primary_len];
        let hdr = build_party_header(
            CodecMode::OpusRld,
            1,
            encrypted,
            32,
            Instant::now(),
            0,
        );

        let (f1, f2) = select_party_opus_red_slices(&opus_red, primary.len(), encrypted);
        assert!(f1.is_empty());
        assert!(f2.is_empty());

        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let pkt_len =
            pack_party_tx_datagram(hdr, &primary, f1, f2, session_key, &mut dgram)
                .expect("primary alone must still pack cleanly");
        assert_eq!(pkt_len, HEADER_LEN + mac_extra + primary_len);

        let parsed = ParsedPacket::parse_and_decrypt(&mut dgram[..pkt_len], session_key)
            .expect("primary-only datagram must parse");
        assert_eq!(parsed.primary_payload, primary.as_slice());
        assert!(parsed.fec_n1_payload.is_empty());
        assert!(parsed.fec_n2_payload.is_empty());
    }
}

#[test]
fn sidetone_ring_caps_under_10ms_and_drops_oldest() {
    use crate::sidetone::{SidetoneRing, SIDETONE_MAX_FRAMES, SIDETONE_MAX_SAMPLES};
    assert_eq!(SIDETONE_MAX_FRAMES, 480);
    assert_eq!(SIDETONE_MAX_SAMPLES, 960);

    let mut ring = SidetoneRing::new();
    let total = SIDETONE_MAX_SAMPLES + 100;
    let src: Vec<f32> = (0..total).map(|i| i as f32).collect();
    ring.push_drop_oldest(&src);

    assert_eq!(ring.len(), SIDETONE_MAX_SAMPLES);
    let mut out = vec![0.0f32; SIDETONE_MAX_SAMPLES];
    let read = ring.pop_into(&mut out);
    assert_eq!(read, SIDETONE_MAX_SAMPLES);
    assert_eq!(out[0], 100.0);
    assert_eq!(out[SIDETONE_MAX_SAMPLES - 1], (total - 1) as f32);
    assert!(ring.is_empty());
}

#[test]
fn sidetone_feedback_lockout_and_mute_zero_immediately() {
    use crate::sidetone::{SidetoneConfig, SidetoneProcessor};
    let cfg = SidetoneConfig::new();
    // Default must be OFF and loudspeaker-locked.
    assert!(!cfg.is_active());

    let mut proc = SidetoneProcessor::new();
    let input = [0.5f32; 128];
    let mut out = [1.0f32; 128];

    // Enabled without headset -> locked out to silence.
    cfg.update(true, 100, false);
    assert!(!cfg.is_active());
    proc.process_frame(&input, &mut out, &cfg, false);
    assert!(out.iter().all(|&s| s == 0.0));
    assert_eq!(proc.buffered_samples(), 0);

    // Headset connected -> active audio flows.
    cfg.update(true, 100, true);
    assert!(cfg.is_active());
    proc.process_frame(&input, &mut out, &cfg, false);
    assert!(out.iter().any(|&s| s > 0.0));
    assert!(proc.buffered_samples() > 0);

    // Muted -> immediate silence and ring flushed.
    proc.process_frame(&input, &mut out, &cfg, true);
    assert!(out.iter().all(|&s| s == 0.0));
    assert_eq!(proc.buffered_samples(), 0);
    assert_eq!(proc.smoothed_gain(), 0.0);
}

#[test]
fn sidetone_gain_scaling_smoothing_soft_clip_and_nan_sanitization() {
    use crate::sidetone::{
        sanitize_and_soft_clip, SidetoneConfig, SidetoneProcessor, SIDETONE_SOFT_CLIP_LIMIT,
    };

    assert_eq!(sanitize_and_soft_clip(f32::NAN), 0.0);
    assert_eq!(sanitize_and_soft_clip(f32::INFINITY), 0.0);
    assert_eq!(sanitize_and_soft_clip(f32::NEG_INFINITY), 0.0);
    assert!(sanitize_and_soft_clip(100.0) <= SIDETONE_SOFT_CLIP_LIMIT);
    assert!(sanitize_and_soft_clip(-100.0) >= -SIDETONE_SOFT_CLIP_LIMIT);

    let cfg = SidetoneConfig::new();
    cfg.update(true, 50, true);
    let mut proc = SidetoneProcessor::new();

    // Feed NaN/Inf and extreme peaks; output must stay finite and bounded.
    let mut dirty = [0.5f32; 256];
    dirty[0] = f32::NAN;
    dirty[1] = f32::INFINITY;
    dirty[2] = f32::NEG_INFINITY;
    dirty[3] = 50.0;
    dirty[4] = -50.0;
    let mut out = [0.0f32; 256];
    proc.process_frame(&dirty, &mut out, &cfg, false);
    for &s in &out {
        assert!(s.is_finite());
        assert!(s.abs() <= SIDETONE_SOFT_CLIP_LIMIT);
    }
    assert_eq!(out[0], 0.0);
    assert_eq!(out[1], 0.0);
    assert_eq!(out[2], 0.0);
    // Zipper-free gain smoothing starts smoothly from 0 and approaches 0.5.
    assert!(proc.smoothed_gain() > 0.0 && proc.smoothed_gain() <= 0.5);
}

#[test]
fn android_set_mic_sidetone_config_clamps_gain() {
    use crate::sidetone::{android_set_mic_sidetone_config, GLOBAL_SIDETONE_CONFIG};
    use std::sync::atomic::Ordering;

    android_set_mic_sidetone_config(true, 250, true);
    assert!(GLOBAL_SIDETONE_CONFIG.enabled.load(Ordering::Relaxed));
    assert!(GLOBAL_SIDETONE_CONFIG
        .headset_connected
        .load(Ordering::Relaxed));
    assert_eq!(GLOBAL_SIDETONE_CONFIG.gain_pct.load(Ordering::Relaxed), 100);

    // Restore safe defaults for other tests.
    android_set_mic_sidetone_config(false, 50, false);
    assert!(!GLOBAL_SIDETONE_CONFIG.is_active());
}

#[test]
fn connect_adb_mic_tcp_filtered_accepts_listener_and_rejects_closed_port() {
    use crate::party_tx::connect_adb_mic_tcp_filtered;
    use std::net::{Ipv4Addr, SocketAddr, TcpListener};
    use std::time::Duration;

    // Live loopback listener must succeed.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind listener");
    let live_addr = listener.local_addr().expect("listener local_addr");
    let stream = connect_adb_mic_tcp_filtered(live_addr, Duration::from_millis(250))
        .expect("connect to live loopback listener should succeed");
    assert_ne!(stream.local_addr().ok(), stream.peer_addr().ok());
    drop(stream);
    drop(listener);

    // Closed loopback port must fail and never self-connect across 25 attempts.
    let closed_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral");
    let closed_addr: SocketAddr = closed_listener.local_addr().expect("closed local_addr");
    drop(closed_listener);

    for attempt in 0..25 {
        let res = connect_adb_mic_tcp_filtered(closed_addr, Duration::from_millis(100));
        assert!(
            res.is_err(),
            "attempt {attempt}: expected Err for closed loopback port {closed_addr}, got Ok"
        );
    }
}

#[test]
fn android_set_party_peer_trim_enforces_cap_and_frees_neutral_slot() {
    use crate::party_tx::{party_peer_trims_store, MAX_PARTY_PEER_TRIMS, PARTY_PEER_TRIMS_GEN};
    use std::net::IpAddr;
    use std::sync::atomic::Ordering;

    let _guard = PARTY_TRIM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Start from a clean store so cap assertions are deterministic.
    {
        let mut guard = party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    let make_ip = |i: usize| format!("10.99.0.{}", i + 1);

    // Fill to MAX_PARTY_PEER_TRIMS with distinct non-neutral trims.
    for i in 0..MAX_PARTY_PEER_TRIMS {
        assert!(
            android_set_party_peer_trim(&make_ip(i), -3.0, 5),
            "expected insert {i} to succeed under cap"
        );
    }
    assert_eq!(
        party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner()).len(),
        MAX_PARTY_PEER_TRIMS
    );

    // 65th distinct non-neutral IP must be rejected without inserting or bumping generation.
    let gen_before_reject = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
    let overflow_ip = make_ip(MAX_PARTY_PEER_TRIMS);
    assert!(!android_set_party_peer_trim(&overflow_ip, -6.0, 10));
    assert_eq!(
        PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire),
        gen_before_reject,
        "rejected overflow insert must not bump generation"
    );
    let overflow_parsed: IpAddr = overflow_ip.parse().unwrap();
    assert!(!party_peer_trims_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&overflow_parsed));

    // Updating an existing IP while at cap must succeed and bump generation.
    let gen_before_update = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
    assert!(android_set_party_peer_trim(&make_ip(0), -9.0, 12));
    assert!(PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire) > gen_before_update);

    // Resetting an existing IP to neutral (0.0, 0) must remove it, free a slot, and bump generation.
    let gen_before_reset = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
    assert!(android_set_party_peer_trim(&make_ip(0), 0.0, 0));
    assert!(PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire) > gen_before_reset);
    assert_eq!(
        party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner()).len(),
        MAX_PARTY_PEER_TRIMS - 1
    );

    // Resetting an absent IP to neutral returns true without bumping generation.
    let gen_before_noop_reset = PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire);
    assert!(android_set_party_peer_trim(&make_ip(0), 0.0, 0));
    assert_eq!(
        PARTY_PEER_TRIMS_GEN.load(Ordering::Acquire),
        gen_before_noop_reset
    );

    // Now the previously rejected overflow IP fits into the freed slot.
    assert!(android_set_party_peer_trim(&overflow_ip, -6.0, 10));
    assert_eq!(
        party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner()).len(),
        MAX_PARTY_PEER_TRIMS
    );

    // Clean up so other tests aren't affected.
    party_peer_trims_store().lock().unwrap_or_else(|e| e.into_inner()).clear();
}



#[test]
fn test_apply_party_peer_trims_resets_removed_peer_to_neutral() {
    let mut peers = HashMap::new();
    let addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();
    let state = PartyPeerState {
        last_seen: Instant::now(),
        delay_ms: 0,
        fec_permille: 0,
        gain_db: -6.0,
        delay_trim_ms: 20,
        feedback_replay: FeedbackReplayWindow::default(),
    };
    peers.insert(addr, state);

    let trims: HashMap<IpAddr, PartyPeerTrim> = HashMap::new();
    apply_party_peer_trims(&mut peers, &trims);
    let updated = peers.get(&addr).expect("peer present");
    assert_eq!(updated.gain_db, 0.0);
    assert_eq!(updated.delay_trim_ms, 0);
}

#[test]
fn test_uncontacted_static_target_allows_initial_low_feedback_seq() {
    let now = Instant::now();
    let static_addr: SocketAddr = "192.168.1.50:65530".parse().unwrap();
    let dynamic_addr: SocketAddr = "192.168.1.50:54321".parse().unwrap();
    let static_targets = [static_addr];
    let mut peers = initial_party_peers(&static_targets, now);

    // Uncontacted static target (empty replay window) must not block initial seq 1..=8.
    assert!(
        update_party_peer_feedback(
            &mut peers,
            dynamic_addr,
            0,
            0,
            1,
            true,
            &static_targets,
            now,
        ),
        "initial authenticated feedback from uncontacted static-target IP must be accepted"
    );

    // Once a dynamic/static entry on that IP has accepted feedback and is still
    // active, a spoofed/stale seq <= 8 on a different port must be rejected.
    let other_port: SocketAddr = "192.168.1.50:55555".parse().unwrap();
    assert!(
        !update_party_peer_feedback(
            &mut peers,
            other_port,
            0,
            0,
            2,
            true,
            &static_targets,
            now,
        ),
        "low feedback_seq on new port must be rejected while an active contacted peer exists"
    );
}

#[test]
fn test_adb_mic_tx_queue_spsc_and_concurrent_clear_stale() {
    use std::sync::Arc;
    let q = Arc::new(crate::party_tx::AdbMicTxQueue::new());
    let prod_q = Arc::clone(&q);
    let clr_q = Arc::clone(&q);
    let prod = std::thread::spawn(move || {
        let payload = [0xABu8; 24];
        for _ in 0..16 {
            let _ = prod_q.try_push(&payload);
            std::thread::yield_now();
        }
    });
    let clearer = std::thread::spawn(move || {
        for _ in 0..4 {
            clr_q.clear_stale();
            std::thread::yield_now();
        }
    });
    let cons = std::thread::spawn(move || {
        let mut out = [0u8; 2 + audioshare_protocol::MAX_SAFE_UDP_PAYLOAD];
        for _ in 0..16 {
            if let Some(len) = q.pop_into(&mut out) {
                assert_eq!(len, 26);
                assert_eq!(&out[2..26], &[0xABu8; 24]);
            }
            std::thread::yield_now();
        }
    });
    prod.join().unwrap();
    clearer.join().unwrap();
    cons.join().unwrap();
}

#[test]
fn test_phone_mic_processing_config_clamping_packing_and_host_drain() {
    use crate::party_tx::{
        android_get_phone_mic_processing_config, android_set_phone_mic_processing_config,
        drain_hw_mic_host_config, PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS,
    };
    use audioshare_protocol::crypto::{SessionKey, ZeroizingSessionKey};
    use audioshare_protocol::wire::{MicConfigPacket, MIC_CONFIG_LEN};
    use std::net::UdpSocket;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let rx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
    rx_sock.set_nonblocking(true).expect("nonblocking");
    let rx_addr = rx_sock.local_addr().expect("rx addr");
    let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
    let tx_addr = tx_sock.local_addr().expect("tx addr");

    let key = Some(ZeroizingSessionKey::from_pin("246810"));
    let wrong_key = SessionKey::from_pin("999999");

    android_set_phone_mic_processing_config(99, -10, true);
    let packed = android_get_phone_mic_processing_config() as u64;
    assert_eq!(packed & 0x03, 3, "pickup_mode clamped to 3 (Raw)");
    assert_eq!(((packed >> 8) & 0xFF) as u8 as i8, -30, "gate_db clamped to -30");
    assert_eq!((packed >> 16) & 0x01, 1, "rnnoise bit set");
    let static_targets = vec![tx_addr];

    let mut wire = [0u8; MIC_CONFIG_LEN];
    let mut ctrl_buf = [0u8; 64];
    let mut last_seq = 0u32;
    let mut last_rx = Instant::now() - Duration::from_secs(5);

    // 1. Wrong key must be ignored
    let bad = MicConfigPacket {
        pickup_mode: 1,
        gate_threshold_db: -50,
        rnnoise_enabled: false,
        from_host: true,
        config_seq: 1,
        auth_tag: [0u8; 16],
    };
    bad.encode_signed(Some(&wrong_key), &mut wire);
    tx_sock.send_to(&wire, rx_addr).expect("send bad");
    assert!(!drain_hw_mic_host_config(&rx_sock, &mut ctrl_buf, &static_targets, &key, &mut last_seq, &mut last_rx));

    // 2. Stale mismatched echo within 500 ms of a local edit must be suppressed
    let stale_echo = MicConfigPacket {
        pickup_mode: 1,
        gate_threshold_db: -50,
        rnnoise_enabled: false,
        from_host: true,
        config_seq: 1,
        auth_tag: [0u8; 16],
    };
    stale_echo.encode_signed(key.as_deref(), &mut wire);
    tx_sock.send_to(&wire, rx_addr).expect("send stale");
    assert!(!drain_hw_mic_host_config(&rx_sock, &mut ctrl_buf, &static_targets, &key, &mut last_seq, &mut last_rx));

    // 3. Clear local edit debounce and verify valid host echo updates atomics + bumps host_gen
    PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS.store(0, Ordering::Release);
    let before_gen = ((android_get_phone_mic_processing_config() as u64) >> 24) & 0xFFFF_FFFF;
    let good = MicConfigPacket {
        pickup_mode: 2,
        gate_threshold_db: -58,
        rnnoise_enabled: true,
        from_host: true,
        config_seq: 2,
        auth_tag: [0u8; 16],
    };
    good.encode_signed(key.as_deref(), &mut wire);
    tx_sock.send_to(&wire, rx_addr).expect("send good");
    assert!(drain_hw_mic_host_config(&rx_sock, &mut ctrl_buf, &static_targets, &key, &mut last_seq, &mut last_rx));
    let after = android_get_phone_mic_processing_config() as u64;
    let after_gen = (after >> 24) & 0xFFFF_FFFF;
    assert!(after_gen > before_gen, "host_gen must advance");
    assert_eq!(after & 0x03, 2);
    assert_eq!(((after >> 8) & 0xFF) as u8 as i8, -58);
    assert_eq!((after >> 16) & 0x01, 1);

    // 4. Replaying config_seq=1 after last_seq=2 must be rejected
    stale_echo.encode_signed(key.as_deref(), &mut wire);
    tx_sock.send_to(&wire, rx_addr).expect("replay seq 1");
    assert!(!drain_hw_mic_host_config(&rx_sock, &mut ctrl_buf, &static_targets, &key, &mut last_seq, &mut last_rx));

    // Reset global state back to default
    android_set_phone_mic_processing_config(0, -45, false);
    PHONE_MIC_CFG_LAST_LOCAL_EDIT_MS.store(0, Ordering::Release);
}

#[test]
fn test_hw_mic_dtx_mute_immediate_and_heartbeat_rate() {
    let mut st = HwMicDtxState::new();

    // Active speech does not enter DTX.
    let active = st.step(false, false, 2, 1_000);
    assert!(!active.dtx_active);
    assert!(!active.send_heartbeat);

    // First muted packet enters DTX immediately and emits entry heartbeat.
    let enter = st.step(true, true, 2, 1_005);
    assert!(enter.dtx_active);
    assert!(enter.send_heartbeat);

    // Measure 10 seconds of muted Wi-Fi streaming (2 subframes / 5 ms = 200 pps baseline).
    let mut tx_packets_wifi = 0u32;
    for tick in 1..=2_000u64 {
        let dec = st.step(true, true, 2, 1_005 + tick * 5);
        assert!(dec.dtx_active);
        if dec.send_heartbeat {
            tx_packets_wifi += 1;
        }
    }
    // 10 s at 200 ms interval = 50 heartbeats = 5 pps (-97.5% vs 2000 baseline packets).
    assert_eq!(tx_packets_wifi, 50);

    // Measure 10 seconds of muted USB streaming (1 subframe / 2.5 ms = 400 pps baseline).
    let mut st_usb = HwMicDtxState::new();
    let _ = st_usb.step(true, true, 1, 0);
    let mut tx_packets_usb = 0u32;
    for tick in 1..=4_000u64 {
        let now_ms = (tick * 25) / 10;
        let dec = st_usb.step(true, true, 1, now_ms);
        assert!(dec.dtx_active);
        if dec.send_heartbeat {
            tx_packets_usb += 1;
        }
    }
    // 10 s at 200 ms interval = 50 heartbeats = 5 pps (-98.75% vs 4000 baseline packets).
    assert_eq!(tx_packets_usb, 50);
}

#[test]
fn test_hw_mic_dtx_silence_hangover_and_instant_wake() {
    assert_eq!(HW_MIC_DTX_SILENT_SUBFRAMES, 600);
    let mut st = HwMicDtxState::new();

    // Wi-Fi 2-subframe cadence: 300 silent packets = 600 subframes = 1.5 s.
    for i in 0..300u64 {
        let dec = st.step(false, true, 2, i * 5);
        assert!(
            !dec.dtx_active && !dec.send_heartbeat,
            "must remain active through 1.5 s hangover (pkt {i})"
        );
    }
    assert_eq!(st.silent_subframes, HW_MIC_DTX_SILENT_SUBFRAMES);

    // Next silent packet exceeds 600 subframes -> enters DTX + sends entry heartbeat.
    let enter = st.step(false, true, 2, 1_500);
    assert!(enter.dtx_active);
    assert!(enter.send_heartbeat);

    // Next packet 5 ms later is suppressed (no heartbeat).
    let quiet = st.step(false, true, 2, 1_505);
    assert!(quiet.dtx_active);
    assert!(!quiet.send_heartbeat);

    // Speech onset wakes INSTANTLY on the very first non-silent packet (zero clipped onset).
    let wake = st.step(false, false, 2, 1_510);
    assert!(!wake.dtx_active);
    assert!(!wake.send_heartbeat);
    assert_eq!(st.silent_subframes, 0);

    // Mute -> immediate DTX -> unmute with speech -> instant wake.
    let m = st.step(true, true, 2, 1_600);
    assert!(m.dtx_active && m.send_heartbeat);
    let unmute_speech = st.step(false, false, 2, 1_605);
    assert!(!unmute_speech.dtx_active && !unmute_speech.send_heartbeat);
    assert_eq!(st.silent_subframes, 0);

    // Counter stays strictly bounded across extended silence.
    for i in 0..2_000u64 {
        let _ = st.step(false, true, 2, 2_000 + i * 5);
        assert!(st.silent_subframes <= HW_MIC_DTX_SILENT_SUBFRAMES + 1);
    }
}

#[test]
fn test_phone_mic_dscp_class_and_loopback_apply() {
    use audioshare_protocol::net_qos::DscpClass;

    assert_eq!(phone_mic_dscp_class(true), DscpClass::VoiceEf);
    assert_eq!(phone_mic_dscp_class(true).tos_byte(), 0xB8);
    assert_eq!(phone_mic_dscp_class(false), DscpClass::MediaCs5);
    assert_eq!(phone_mic_dscp_class(false).tos_byte(), 0xA0);

    #[cfg(all(unix, not(miri)))]
    {
        use audioshare_protocol::net_qos::apply_udp_dscp;
        let sock = UdpSocket::bind("127.0.0.1:0").expect("bind loopback UDP");
        apply_udp_dscp(&sock, phone_mic_dscp_class(true)).expect("apply VoiceEf DSCP");
        apply_udp_dscp(&sock, phone_mic_dscp_class(false)).expect("apply MediaCs5 DSCP");
    }
}

#[test]
fn test_hw_mic_stream_epoch_is_nonzero_and_random() {
    let mut seen_distinct = false;
    let first = generate_hw_mic_stream_epoch();
    assert_ne!(first, 0, "hw_mic_stream_epoch must never be 0 (reserved for legacy fallback)");
    for _ in 0..32 {
        let ep = generate_hw_mic_stream_epoch();
        assert_ne!(ep, 0, "hw_mic_stream_epoch must never be 0");
        if ep != first {
            seen_distinct = true;
        }
    }
    assert!(
        seen_distinct,
        "32 consecutive CSPRNG stream_epoch draws should not all equal {first}"
    );
}

#[test]
fn test_hw_mic_send_datagram_preserves_stream_epoch_header() {
    use std::io::Read;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ADB TCP listener");
    let target = listener.local_addr().unwrap();

    let send_sock = UdpSocket::bind("127.0.0.1:0").expect("bind sender");
    let mut socket_v6 = None;
    let mut adb_sender = AdbMicTcpSender::spawn(target, None);

    let epoch = 173u8;
    let mut hdr = build_party_header(CodecMode::StudioLosslessLpc, 1, false, 0, Instant::now(), 0);
    hdr.stream_id = epoch;
    let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let len = pack_datagram(hdr, &[0u8; 4], &[], &[], &mut dgram).expect("pack datagram");

    // Non-unity peer trim would rewrite stream_id to 0 in Party Mode;
    // hardware-mic mode MUST take the shared fast path and preserve stream_epoch.
    let mut peers = HashMap::new();
    peers.insert(
        target,
        PartyPeerState {
            last_seen: Instant::now(),
            delay_ms: 0,
            fec_permille: 0,
            gain_db: -6.0,
            delay_trim_ms: 10,
            feedback_replay: FeedbackReplayWindow::default(),
        },
    );
    let mut peer_dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let (mut stream, _) = listener.accept().expect("accept ADB TCP tunnel");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    // Allow AdbMicTcpSender's connect branch to finish `q.clear_stale()`.
    std::thread::sleep(Duration::from_millis(50));

    send_datagram_to_peers(
        &dgram[..len],
        hdr,
        0,
        &[0u8; 4],
        &[],
        &[],
        None,
        &mut peer_dgram,
        &peers,
        &send_sock,
        &mut socket_v6,
        true,
        &mut adb_sender,
    );

    let mut frame_len = [0u8; 2];
    stream.read_exact(&mut frame_len).expect("read TCP frame len");
    let n = u16::from_be_bytes(frame_len) as usize;
    let mut rx = [0u8; MAX_SAFE_UDP_PAYLOAD];
    stream.read_exact(&mut rx[..n]).expect("read framed packet");
    let decoded = WireHeader::decode(&rx[..n]).expect("decode WireHeader");
    assert_eq!(decoded.stream_id, epoch, "hardware-mic TX must preserve stream_epoch");
    assert_eq!(decoded.sequence, 0);
}

#[test]
fn test_next_unique_stream_epoch_exhaustive_and_wraparound() {
    // Exhaustively check all 256 x 256 = 65,536 (prev, rand) inputs.
    for prev in 0u8..=255 {
        for rand in 0u8..=255 {
            let out = next_unique_stream_epoch(prev, rand);
            assert_ne!(out, 0, "epoch must never be 0 for prev={prev}, rand={rand}");
            if prev != 0 {
                assert_ne!(
                    out, prev,
                    "epoch must differ from prev={prev} for rand={rand}"
                );
            }
        }
    }

    // Explicit wrap-around and boundary checks.
    assert_eq!(next_unique_stream_epoch(0, 0), 1);
    assert_eq!(next_unique_stream_epoch(0, 254), 255);
    assert_eq!(next_unique_stream_epoch(0, 255), 1);

    assert_eq!(next_unique_stream_epoch(1, 0), 2);
    assert_eq!(next_unique_stream_epoch(1, 253), 255);
    assert_eq!(next_unique_stream_epoch(1, 254), 2);
    assert_eq!(next_unique_stream_epoch(1, 255), 3);

    assert_eq!(next_unique_stream_epoch(255, 0), 1);
    assert_eq!(next_unique_stream_epoch(255, 253), 254);
    assert_eq!(next_unique_stream_epoch(255, 254), 1);
    assert_eq!(next_unique_stream_epoch(255, 255), 2);
}

#[test]
fn test_hw_mic_stream_epoch_consecutive_restarts_never_collide() {
    // Even with a fixed random byte across restarts, consecutive epochs must differ.
    let mut prev = 0u8;
    for _ in 0..512 {
        let next = next_unique_stream_epoch(prev, 42);
        assert_ne!(next, 0);
        if prev != 0 {
            assert_ne!(next, prev, "consecutive epochs collided on {next}");
        }
        prev = next;
    }

    // Also verify the live CSPRNG + atomic path across 512 consecutive restarts.
    let mut last = generate_hw_mic_stream_epoch();
    assert_ne!(last, 0);
    for step in 0..512 {
        let next = generate_hw_mic_stream_epoch();
        assert_ne!(next, 0, "step {step} produced epoch 0");
        assert_ne!(next, last, "step {step} collided with previous epoch {last}");
        last = next;
    }
    assert_eq!(LAST_MIC_STREAM_EPOCH.load(Ordering::Relaxed), last);
}



#[test]
fn w2_h8_1_process_frame_into_matches_dsp_output_without_populating_ring() {
    let cfg = crate::sidetone::SidetoneConfig::new();
    cfg.update(true, 60, true);
    let input = [0.25f32, -0.5, 0.75, -0.125, 0.3, -0.4];

    let mut proc_ring = crate::sidetone::SidetoneProcessor::new();
    let mut proc_dsp = crate::sidetone::SidetoneProcessor::new();
    let mut out_ring = [0.0f32; 6];
    let mut out_dsp = [0.0f32; 6];

    let n_ring = proc_ring.process_frame(&input, &mut out_ring, &cfg, false);
    let n_dsp = proc_dsp.process_frame_into(&input, &mut out_dsp, &cfg, false);
    assert_eq!(n_ring, n_dsp);
    assert_eq!(out_ring, out_dsp);
    assert_eq!(proc_ring.buffered_samples(), 6);
    assert_eq!(
        proc_dsp.buffered_samples(),
        0,
        "process_frame_into must not write into the unused internal ring"
    );
}
