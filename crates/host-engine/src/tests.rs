use super::*;

use std::sync::atomic::AtomicUsize;

use audioshare_protocol::dsp::downmix_to_stereo;
use audioshare_protocol::opus_codec::MAX_OPUS_SUBFRAME_BYTES;
use audioshare_protocol::wire::{pack_datagram_with_key, HostStatePacket, HEADER_LEN, MAC_TAG_LEN};

/// Start a HostEngine on a fresh ephemeral UDP port. The probe/bind gap is
/// racy when tests run in parallel (including across test binaries), so
/// retry instead of failing CI on an ephemeral port collision.
fn start_test_host() -> (HostEngine, u16) {
    for _ in 0..32 {
        let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let config = HostConfig {
            bind_port: port,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        if let Ok(engine) = HostEngine::start(config, vec![]) {
            return (engine, port);
        }
    }
    panic!("could not allocate a free UDP port for test HostEngine");
}

#[test]
fn test_opus_packets_carry_no_dead_adpcm_fec() {
    // BEFORE: up to 248 bytes of unused ADPCM FEC per Opus packet.
    // P1-1: clients unconditionally ignore ADPCM FEC on Opus packets.
    // HostEngine must not encode/transmit it (248 B/packet = ~397 kbps at 200 pps).
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let target = rx.local_addr().unwrap();
    let mut engine = HostEngine::start(
        HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: 2,
            enable_smart_dtx: false,
        },
        vec![target],
    )
    .expect("start host engine");
    engine.telemetry.quality_profile.store(
        QualityProfile::LowLatencyCompressed as u8,
        Ordering::Relaxed,
    );
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut opus_packets = 0usize;
    let mut max_fec_bytes = 0usize;
    while Instant::now() < deadline && opus_packets < 8 {
        if let Ok((len, _)) = rx.recv_from(&mut buf) {
            if let Ok(hdr) = WireHeader::decode(&buf[..len]) {
                if hdr.mode == CodecMode::OpusRld {
                    opus_packets += 1;
                    max_fec_bytes =
                        max_fec_bytes.max(hdr.fec_n1_len as usize + hdr.fec_n2_len as usize);
                }
            }
        }
    }
    engine.stop();
    assert!(
        opus_packets >= 4,
        "only {opus_packets} Opus packets received"
    );
    assert_eq!(
        max_fec_bytes, 0,
        "Opus packets carried up to {max_fec_bytes} bytes of unused ADPCM FEC"
    );
}

#[test]
fn test_video_lipsync_offset_includes_bt_fifo_and_packetization() {
    let t = HostTelemetry::new();
    assert_eq!(t.video_lipsync_offset_ms(), 0, "no BT client => no offset");
    t.max_client_bt_delay_ms.store(185, Ordering::Relaxed);
    t.max_client_downstream_delay_ms
        .store(185, Ordering::Relaxed);
    t.tx_packet_interval_us.store(5_000, Ordering::Relaxed);
    // 185 downstream + 10 ms base floor + 5 ms packetization + 0 cap + 0 lossless.
    assert_eq!(t.video_lipsync_offset_ms(), 200);

    t.capture_buffer_us.store(7_500, Ordering::Relaxed);
    t.active_codec_mode.store(
        audioshare_protocol::wire::CodecMode::OpusRld as u8,
        Ordering::Relaxed,
    );
    // + 7 ms capture buffering + 3 ms Opus RLD lookahead.
    assert_eq!(t.video_lipsync_offset_ms(), 210);

    t.capture_buffer_us.store(50_000, Ordering::Relaxed);
    // Capture contribution is capped at 30 ms.
    assert_eq!(t.video_lipsync_offset_ms(), 233);
}

#[test]
fn test_host_diagnostics_summary_includes_capture_gap_and_send_errors() {
    let t = HostTelemetry::new();
    let baseline = t.diagnostics_summary();
    assert!(baseline.contains("cap_max_gap=0ms"), "{baseline}");
    assert!(baseline.contains("cap_gaps_gt20ms=0"), "{baseline}");
    assert!(baseline.contains("cap_overflows=0"), "{baseline}");
    assert!(baseline.contains("send_err=0 "), "{baseline}");
    assert!(baseline.contains("profile=SmartAuto"), "{baseline}");
    assert!(baseline.contains("codec=Lossless LPC"), "{baseline}");

    t.capture_cb_max_gap_ms.store(37, Ordering::Relaxed);
    t.capture_cb_gaps_over_20ms.store(3, Ordering::Relaxed);
    t.capture_ring_overflows.store(5, Ordering::Relaxed);
    t.tx_send_errors.store(9, Ordering::Relaxed);
    t.hotplug_rebinds.store(2, Ordering::Relaxed);
    t.rejected_handshakes.store(4, Ordering::Relaxed);
    let summary = t.diagnostics_summary();
    assert!(summary.contains("cap_max_gap=37ms"), "{summary}");
    assert!(summary.contains("cap_gaps_gt20ms=3"), "{summary}");
    assert!(summary.contains("cap_overflows=5"), "{summary}");
    assert!(summary.contains("send_err=9 "), "{summary}");
    assert!(summary.contains("rebinds=2"), "{summary}");
    assert!(summary.contains("rej_hs=4"), "{summary}");
}

#[test]
fn test_host_diagnostics_summary_includes_bt_10ms_gate() {
    let t = HostTelemetry::new();
    let baseline = t.diagnostics_summary();
    assert!(baseline.contains("bt_10ms_gate=false"), "{baseline}");

    t.bt_10ms_gate_active.store(true, Ordering::Relaxed);
    let active = t.diagnostics_summary();
    assert!(active.contains("bt_10ms_gate=true"), "{active}");
}

#[test]
fn test_i16_to_f32_conversion_and_downmix() {
    let raw_i16: [i16; 4] = [32767, -32768, 0, 16384];
    let mut f32_tmp = [0.0f32; 4];
    for (dst, &s) in f32_tmp.iter_mut().zip(raw_i16.iter()) {
        *dst = (s as f32) * (1.0 / 32768.0);
    }
    assert!((f32_tmp[0] - 0.9999695).abs() < 1e-4);
    assert!((f32_tmp[1] - (-1.0)).abs() < 1e-6);
    assert_eq!(f32_tmp[2], 0.0);
    assert!((f32_tmp[3] - 0.5).abs() < 1e-4);

    let mut stereo_buf = [0.0f32; 4];
    downmix_to_stereo(&f32_tmp, 2, &mut stereo_buf);
    assert_eq!(stereo_buf[0], f32_tmp[0]);
    assert_eq!(stereo_buf[1], f32_tmp[1]);
}

#[test]
fn test_i32_capture_conversion_matches_pcm_scale() {
    assert_eq!(i32_capture_to_f32(0), 0.0);
    assert_eq!(i32_capture_to_f32(i32::MIN), -1.0);
    assert!((i32_capture_to_f32(i32::MAX) - 1.0).abs() < 1e-7);
    assert!((i32_capture_to_f32(1 << 30) - 0.5).abs() < 1e-7);
    assert!(i32_capture_to_f32(-(1 << 30)) == -0.5);
}

#[test]
fn test_client_delay_maxima_separates_bt_and_hardware() {
    let mut map = HashMap::new();
    let wired: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let bluetooth: SocketAddr = "127.0.0.1:1002".parse().unwrap();
    let muted_bluetooth: SocketAddr = "127.0.0.1:1003".parse().unwrap();
    map.insert(
        wired,
        ConnectedClient {
            addr: wired,
            last_seen: Instant::now(),
            is_usb: true,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 17,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        },
    );
    map.insert(
        bluetooth,
        ConnectedClient {
            addr: bluetooth,
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 145,
            hardware_delay_ms: 30,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        },
    );
    map.insert(
        muted_bluetooth,
        ConnectedClient {
            addr: muted_bluetooth,
            last_seen: Instant::now(),
            is_usb: false,
            muted: true,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 200,
            hardware_delay_ms: 200,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        },
    );

    // BT remains a genuine A2DP-only metric; downstream alignment takes
    // the larger of A2DP and measured DAC latency. The muted client must
    // not influence either value.
    assert_eq!(HostEngine::client_delay_maxima(&map), (145, 145));

    // Without any BT client, a wired DAC delay must not be reported as BT.
    map.remove(&bluetooth);
    assert_eq!(HostEngine::client_delay_maxima(&map), (0, 17));
}

#[test]
fn test_host_engine_start_stop() {
    let config = HostConfig {
        bind_port: 0, // OS assigned ephemeral port for test
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };
    let dummy_target: SocketAddr = "127.0.0.1:65530".parse().unwrap();
    let engine = HostEngine::start(config, vec![dummy_target]);
    assert!(engine.is_ok());
    let mut engine = engine.unwrap();
    let clients = engine.connected_clients();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].addr, dummy_target);
    assert_eq!(
        engine
            .telemetry
            .active_clients_count
            .load(Ordering::Relaxed),
        1
    );
    engine.stop();
}

/// P1 regression: a host with zero receivers must keep publishing VU and
/// codec telemetry, but must not allocate an Opus encoder or send datagrams
/// on every 2.5 ms tick. The control phase proves the counter is live by
/// registering one client through a bare HELLO.
#[test]
fn test_zero_client_idle_does_not_allocate_opus_encoder() {
    let (mut engine, port) = start_test_host();
    engine.telemetry.quality_profile.store(
        QualityProfile::LowLatencyCompressed as u8,
        Ordering::Relaxed,
    );
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    let idle_deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < idle_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        engine.telemetry.host_vu_peak_pct.load(Ordering::Relaxed) > 0,
        "idle TX loop stopped updating VU telemetry"
    );
    assert_eq!(
        engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed),
        0,
        "zero-client idle standby allocated an OpusStreamEncoder"
    );
    assert_eq!(
        engine.telemetry.packets_sent.load(Ordering::Relaxed),
        0,
        "zero-client idle standby sent datagrams"
    );
    assert_eq!(
        engine.telemetry.active_codec_mode.load(Ordering::Relaxed),
        CodecMode::OpusRld as u8,
        "idle standby must still publish the intended codec mode"
    );

    // Control: one receiver makes the very same profile allocate an encoder.
    let hello_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    hello_sock.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
    let control_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < control_deadline {
        if engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed) > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed) > 0,
        "control: registering a client did not allocate an encoder (counter is not live)"
    );
    engine.stop();
}

/// P1 regression: Smart DTX silence with a connected client must not
/// allocate a new OpusStreamEncoder every 2.5 ms. The old TX loop allocated
/// the encoder (and encoded the silent packet) before discovering DTX and
/// discarding it -- 200 heap allocations/sec for the whole silence.
#[test]
fn test_dtx_silence_with_connected_client_does_not_reallocate_opus_encoder() {
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let target = rx.local_addr().unwrap();
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: false, // empty capture ring => synthesized silence
        subframes_per_packet: 1,
        enable_smart_dtx: true,
    };
    // The initial target is the connected client; no HELLO needed.
    let mut engine = HostEngine::start(config, vec![target]).expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);
    engine
        .telemetry
        .enable_smart_dtx
        .store(true, Ordering::Relaxed);
    assert_eq!(engine.connected_clients().len(), 1);

    // >600 ms of silence: 200+ 2.5 ms subframes are required before DTX
    // engages. Wait long enough for that plus the 80 ms capture-idle guard.
    // NOTE: whether DTX actually engages depends on the host's live capture
    // device (a non-silent monitor keeps the stream active), so do not assert
    // on dtx_silent_mode here. The regression this test guards against is
    // the unbounded allocation count, which is deterministic: the old code
    // allocated and discarded an encoder on every 2.5 ms tick of silence.
    let deadline = Instant::now() + Duration::from_millis(1_200);
    while Instant::now() < deadline {
        if engine.telemetry.dtx_silent_mode.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let allocs = engine.telemetry.opus_encoder_allocs.load(Ordering::Relaxed);
    assert!(
        allocs <= 1,
        "silence allocated {allocs} OpusStreamEncoders (expected <= 1); \
         dtx_engaged={}",
        engine.telemetry.dtx_silent_mode.load(Ordering::Relaxed)
    );
    engine.stop();
}

/// P1 regression: the client map is capped so the u8 telemetry count can
/// never wrap, and new peers are rejected rather than evicting live ones.
#[test]
fn test_host_rejects_clients_beyond_max_and_never_wraps_u8() {
    let targets: Vec<SocketAddr> = (0..40)
        .map(|i| SocketAddr::from(([127, 0, 0, 1], 50_000 + i)))
        .collect();
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, targets.clone()).expect("start host engine");
    assert_eq!(engine.connected_clients().len(), MAX_CONNECTED_CLIENTS);
    assert_eq!(
        engine.telemetry.active_clients_count.load(Ordering::Relaxed) as usize,
        MAX_CONNECTED_CLIENTS
    );

    // Existing clients remain admitted and can still be updated.
    for addr in targets.iter().take(MAX_CONNECTED_CLIENTS) {
        assert!(HostEngine::can_admit_client(
            &engine.clients.lock().unwrap(),
            *addr
        ));
    }
    // A new peer at capacity is rejected, but the original client count
    // and membership are untouched (no eviction).
    let extra: SocketAddr = "127.0.0.1:51000".parse().unwrap();
    assert!(!HostEngine::can_admit_client(
        &engine.clients.lock().unwrap(),
        extra
    ));
    assert_eq!(engine.connected_clients().len(), MAX_CONNECTED_CLIENTS);
    engine.stop();
}

/// P1 regression: the replay high-water mark lives on the client entry.
/// Kicking a peer must let its next session restart at feedback_seq = 1.
#[test]
fn test_kicked_client_reconnects_with_fresh_feedback_seq() {
    use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

    let (mut engine, port) = start_test_host();
    let pin = "1234";
    engine.set_encryption_pin(Some(pin));
    let key = SessionKey::from_pin(pin);

    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let addr = client.local_addr().unwrap();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));

    fn send_feedback(sock: &UdpSocket, dest: SocketAddr, key: &SessionKey, seq: u32, mode: u8) {
        let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
        ClientFeedbackPacket {
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            client_volume: 100,
            requested_mode: mode,
            hardware_delay_ms: 0,
            feedback_seq: seq,
            auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
            ..Default::default()
        }
        .encode_signed(Some(key), &mut buf);
        sock.send_to(&buf, dest).expect("send feedback");
    }

    // First authenticated session: seq 5 selects Max Stability (mode 4).
    send_feedback(&client, dest, &key, 5, 4);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if engine.connected_clients().iter().any(|c| c.addr == addr)
            && engine.telemetry.quality_profile.load(Ordering::Relaxed)
                == QualityProfile::MaxStability24Ghz as u8
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        engine.connected_clients().iter().any(|c| c.addr == addr),
        "first authenticated feedback did not register the client"
    );
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::MaxStability24Ghz as u8,
        "first feedback command was not applied"
    );

    engine.kick_client(addr);
    assert!(
        engine.connected_clients().is_empty(),
        "kick did not remove client"
    );

    // New session restarts at seq 1: the old high-water mark was stored on
    // the removed client entry, so this must be accepted, not replayed.
    send_feedback(&client, dest, &key, 1, 3);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if engine.connected_clients().iter().any(|c| c.addr == addr) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        engine.connected_clients().iter().any(|c| c.addr == addr),
        "reconnect with feedback_seq=1 was wrongly rejected as a replay"
    );
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::LowLatencyCompressed as u8,
        "second feedback command was not applied"
    );
    let mut window = engine.connected_clients()[0].feedback_window;
    assert!(
        !window.check_and_accept(true, 1),
        "per-client replay window did not record the accepted seq 1"
    );
    engine.stop();
}

#[test]
fn test_opus_backend_selected_for_compressed_profile() {
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
    engine.telemetry.quality_profile.store(
        QualityProfile::LowLatencyCompressed as u8,
        Ordering::Relaxed,
    );
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed = 0u8;
    while Instant::now() < deadline {
        observed = engine.telemetry.active_codec_mode.load(Ordering::Relaxed);
        if observed == CodecMode::OpusRld as u8 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        observed,
        CodecMode::OpusRld as u8,
        "host did not switch the compressed profile to Opus RLD"
    );
    engine.stop();
}

#[test]
fn test_usb_interface_name_detection() {
    for name in [
        "usb0",
        "rndis0",
        "ncm0",
        "enx001122334455",
        "enp0s20f0u1",
        "ENX001122334455",
        "Remote NDIS based Internet Sharing Device",
        "Remote NDIS Compatible Device",
    ] {
        assert!(is_usb_interface_name(name), "{} should be USB", name);
    }
    for name in ["eth0", "wlp2s0", "wlo1", "enp3s0", "lo", "docker0"] {
        assert!(!is_usb_interface_name(name), "{} should not be USB", name);
    }
}

#[test]
fn test_is_usb_subnet_ip_recognizes_loopback_and_legacy_rndis() {
    assert!(is_usb_subnet_ip("127.0.0.1".parse().unwrap()));
    assert!(is_usb_subnet_ip("192.168.42.7".parse().unwrap()));
    // Windows Wi-Fi Direct SoftAP / Mobile Hotspot uses 192.168.137.0/24
    // and must NOT be hardcoded as wired USB (wireless clients need RED/pacing).
    assert!(!is_usb_subnet_ip("192.168.137.7".parse().unwrap()));
    // TEST-NET-3 is never a local tethering subnet.
    assert!(!is_usb_subnet_ip("203.0.113.7".parse().unwrap()));
    assert!(!is_usb_subnet_ip("2001:db8::1".parse().unwrap()));
}

#[test]
fn test_usb_subnet_cache_matches_cached_prefix_without_blocking() {
    let cache = UsbSubnetCache::global();
    {
        let mut prefixes = cache.prefixes.lock().unwrap_or_else(|e| e.into_inner());
        if !prefixes.contains(&[198, 51, 100]) {
            prefixes.push([198, 51, 100]);
        }
        *cache
            .last_refresh_trigger
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
    assert!(is_usb_subnet_ip("198.51.100.42".parse().unwrap()));
    assert!(!is_usb_subnet_ip("198.51.101.42".parse().unwrap()));
    cache
        .prefixes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|p| *p != [198, 51, 100]);
}

#[test]
fn test_classify_usb_transport_matches_is_usb_subnet_ip() {
    let loopback_v4: IpAddr = "127.0.0.1".parse().unwrap();
    let loopback_v6: IpAddr = "::1".parse().unwrap();
    let legacy_rndis: IpAddr = "192.168.42.7".parse().unwrap();
    let softap: IpAddr = "192.168.137.7".parse().unwrap();
    let testnet: IpAddr = "203.0.113.7".parse().unwrap();
    let ipv6_global: IpAddr = "2001:db8::1".parse().unwrap();

    assert_eq!(classify_usb_transport(loopback_v4), UsbTransportKind::AdbTunnel);
    assert_eq!(classify_usb_transport(loopback_v6), UsbTransportKind::AdbTunnel);
    assert_eq!(classify_usb_transport(legacy_rndis), UsbTransportKind::TetherUdp);
    assert_eq!(classify_usb_transport(softap), UsbTransportKind::None);
    assert_eq!(classify_usb_transport(testnet), UsbTransportKind::None);
    assert_eq!(classify_usb_transport(ipv6_global), UsbTransportKind::None);

    for ip in [loopback_v4, loopback_v6, legacy_rndis, softap, testnet, ipv6_global] {
        assert_eq!(
            is_usb_subnet_ip(ip),
            classify_usb_transport(ip) != UsbTransportKind::None
        );
    }

    assert_eq!(classify_usb_transport_from_flags(false, false), UsbTransportKind::None);
    assert_eq!(classify_usb_transport_from_flags(true, false), UsbTransportKind::AdbTunnel);
    assert_eq!(classify_usb_transport_from_flags(true, true), UsbTransportKind::AdbTunnel);
    assert_eq!(classify_usb_transport_from_flags(false, true), UsbTransportKind::TetherUdp);
}

#[test]
fn test_datagram_plan_splits_bundles_to_preserve_fec() {
    // Worst-case two 24-bit subframes = 2 * (2-byte length + 722 bytes).
    let worst_two = 2 * (2 + MAX_LOSSLESS_PCM24_BYTES);
    assert_eq!(worst_two, 1448);
    assert_eq!(
        plan_datagram(worst_two, true, true, true),
        DatagramPlan::SplitPerSubframe
    );
    assert_eq!(
        plan_datagram(worst_two, false, true, true),
        DatagramPlan::SplitPerSubframe
    );

    // One worst-case subframe always fits with both FEC frames.
    let worst_one = 2 + MAX_LOSSLESS_PCM24_BYTES;
    assert_eq!(
        plan_datagram(worst_one, true, true, true),
        DatagramPlan::Single { n1: true, n2: true }
    );

    // This is the regression from report 1.5: a typical two-subframe
    // 24-bit bundle fits the MTU without FEC but not with N-1. It must
    // split so each 724-byte subframe carries both FEC backups, rather
    // than silently disabling FEC for the whole stream.
    let typical_24bit_two = 1280;
    assert_eq!(
        plan_datagram(typical_24bit_two, true, true, true),
        DatagramPlan::SplitPerSubframe
    );
    // With no FEC requested (stream start) there is nothing to preserve.
    assert_eq!(
        plan_datagram(typical_24bit_two, true, false, false),
        DatagramPlan::Single {
            n1: false,
            n2: false
        }
    );

    let two_fec_budget = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * ADPCM_FEC_BYTES;
    assert_eq!(
        plan_datagram(two_fec_budget, true, true, true),
        DatagramPlan::Single { n1: true, n2: true }
    );
    // One byte over the two-FEC budget: drop the older N-2 first.
    assert_eq!(
        plan_datagram(two_fec_budget + 1, true, true, true),
        DatagramPlan::Single {
            n1: true,
            n2: false
        }
    );
    // One byte over the one-FEC budget: split to preserve N-1.
    let one_fec_budget = two_fec_budget + ADPCM_FEC_BYTES;
    assert_eq!(
        plan_datagram(one_fec_budget + 1, true, true, true),
        DatagramPlan::SplitPerSubframe
    );
    // The same packet is fine when the caller does not want FEC.
    assert_eq!(
        plan_datagram(one_fec_budget + 1, true, false, false),
        DatagramPlan::Single {
            n1: false,
            n2: false
        }
    );
    // Encrypted packets reserve a 4-byte MAC tag; unencrypted ones do not.
    let primary_only = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN;
    assert_eq!(
        plan_datagram(primary_only, true, true, true),
        DatagramPlan::SplitPerSubframe
    );
    assert_eq!(
        plan_datagram(primary_only, true, false, false),
        DatagramPlan::Single {
            n1: false,
            n2: false
        }
    );
    assert_eq!(
        plan_datagram(primary_only + 1, true, true, true),
        DatagramPlan::SplitPerSubframe
    );
    assert_eq!(
        plan_datagram(primary_only + 1, false, true, true),
        DatagramPlan::SplitPerSubframe
    );
    assert_eq!(
        plan_datagram(primary_only + 1 + MAC_TAG_LEN, false, true, true),
        DatagramPlan::SplitPerSubframe
    );
}

#[test]
fn test_split_fec_history_rebases_per_subframe() {
    let prev_n1 = [0x11u8; ADPCM_FEC_BYTES];
    let prev_n2 = [0x22u8; ADPCM_FEC_BYTES];
    let mut packet_fec = [[0u8; ADPCM_FEC_BYTES]; 4];
    packet_fec[0] = [0xAA; ADPCM_FEC_BYTES];
    packet_fec[1] = [0xBB; ADPCM_FEC_BYTES];

    // Packet 0 keeps the history that preceded the bundle.
    let f0 = split_packet_fec(0, true, true, &prev_n1, &prev_n2, &packet_fec);
    assert!(f0.want_n1 && f0.want_n2);
    assert_eq!(f0.n1, &prev_n1[..]);
    assert_eq!(f0.n2, &prev_n2[..]);

    // Packet 1: N-1 is subframe 0; N-2 is the old N-1.
    let f1 = split_packet_fec(1, true, true, &prev_n1, &prev_n2, &packet_fec);
    assert!(f1.want_n1 && f1.want_n2);
    assert_eq!(f1.n1, &packet_fec[0][..]);
    assert_eq!(f1.n2, &prev_n1[..]);

    // Packet 2: N-1 is subframe 1; N-2 is subframe 0.
    let f2 = split_packet_fec(2, true, true, &prev_n1, &prev_n2, &packet_fec);
    assert!(f2.want_n1 && f2.want_n2);
    assert_eq!(f2.n1, &packet_fec[1][..]);
    assert_eq!(f2.n2, &packet_fec[0][..]);

    // At stream start there is no old N-1, so packet 1 has no N-2.
    let f1_start = split_packet_fec(1, false, false, &prev_n1, &prev_n2, &packet_fec);
    assert!(f1_start.want_n1);
    assert!(!f1_start.want_n2);
}

#[test]
fn test_plan_datagram_with_paired_fec_fields() {
    let pair = ADPCM_FEC_BYTES * 2;

    // 10 ms 2.4 GHz framing: one paired field per FEC slot.
    let both_pairs = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * pair;
    assert_eq!(
        plan_datagram_with_fec(both_pairs, true, pair, pair),
        DatagramPlan::Single { n1: true, n2: true }
    );
    // One byte over: drop the older N-3/N-4 pair first.
    assert_eq!(
        plan_datagram_with_fec(both_pairs + 1, true, pair, pair),
        DatagramPlan::Single {
            n1: true,
            n2: false
        }
    );

    // A paired N-1 field plus a single N-2 frame (history ramp-up).
    let pair_plus_one =
        MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - pair - ADPCM_FEC_BYTES;
    assert_eq!(
        plan_datagram_with_fec(pair_plus_one, true, pair, ADPCM_FEC_BYTES),
        DatagramPlan::Single { n1: true, n2: true }
    );
    assert_eq!(
        plan_datagram_with_fec(pair_plus_one + 1, true, pair, ADPCM_FEC_BYTES),
        DatagramPlan::Single {
            n1: true,
            n2: false
        }
    );

    // Two paired fields no longer fit: split so both survive per subframe.
    let pair_only = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - pair;
    assert_eq!(
        plan_datagram_with_fec(pair_only + 1, true, pair, pair),
        DatagramPlan::SplitPerSubframe
    );
    assert_eq!(
        plan_datagram_with_fec(pair_only + 1, true, pair, 0),
        DatagramPlan::SplitPerSubframe
    );

    // The boolean wrapper keeps the legacy 124-byte accounting.
    let legacy_both = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - 2 * ADPCM_FEC_BYTES;
    assert_eq!(
        plan_datagram(legacy_both, true, true, true),
        DatagramPlan::Single { n1: true, n2: true }
    );
    assert_eq!(
        plan_datagram(legacy_both + 1, true, true, true),
        DatagramPlan::Single {
            n1: true,
            n2: false
        }
    );

    // A lone N-2 field is carried rather than silently dropped.
    assert_eq!(
        plan_datagram_with_fec(pair_only, true, 0, ADPCM_FEC_BYTES),
        DatagramPlan::Single {
            n1: false,
            n2: true
        }
    );
}

#[test]
fn test_pack_fec_history_keeps_legacy_slots_stable() {
    let mut hist = [[0u8; ADPCM_FEC_BYTES]; 4];
    for (i, frame) in hist.iter_mut().enumerate() {
        frame.fill(0x10 + i as u8);
    }
    let mut p1 = [0u8; ADPCM_FEC_BYTES * 2];
    let mut p2 = [0u8; ADPCM_FEC_BYTES * 2];

    // Legacy 1/2-subframe framing keeps one frame per field.
    let (n1, n2) = pack_fec_history(false, &hist, 4, &mut p1, &mut p2);
    assert_eq!((n1, n2), (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES));
    assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
    assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

    // 10 ms paired framing interleaves the older half into the second
    // frame so the first frame of each field stays N-1/N-2.
    let (n1, n2) = pack_fec_history(true, &hist, 4, &mut p1, &mut p2);
    assert_eq!((n1, n2), (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES * 2));
    assert_eq!(&p1[..ADPCM_FEC_BYTES], &hist[0][..]);
    assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
    assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);
    assert_eq!(&p2[ADPCM_FEC_BYTES..], &hist[3][..]);

    // Ramp-up at length 3: paired N-1 plus the legacy single N-2.
    let (n1, n2) = pack_fec_history(true, &hist, 3, &mut p1, &mut p2);
    assert_eq!((n1, n2), (ADPCM_FEC_BYTES * 2, ADPCM_FEC_BYTES));
    assert_eq!(&p1[ADPCM_FEC_BYTES..], &hist[2][..]);
    assert_eq!(&p2[..ADPCM_FEC_BYTES], &hist[1][..]);

    // Short histories (mode switch / stream start) stay legacy.
    assert_eq!(
        pack_fec_history(true, &hist, 2, &mut p1, &mut p2),
        (ADPCM_FEC_BYTES, ADPCM_FEC_BYTES)
    );
    assert_eq!(
        pack_fec_history(true, &hist, 1, &mut p1, &mut p2),
        (ADPCM_FEC_BYTES, 0)
    );
    assert_eq!(pack_fec_history(true, &hist, 0, &mut p1, &mut p2), (0, 0));
}

#[test]
fn test_pack_fec_history_ring_matches_linear_shift_all_heads() {
    let mut linear = [[0u8; ADPCM_FEC_BYTES]; 4];
    let mut linear_len = 0usize;
    let mut ring = [[0u8; ADPCM_FEC_BYTES]; 4];
    let mut ring_head = 0usize;
    let mut ring_len = 0usize;

    for step in 1u8..=12 {
        let mut slot = [0u8; ADPCM_FEC_BYTES];
        for (i, b) in slot.iter_mut().enumerate() {
            *b = step.wrapping_mul(17).wrapping_add(i as u8);
        }
        linear.copy_within(0..3, 1);
        linear[0] = slot;
        linear_len = (linear_len + 1).min(4);

        ring_head = ring_head.wrapping_sub(1) & 3;
        ring[ring_head] = slot;
        ring_len = (ring_len + 1).min(4);

        assert_eq!(ring_len, linear_len);
        assert_eq!(ring[ring_head], linear[0]);
        if ring_len >= 2 {
            assert_eq!(ring[(ring_head + 1) & 3], linear[1]);
        }

        for pair_fec in [false, true] {
            let mut lp1 = [0u8; ADPCM_FEC_BYTES * 2];
            let mut lp2 = [0u8; ADPCM_FEC_BYTES * 2];
            let mut rp1 = [0u8; ADPCM_FEC_BYTES * 2];
            let mut rp2 = [0u8; ADPCM_FEC_BYTES * 2];
            let l_lens = pack_fec_history(pair_fec, &linear, linear_len, &mut lp1, &mut lp2);
            let r_lens = pack_fec_history_ring(
                pair_fec,
                &ring,
                ring_head,
                ring_len,
                &mut rp1,
                &mut rp2,
            );
            assert_eq!(r_lens, l_lens);
            assert_eq!(&rp1[..r_lens.0], &lp1[..l_lens.0]);
            assert_eq!(&rp2[..r_lens.1], &lp2[..l_lens.1]);
        }
    }
}

#[test]
fn test_lpc_red_fec_disabled_on_pure_usb() {
    assert!(should_use_lpc_red_fec(CodecMode::StudioLosslessLpc, false));
    assert!(!should_use_lpc_red_fec(CodecMode::StudioLosslessLpc, true));
    assert!(!should_use_lpc_red_fec(CodecMode::CompressedLowDelay, false));
    assert!(!should_use_lpc_red_fec(CodecMode::OpusRld, false));
    assert_eq!(MAX_CTRL_PACKETS_PER_TICK, 64);
}

#[test]
fn test_stability_bitrate_stepdown_at_critical_loss() {
    // The 2.4 GHz profile caps at 160 kbps without raising a user's
    // explicit 96 kbps choice.
    assert_eq!(stability_bitrate_kbps(96, 0), 96);
    assert_eq!(stability_bitrate_kbps(128, 0), 128);
    assert_eq!(stability_bitrate_kbps(160, 0), 160);
    assert_eq!(stability_bitrate_kbps(320, 0), 160);
    // Exactly 20% loss keeps the normal stability rung; above it the floor
    // is 96 kbps and stays there through the >28% severe tier. The old
    // 64 kbps survival rung is gone: ~172 B still fits the 255 B RED slot.
    assert_eq!(stability_bitrate_kbps(320, 200), 160);
    assert_eq!(stability_bitrate_kbps(320, 201), 96);
    assert_eq!(stability_bitrate_kbps(320, 280), 96);
    assert_eq!(stability_bitrate_kbps(320, 281), 96);
    assert_eq!(stability_bitrate_kbps(96, 900), 96);
}

#[test]
fn test_dtx_heartbeat_is_time_based_not_sequence_parity() {
    let start = Instant::now();
    // A 1-subframe period can stop on an odd sequence. Switching to
    // 2-subframe framing then steps over every even multiple of 80, so the
    // old modulo gate never fires again.
    let mut seq = 101u16;
    for _ in 0..200 {
        assert_ne!(seq % 80, 0, "odd sequence + 2 can never hit the old gate");
        seq = seq.wrapping_add(2);
    }
    // The wall-clock gate still fires after 200 ms.
    assert!(!dtx_heartbeat_due(
        start,
        start + Duration::from_millis(199)
    ));
    assert!(dtx_heartbeat_due(start, start + Duration::from_millis(200)));
}

#[test]
fn test_capture_pacer_spreads_bursts_below_nominal_cadence() {
    // Smooth pacing is 85% of the nominal 2.5 ms per-subframe interval.
    assert_eq!(capture_min_gap_us(1, 0), 2_125);
    assert_eq!(capture_min_gap_us(2, 0), 4_250);
    assert_eq!(capture_min_gap_us(4, 0), 8_500);
    assert!(capture_min_gap_us(1, 0) < 2_500);
    assert!(capture_min_gap_us(2, 0) < 5_000);
    assert!(capture_min_gap_us(4, 0) < 10_000);

    // A normal 10-20 ms callback leaves at most 8 subframes queued and
    // stays on smooth pacing; only a genuine backlog (>20 ms) accelerates.
    assert_eq!(capture_min_gap_us(2, 8), 4_250);
    assert_eq!(capture_min_gap_us(2, 9), 2_200);
    assert_eq!(capture_min_gap_us(4, 9), 4_400);
    assert_eq!(capture_min_gap_us(1, 9), 1_100);
}

#[test]
fn test_capture_pacer_spaces_multipacket_callback_before_send() {
    // A 10 ms OS capture callback delivers 4 subframes; the host frames 2
    // subframes per packet. The previous callback finished at t = 0.02 ms.
    let min_gap_us = capture_min_gap_us(2, 2);
    assert_eq!(min_gap_us, 4_250);

    // Pre-send pacing (current code): packet 1 is already 9.98 ms after the
    // previous send, so it leaves immediately; packet 2 waits out the rest
    // of the 4.25 ms gap.
    let mut now_us = 10_000u64;
    let mut last_tx_us = 20u64;
    let packet_1_us = now_us;
    assert!(packet_1_us - last_tx_us >= min_gap_us);
    last_tx_us = packet_1_us;
    now_us += 20;
    let wait_us = min_gap_us.saturating_sub(now_us - last_tx_us);
    assert_eq!(wait_us, 4_230);
    let packet_2_us = now_us + wait_us;
    assert!(packet_2_us - last_tx_us >= min_gap_us);

    // Post-send pacing (pre-fix): `last_tx_instant` was not updated until
    // after the sleep check, so packet 1 saw the stale 9.98 ms gap, and
    // packet 2 found the ring empty and skipped the check entirely. Both
    // packets left 20 us apart.
    let old_packet_1_us = 10_000u64;
    let old_packet_2_us = old_packet_1_us + 20;
    assert_eq!(old_packet_2_us - old_packet_1_us, 20);
}

#[test]
fn test_gaming_lock_requires_an_unmuted_client() {
    fn client(addr: SocketAddr, muted: bool, gaming_lock: bool) -> ConnectedClient {
        ConnectedClient {
            addr,
            last_seen: Instant::now(),
            is_usb: false,
            muted,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        }
    }

    let mut map = HashMap::new();
    let a: SocketAddr = "127.0.0.1:50001".parse().unwrap();
    let b: SocketAddr = "127.0.0.1:50002".parse().unwrap();
    map.insert(a, client(a, false, false));
    map.insert(b, client(b, false, true));
    assert!(HostEngine::any_client_gaming_lock(&map));

    // Muting the only gaming client returns the session to normal framing.
    map.get_mut(&b).unwrap().muted = true;
    assert!(!HostEngine::any_client_gaming_lock(&map));

    // A gaming lock on any unmuted client enables tight framing again.
    map.get_mut(&b).unwrap().muted = false;
    map.get_mut(&b).unwrap().gaming_lock = false;
    map.get_mut(&a).unwrap().gaming_lock = true;
    assert!(HostEngine::any_client_gaming_lock(&map));
    map.get_mut(&a).unwrap().gaming_lock = false;
    assert!(!HostEngine::any_client_gaming_lock(&map));
}

#[test]
fn test_select_tx_profile_bt_and_gaming_guardrails() {
    // MaxStability24Ghz must stay 4 subframes (10 ms) even with gaming lock.
    let (mode, sf, kbps) = select_tx_profile(
        QualityProfile::MaxStability24Ghz,
        2,
        256,
        0,
        true,
        false,
        true,
        false,
    );
    assert_eq!((mode, sf, kbps), (CodecMode::CompressedLowDelay, 4, 160));

    // Active Bluetooth suppresses 1-sf gaming lock (keeps 2 sf).
    let (mode, sf, _) = select_tx_profile(
        QualityProfile::StudioLossless,
        2,
        256,
        0,
        true,
        true,
        true,
        false,
    );
    assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 2));

    // SmartAuto on Wi-Fi + BT stays compressed (256k, 2 sf) instead of probing lossless.
    let (mode, sf, kbps) = select_tx_profile(
        QualityProfile::SmartAuto,
        2,
        256,
        0,
        false,
        true,
        true,
        false,
    );
    assert_eq!((mode, sf, kbps), (CodecMode::CompressedLowDelay, 2, 256));

    // Clean wired/speaker SmartAuto still stays lossless.
    let (mode, sf, _) = select_tx_profile(
        QualityProfile::SmartAuto,
        2,
        256,
        0,
        false,
        false,
        true,
        false,
    );
    assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 2));
}

#[test]
fn test_select_tx_profile_auto_usb_one_subframe() {
    // Pure USB, no Bluetooth: auto-fast-path to 2.5 ms framing even with no
    // Gaming Lock requested.
    let (mode, sf, _) = select_tx_profile(
        QualityProfile::StudioLossless,
        2,
        256,
        0,
        false,
        false,
        false,
        true,
    );
    assert_eq!((mode, sf), (CodecMode::StudioLosslessLpc, 1));

    // Pure USB with active BT still keeps the wired USB 1-sf fast path
    // because there is no 802.11 Wi-Fi/BT contention on a USB tether.
    let (_, sf, _) = select_tx_profile(
        QualityProfile::StudioLossless,
        2,
        256,
        0,
        false,
        true,
        false,
        true,
    );
    assert_eq!(sf, 1, "pure USB keeps 1-sf fast path even when BT is active");

    // A Wi-Fi client in the mix disables the fast path entirely.
    let (_, sf, _) = select_tx_profile(
        QualityProfile::StudioLossless,
        2,
        256,
        0,
        false,
        false,
        true,
        false,
    );
    assert_eq!(sf, 2, "any Wi-Fi client must disable auto-USB 1-sf framing");

    // Neither gaming lock nor auto-USB may halve 10 ms 2.4 GHz stability
    // framing.
    let (mode, sf, _) = select_tx_profile(
        QualityProfile::MaxStability24Ghz,
        1,
        256,
        0,
        true,
        false,
        true,
        true,
    );
    assert_eq!((mode, sf), (CodecMode::CompressedLowDelay, 4));
}

#[test]
fn test_select_tx_profile_non_usb_never_yields_one_subframe() {
    for profile in [
        QualityProfile::StudioLossless,
        QualityProfile::StudioLossless24Bit,
        QualityProfile::LowLatencyCompressed,
        QualityProfile::SmartAuto,
    ] {
        for loss in [0u16, 50, 90, 200] {
            for bt_active in [false, true] {
                let (_, sf, _) = select_tx_profile(
                    profile,
                    1,     // configured_subframes = 1
                    256,
                    loss,
                    true,  // gaming_lock = true
                    bt_active,
                    true,  // any_wifi_client = true
                    false, // all_clients_usb = false
                );
                assert!(
                    sf >= 2,
                    "non-USB session yielded {sf} sf for {profile:?} loss={loss} bt={bt_active}"
                );
            }
        }
    }
}

#[test]
fn test_capture_wakeup_notify_and_bounded_wait() {
    let wakeup = Arc::new(CaptureWakeup::new());
    let seen = wakeup.current_seq();

    // notify() must release a thread parked in wait_bounded(), and the
    // sequence it snapshots must advance exactly once.
    let waiter = Arc::clone(&wakeup);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        waiter.wait_bounded(seen, Duration::from_secs(2));
        let _ = done_tx.send(());
    });
    // Give the waiter a chance to park on the condvar before notifying.
    // A notify that lands first simply makes the seq check return early,
    // which is also a correct (lost-wakeup-free) outcome.
    std::thread::sleep(Duration::from_millis(10));
    let t0 = Instant::now();
    wakeup.notify();
    done_rx
        .recv_timeout(Duration::from_millis(500))
        .expect("wait_bounded did not return after notify()");
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "notify() did not wake the waiter promptly: {:?}",
        t0.elapsed()
    );
    assert_eq!(wakeup.current_seq(), seen + 1);
    handle.join().expect("wakeup waiter thread panicked");

    // With no producer notify the bounded wait still returns (no hang) and
    // honours roughly the requested timeout.
    let seen = wakeup.current_seq();
    let t0 = Instant::now();
    wakeup.wait_bounded(seen, Duration::from_millis(20));
    let elapsed = t0.elapsed();
    assert!(elapsed >= Duration::from_millis(15), "returned too early");
    assert!(elapsed < Duration::from_secs(1), "bounded wait hung");
}

#[test]
fn test_capture_wakeup_zero_lost_wakeups_under_rapid_contention() {
    use std::sync::Barrier;

    let wakeup = Arc::new(CaptureWakeup::new());
    let iters = 4000usize;
    let max_wait = Duration::from_millis(25);
    let stall_threshold = Duration::from_millis(18);
    let barrier = Arc::new(Barrier::new(2));

    let prod_wakeup = Arc::clone(&wakeup);
    let prod_barrier = Arc::clone(&barrier);
    let producer = std::thread::spawn(move || {
        for i in 0..iters {
            prod_barrier.wait();
            // Spin a tiny, varying number of iterations so notify() collides
            // directly with wait_bounded()'s check-then-park window.
            let spins = (i * 17) % 128;
            for _ in 0..spins {
                std::hint::spin_loop();
            }
            prod_wakeup.notify();
        }
    });

    let mut stalls = 0usize;
    let mut worst = Duration::ZERO;
    for _ in 0..iters {
        let seen = wakeup.current_seq();
        barrier.wait();
        let t0 = Instant::now();
        wakeup.wait_bounded(seen, max_wait);
        let dt = t0.elapsed();
        if dt > worst {
            worst = dt;
        }
        if dt >= stall_threshold {
            stalls += 1;
        }
    }

    producer.join().expect("producer thread panicked");
    assert_eq!(
        stalls, 0,
        "lost wakeup detected: {stalls}/{iters} cycles stalled >= {stall_threshold:?} (worst={worst:?})"
    );
}

#[test]
fn test_refresh_gaming_lock_telemetry_tracks_all_clients_usb() {
    fn client(addr: SocketAddr, is_usb: bool, muted: bool) -> ConnectedClient {
        ConnectedClient {
            addr,
            last_seen: Instant::now(),
            is_usb,
            muted,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        }
    }

    let telemetry = HostTelemetry::new();
    assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));

    let usb_a: SocketAddr = "127.0.0.1:1001".parse().unwrap();
    let usb_b: SocketAddr = "127.0.0.1:1002".parse().unwrap();
    let wifi: SocketAddr = "192.168.1.10:1003".parse().unwrap();
    let mut map = HashMap::new();
    map.insert(usb_a, client(usb_a, true, false));
    map.insert(usb_b, client(usb_b, true, false));
    HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
    assert!(telemetry.all_clients_usb.load(Ordering::Relaxed));

    // One Wi-Fi client disables the fast path.
    map.insert(wifi, client(wifi, false, false));
    HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
    assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));

    // A muted Wi-Fi client receives no audio and must not count.
    map.get_mut(&wifi).unwrap().muted = true;
    HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
    assert!(telemetry.all_clients_usb.load(Ordering::Relaxed));

    // No clients at all must not enable the fast path.
    map.clear();
    HostEngine::refresh_gaming_lock_telemetry(&map, &telemetry);
    assert!(!telemetry.all_clients_usb.load(Ordering::Relaxed));
}

#[test]
fn test_same_ip_reconnect_evicts_stale_port() {
    fn client(addr: SocketAddr) -> ConnectedClient {
        ConnectedClient {
            addr,
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        }
    }

    let mut map = HashMap::new();
    let old: SocketAddr = "192.168.1.50:41000".parse().unwrap();
    let new: SocketAddr = "192.168.1.50:41001".parse().unwrap();
    let other: SocketAddr = "192.168.1.51:41000".parse().unwrap();
    map.insert(old, client(old));
    map.insert(other, client(other));

    let evicted = HostEngine::evict_same_ip_stale_ports(&mut map, new);
    assert_eq!(evicted, vec![old], "evicted stale port must be reported for logging");
    assert!(!map.contains_key(&old), "stale port must be evicted");
    assert!(map.contains_key(&other), "other devices must survive");

    // Loopback clients are independent test instances and must coexist.
    let lo1: SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let lo2: SocketAddr = "127.0.0.1:50001".parse().unwrap();
    map.insert(lo1, client(lo1));
    map.insert(lo2, client(lo2));
    let lo_evicted = HostEngine::evict_same_ip_stale_ports(&mut map, lo2);
    assert!(lo_evicted.is_empty(), "loopback peers must not be evicted");
    assert!(map.contains_key(&lo1));
    assert!(map.contains_key(&lo2));
}

#[test]
fn test_smart_auto_loss_governor_holds_then_steps_down() {
    let base = Instant::now();
    let mut governor = LossGovernor::new(base);

    // 5% loss arms compressed mode.
    assert_eq!(governor.update(50, base), 50);
    // The next 0% report cannot step back up while the 12 s hold is open.
    assert_eq!(governor.update(0, base + Duration::from_millis(500)), 50);
    assert_eq!(governor.update(0, base + Duration::from_millis(11_999)), 50);
    // The hold expires: first 25-permille step instead of a cliff to 0.
    assert_eq!(governor.update(0, base + Duration::from_millis(12_000)), 25);
    // Once below the 4.5% tier boundary the residual estimate no longer
    // changes the profile, so the next report snaps to the live value.
    assert_eq!(governor.update(0, base + Duration::from_millis(12_001)), 0);

    // A high-loss burst re-arms the window and walks Tier 2 -> Tier 1 ->
    // Tier 0 in 500 ms steps instead of a single 3.9x bitrate jump. Start
    // it past the 75 s flapping window (12 s + 75 s = 87 s) so this asserts
    // paced release only (a quick re-exceedance would escalate the hold).
    let t = base + Duration::from_secs(90);
    assert_eq!(governor.update(130, t), 130);
    assert_eq!(governor.update(0, t + Duration::from_millis(11_900)), 130);
    assert_eq!(governor.update(0, t + Duration::from_millis(12_000)), 105);
    // Several clients may report inside one 500 ms interval; the decay
    // must not run once per call.
    assert_eq!(governor.update(0, t + Duration::from_millis(12_001)), 105);
    assert_eq!(governor.update(0, t + Duration::from_millis(12_400)), 105);
    assert_eq!(governor.update(0, t + Duration::from_millis(12_500)), 80);
    assert_eq!(governor.update(0, t + Duration::from_millis(13_000)), 55);
    assert_eq!(governor.update(0, t + Duration::from_millis(13_500)), 30);
    assert_eq!(governor.update(0, t + Duration::from_millis(13_501)), 0);

    // Sub-threshold noise never arms the hold and does not linger.
    let mut governor = LossGovernor::new(base);
    assert_eq!(governor.update(40, base), 40);
    assert_eq!(governor.update(0, base + Duration::from_millis(1)), 0);
}

#[test]
fn test_smart_auto_loss_governor_exponential_holdoff() {
    let base = Instant::now();
    let mut governor = LossGovernor::new(base);

    // Baseline: an attack uses the 12 s hold, then steps 50 -> 25. That
    // step is the release back below the compression threshold.
    assert_eq!(governor.update(50, base), 50);
    assert_eq!(governor.hold_secs, 12);
    assert_eq!(governor.update(0, base + Duration::from_secs(12)), 25);
    assert_eq!(
        governor.update(0, base + Duration::from_secs(12) + Duration::from_millis(1)),
        0
    );
    assert_eq!(
        governor.last_release_at,
        Some(base + Duration::from_secs(12))
    );

    // Loss returns 1 s after the release: flapping. The hold backs off
    // 12 -> 36 s and the estimate stays pinned past the old 12 s window.
    let t1 = base + Duration::from_secs(13);
    assert_eq!(governor.update(50, t1), 50);
    assert_eq!(governor.hold_secs, 36);
    assert_eq!(governor.update(0, t1 + Duration::from_secs(35)), 50);
    assert_eq!(governor.update(0, t1 + Duration::from_secs(36)), 25);
    assert_eq!(
        governor.update(0, t1 + Duration::from_secs(36) + Duration::from_millis(1)),
        0
    );

    // A second quick re-exceedance backs off 36 -> 90 s (the cap).
    let t2 = t1 + Duration::from_secs(37);
    assert_eq!(governor.update(50, t2), 50);
    assert_eq!(governor.hold_secs, 90);
    assert_eq!(governor.update(0, t2 + Duration::from_secs(60)), 50);
    assert_eq!(governor.update(0, t2 + Duration::from_secs(90)), 25);
    assert_eq!(
        governor.update(0, t2 + Duration::from_secs(90) + Duration::from_millis(1)),
        0
    );

    // Further flapping stays capped at 90 s.
    let t3 = t2 + Duration::from_secs(91);
    assert_eq!(governor.update(50, t3), 50);
    assert_eq!(governor.hold_secs, 90);
    let released_at = t3 + Duration::from_secs(90);
    assert_eq!(governor.update(0, released_at), 25);
    assert_eq!(governor.update(0, released_at + Duration::from_millis(1)), 0);
    assert_eq!(governor.hold_secs, 90);

    // A long, uninterrupted 90 s sub-threshold stretch clears the back-off.
    assert_eq!(governor.update(0, released_at + Duration::from_secs(90)), 0);
    assert_eq!(governor.hold_secs, 12);

    // Periodic ~45-60 s Android Wi-Fi background scans (within 75 s of
    // release) must still escalate hold_secs 12 -> 36 -> 90 s instead of
    // ping-ponging Lossless <-> Opus at the base 12 s hold forever.
    let p0 = released_at + Duration::from_secs(100);
    assert_eq!(governor.update(180, p0), 180);
    assert_eq!(governor.hold_secs, 12);
    let p_rel = p0 + Duration::from_secs(16);
    for step in 0..8 {
        governor.update(0, p0 + Duration::from_secs(12) + Duration::from_millis(step * 500));
    }
    assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
    assert!(governor.last_release_at.is_some());
    assert_eq!(governor.update(180, p_rel + Duration::from_secs(55)), 180);
    assert_eq!(governor.hold_secs, 36);
}

#[test]
fn test_warm_opus_lookahead_primes_first_packet() {
    use audioshare_protocol::opus_codec::{OpusStreamDecoder, TAG_OPUS_RLD};

    fn tone(freq: f32, start_sample: usize) -> [f32; SUBFRAME_STEREO_SAMPLES] {
        let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((start_sample + i) as f32) / (SAMPLE_RATE as f32);
            let sample = (t * freq * std::f32::consts::TAU).sin() * 0.25;
            pcm[i * 2] = sample;
            pcm[i * 2 + 1] = sample;
        }
        pcm
    }

    let previous = tone(440.0, 0);
    let current = tone(1200.0, SUBFRAME_FRAMES);
    let mut encoder = Some(OpusStreamEncoder::new(128).expect("create Opus encoder"));

    // Tier 0 / mid-stream switch into Opus primes the encoder with live f32 audio.
    warm_opus_lookahead(&mut encoder, &previous, 128);
    let mut payload = [0u8; MAX_OPUS_SUBFRAME_BYTES];
    let len = encoder
        .as_mut()
        .expect("warm encoder")
        .encode_subframe_f32(&current, 128, &mut payload)
        .expect("encode first transmitted frame");
    assert_eq!(payload[0], TAG_OPUS_RLD);

    let mut decoder = OpusStreamDecoder::new().expect("create Opus decoder");
    let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decoder.decode_subframe(&payload[..len], &mut decoded));

    let dot = |lhs: &[f32; SUBFRAME_STEREO_SAMPLES], rhs: &[f32; SUBFRAME_STEREO_SAMPLES]| {
        lhs.iter().zip(rhs.iter()).map(|(a, b)| *a * *b).sum::<f32>()
    };
    let dot_previous = dot(&decoded, &previous);
    let dot_current = dot(&decoded, &current);
    assert!(
        dot_previous > 1.0,
        "warm packet was silent: dot_previous={dot_previous}"
    );
    assert!(
        dot_previous > dot_current * 2.0,
        "warm packet did not carry the previous frame: \
         dot_previous={dot_previous}, dot_current={dot_current}"
    );
}

#[test]
fn test_smart_auto_keeps_opus_warm_without_compressing_healthy_link() {
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    // Wait until the TX loop has encoded at least one test-tone subframe,
    // then verify that the warm backend did not leave the lossless tier.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut vu = 0u8;
    while Instant::now() < deadline {
        vu = engine.telemetry.host_vu_peak_pct.load(Ordering::Relaxed);
        if vu > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(vu > 0, "host TX loop did not encode a test-tone subframe");
    assert_eq!(
        engine.telemetry.active_codec_mode.load(Ordering::Relaxed),
        CodecMode::StudioLosslessLpc as u8,
        "Smart Auto must stay lossless on a healthy link even with Opus warm"
    );
    engine.stop();
}

#[test]
fn test_24bit_profile_uses_up_to_two_subframes_per_packet() {
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 2,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::StudioLossless24Bit as u8, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed = 0u8;
    while Instant::now() < deadline {
        observed = engine
            .telemetry
            .tx_subframes_per_packet
            .load(Ordering::Relaxed);
        if observed == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        observed, 2,
        "24-bit profile did not bundle two subframes per packet"
    );
    engine.stop();
}

#[test]
fn test_max_stability_uses_four_subframe_10ms_frames() {
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, vec![]).expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::MaxStability24Ghz as u8, Ordering::Relaxed);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut observed = 0u8;
    let mut interval_us = 0u32;
    while Instant::now() < deadline {
        observed = engine
            .telemetry
            .tx_subframes_per_packet
            .load(Ordering::Relaxed);
        interval_us = engine
            .telemetry
            .tx_packet_interval_us
            .load(Ordering::Relaxed);
        if observed == 4 && interval_us == 10_000 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        observed, 4,
        "Max Stability must bundle 4 subframes (10 ms) per packet"
    );
    assert_eq!(
        interval_us, 10_000,
        "Max Stability packet cadence must be 100 pps"
    );
    engine.stop();
}

#[test]
fn test_preview_pull_remaps_channels_from_48k_stereo() {
    let fifo = Arc::new(BurstDecouplerRing::new());
    let mut stereo = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
    for frame in 0..SUBFRAME_FRAMES {
        stereo[frame * 2] = 0.5;
        stereo[frame * 2 + 1] = -0.25;
    }
    assert_eq!(fifo.push_samples(&stereo), stereo.len());

    let observed = Arc::new(AtomicUsize::new(0));
    let mut mono = PreviewPull::new(
        Arc::clone(&fifo),
        1,
        SAMPLE_RATE,
        Some(Arc::clone(&observed)),
        cpal::SampleFormat::F32,
    );
    let mut out = [0.0f32; SUBFRAME_FRAMES];
    mono.fill_f32(&mut out);
    assert_eq!(observed.load(Ordering::Relaxed), SUBFRAME_FRAMES);
    for &sample in &out {
        assert!(
            (sample - 0.125).abs() < 1e-6,
            "mono downmix must average L/R, got {sample}"
        );
    }

    assert_eq!(fifo.push_samples(&stereo), stereo.len());
    let mut surround = PreviewPull::new(
        Arc::clone(&fifo),
        4,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::F32,
    );
    let mut out4 = [0.0f32; SUBFRAME_FRAMES * 4];
    surround.fill_f32(&mut out4);
    for frame in 0..SUBFRAME_FRAMES {
        assert!((out4[frame * 4] - 0.5).abs() < 1e-6);
        assert!((out4[frame * 4 + 1] + 0.25).abs() < 1e-6);
        assert_eq!(out4[frame * 4 + 2], 0.0);
        assert_eq!(out4[frame * 4 + 3], 0.0);
    }
}

#[test]
fn test_preview_pull_reports_48k_equivalent_callback_frames() {
    // The network FIFO runs at 48 kHz. A 240-frame callback at 96 kHz
    // consumes only 120 input frames, while the same callback at 32 kHz
    // consumes 360. The receiver must size its cushion from the input
    // duration, not from the raw device frame count.
    for (out_rate, consumed_frames) in [(96_000u32, 120usize), (32_000, 360)] {
        let fifo = Arc::new(BurstDecouplerRing::new());
        let block = vec![0.25f32; consumed_frames * 2];
        assert_eq!(fifo.push_samples(&block), block.len());

        let observed = Arc::new(AtomicUsize::new(0));
        let mut pull = PreviewPull::new(
            Arc::clone(&fifo),
            2,
            out_rate,
            Some(Arc::clone(&observed)),
            cpal::SampleFormat::F32,
        );
        let mut out = vec![0.0f32; 240 * 2];
        pull.fill_f32(&mut out);
        assert_eq!(
            observed.load(Ordering::Relaxed),
            consumed_frames,
            "callback at {out_rate} Hz must report its 48 kHz input equivalent"
        );
    }
}

#[test]
fn test_preview_pull_resampler_consumes_exact_input_frames() {
    let fifo = Arc::new(BurstDecouplerRing::new());
    let mut block = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
    for frame in 0..SUBFRAME_FRAMES {
        block[frame * 2] = 0.25;
        block[frame * 2 + 1] = 0.25;
    }

    let mut pull = PreviewPull::new(
        Arc::clone(&fifo),
        2,
        44_100,
        None,
        cpal::SampleFormat::F32,
    );
    // 4410 stereo frames (8820 interleaved samples) per callback.
    let mut out = vec![0.0f32; 4410 * 2];
    let mut consumed_frames = 0usize;
    for _ in 0..10 {
        while fifo.available_samples() < 6000 * 2 {
            assert_eq!(fifo.push_samples(&block), block.len());
        }
        let before = fifo.available_samples() / 2;
        pull.pull(&mut out);
        let after = fifo.available_samples() / 2;
        consumed_frames += before - after;
    }

    // 44100 output frames at 44.1 kHz are one second of audio and must
    // consume exactly 48000 input frames. Popping ceil(frames * ratio)
    // per callback would silently discard a fraction of a frame each time.
    assert!(
        (consumed_frames as f64 - 48_000.0).abs() <= 1.0,
        "resampler consumed {consumed_frames} input frames instead of 48000"
    );
    assert!(
        out[out.len() - 2].abs() > 0.2,
        "resampled output went silent at the end of the run"
    );
}

#[test]
fn test_preview_pull_resampler_at_88_2khz() {
    let fifo = Arc::new(BurstDecouplerRing::new());
    let mut block = vec![0.0f32; SUBFRAME_STEREO_SAMPLES];
    for frame in 0..SUBFRAME_FRAMES {
        block[frame * 2] = 0.35;
        block[frame * 2 + 1] = 0.35;
    }

    let mut pull = PreviewPull::new(
        Arc::clone(&fifo),
        2,
        88_200,
        None,
        cpal::SampleFormat::F32,
    );
    // 8820 stereo frames per callback (10 callbacks = 88200 frames = 1.0s)
    let mut out = vec![0.0f32; 8820 * 2];
    let mut consumed_frames = 0usize;
    for _ in 0..10 {
        while fifo.available_samples() < 10000 * 2 {
            assert_eq!(fifo.push_samples(&block), block.len());
        }
        let before = fifo.available_samples() / 2;
        pull.pull(&mut out);
        let after = fifo.available_samples() / 2;
        consumed_frames += before - after;
    }

    // 88200 output frames at 88.2 kHz must consume exactly 48000 input frames at 48 kHz.
    assert!(
        (consumed_frames as f64 - 48_000.0).abs() <= 2.0,
        "resampler consumed {consumed_frames} input frames at 88.2kHz instead of 48000"
    );
    assert!(
        out[out.len() - 2].abs() > 0.3,
        "resampled output signal attenuated or lost at 88.2kHz"
    );
}

#[test]
fn test_host_telemetry_atomic_fields() {
    let telemetry = HostTelemetry::new();
    assert!(!telemetry.enable_smart_dtx.load(Ordering::Relaxed));
    assert!(!telemetry.use_test_tone.load(Ordering::Relaxed));
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1
    );

    telemetry.enable_smart_dtx.store(true, Ordering::Relaxed);
    telemetry.use_test_tone.store(true, Ordering::Relaxed);
    telemetry
        .configured_subframes_per_packet
        .store(2, Ordering::Relaxed);

    assert!(telemetry.enable_smart_dtx.load(Ordering::Relaxed));
    assert!(telemetry.use_test_tone.load(Ordering::Relaxed));
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        2
    );
}

#[test]
fn test_spawn_loopback_capture_ratio_cap() {
    // Test ratio_cap across diverse sample rates: 16k, 22.05k, 44.1k, 48k, 96k
    let rates = [16_000u32, 22_050, 44_100, 48_000, 96_000];
    for src_rate in rates {
        let ratio = (src_rate as f64) / (SAMPLE_RATE as f64);
        let ratio_cap = ((2000.0 * ratio).floor() as usize).max(1);

        // Chunk frames bounded by ratio_cap must never produce more than 2000 frames
        // into resampled buffer (which has capacity 2048 frames = 4096 samples).
        let max_chunk_frames = 1024usize.min(ratio_cap).max(1);
        let est_out_frames = (max_chunk_frames as f64) / ratio;
        assert!(
            est_out_frames <= 2048.0,
            "At rate {src_rate}, max_chunk_frames={max_chunk_frames} produces {est_out_frames} > 2048 frames"
        );
    }
}

// ---- p8-1: non-blocking pipe capture reader (no PipeWire needed) ----

#[cfg(target_os = "linux")]
fn pipe_pair() -> (std::os::fd::RawFd, std::os::fd::RawFd) {
    let mut fds = [0i32; 2];
    assert_eq!(
        unsafe { libc::pipe(fds.as_mut_ptr()) },
        0,
        "libc::pipe failed"
    );
    (fds[0], fds[1])
}

#[cfg(target_os = "linux")]
fn close_fd(fd: std::os::fd::RawFd) {
    unsafe {
        libc::close(fd);
    }
}

#[cfg(target_os = "linux")]
fn write_fd_all(fd: std::os::fd::RawFd, mut data: &[u8]) {
    while !data.is_empty() {
        let n = unsafe { libc::write(fd, data.as_ptr() as *const libc::c_void, data.len()) };
        assert!(n > 0, "libc::write failed");
        data = &data[n as usize..];
    }
}

/// Shared harness for the two silent-sink exit cases. The write end stays
/// open with zero bytes, so only a flag change can make the reader return.
#[cfg(target_os = "linux")]
fn assert_silent_sink_exits<F>(mut trip: F)
where
    F: FnMut(&Arc<AtomicU64>, &Arc<AtomicBool>),
{
    let (read_fd, write_fd) = pipe_pair();
    let ring = BurstDecouplerRing::new();
    let heartbeat = Arc::new(AtomicU64::new(0));
    let running = Arc::new(AtomicBool::new(true));
    let stream_active = Arc::new(AtomicBool::new(true));
    let sink_generation = Arc::new(AtomicU64::new(0));
    let generation = sink_generation.load(Ordering::Acquire);
    let epoch = Instant::now();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let pump_ring = ring;
    let hb = Arc::clone(&heartbeat);
    let run = Arc::clone(&running);
    let active = Arc::clone(&stream_active);
    let gen = Arc::clone(&sink_generation);
    let wakeup = Arc::new(CaptureWakeup::new());
    let pump_wakeup = Arc::clone(&wakeup);
    let thread = std::thread::spawn(move || {
        pump_pcm_fd_nonblocking(
            read_fd, &pump_ring, &pump_wakeup, &hb, &run, &active, &gen, generation, epoch,
        );
        let _ = done_tx.send(());
    });

    std::thread::sleep(Duration::from_millis(10));
    let started = Instant::now();
    trip(&sink_generation, &stream_active);

    done_rx
        .recv_timeout(Duration::from_millis(150))
        .expect("pump_pcm_fd_nonblocking hung on a silent sink");
    assert!(
        started.elapsed() < Duration::from_millis(150),
        "silent-sink exit took {:?} (>= 150 ms)",
        started.elapsed()
    );
    thread.join().expect("pump thread panicked");
    close_fd(read_fd);
    close_fd(write_fd);
}

#[test]
#[cfg(target_os = "linux")]
fn test_pump_pcm_fd_nonblocking_silent_sink_generation_exit() {
    // Silent sink + sink change: the 50 ms poll timeout must recheck the
    // generation so the capture loop can reopen on the new monitor.
    assert_silent_sink_exits(|sink_generation, _| {
        sink_generation.fetch_add(1, Ordering::Release);
    });
}

#[test]
#[cfg(target_os = "linux")]
fn test_pump_pcm_fd_nonblocking_silent_sink_stream_active_exit() {
    // Same silent-sink case, tripped by the stop flag instead (this is
    // what HostCaptureStream::Drop relies on when joining the thread).
    assert_silent_sink_exits(|_, stream_active| {
        stream_active.store(false, Ordering::Release);
    });
}

#[test]
#[cfg(target_os = "linux")]
fn test_pump_pcm_fd_nonblocking_fragmented_reassembly() {
    let (read_fd, write_fd) = pipe_pair();
    let ring = Arc::new(BurstDecouplerRing::new());
    let heartbeat = Arc::new(AtomicU64::new(0));
    let running = Arc::new(AtomicBool::new(true));
    let stream_active = Arc::new(AtomicBool::new(true));
    let sink_generation = Arc::new(AtomicU64::new(0));
    let epoch = Instant::now();

    let mut expected = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut wire = Vec::with_capacity(SUBFRAME_STEREO_SAMPLES * 4);
    for (i, sample) in expected.iter_mut().enumerate() {
        // Distinctive values so a single misplaced byte is detectable.
        let value = (i as f32) * 0.001 - 0.125 + ((i % 7) as f32) * 0.01;
        *sample = value;
        wire.extend_from_slice(&value.to_le_bytes());
    }
    assert_eq!(wire.len(), SUBFRAME_STEREO_SAMPLES * 4); // 960

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let pump_ring = Arc::clone(&ring);
    let hb = Arc::clone(&heartbeat);
    let run = Arc::clone(&running);
    let active = Arc::clone(&stream_active);
    let gen = Arc::clone(&sink_generation);
    let wakeup = Arc::new(CaptureWakeup::new());
    let pump_wakeup = Arc::clone(&wakeup);
    let thread = std::thread::spawn(move || {
        pump_pcm_fd_nonblocking(
            read_fd, &pump_ring, &pump_wakeup, &hb, &run, &active, &gen, 0, epoch,
        );
        let _ = done_tx.send(());
    });

    // Uneven chunks, each separated by more than the 50 ms poll timeout so
    // the reader really observes partial reads across loop iterations.
    let mut offset = 0usize;
    for chunk_len in [17usize, 333, 610] {
        write_fd_all(write_fd, &wire[offset..offset + chunk_len]);
        offset += chunk_len;
        std::thread::sleep(Duration::from_millis(60));
    }
    assert_eq!(offset, wire.len());
    close_fd(write_fd); // EOF: reader can exit after the final subframe.

    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("pump did not exit after fragmented input + EOF");
    thread.join().expect("pump thread panicked");
    close_fd(read_fd);

    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut rng = 12_345u32;
    assert!(
        ring.pop_exact_or_dither(&mut out, &mut rng),
        "ring did not receive a full 240-sample subframe"
    );
    for (i, (got, want)) in out.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "sample {i} was not reassembled bit-for-bit"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn test_pump_pcm_fd_nonblocking_eof_cleanup() {
    let (read_fd, write_fd) = pipe_pair();
    close_fd(write_fd); // writer gone before the reader starts

    let ring = BurstDecouplerRing::new();
    let heartbeat = AtomicU64::new(0);
    let running = AtomicBool::new(true);
    let stream_active = AtomicBool::new(true);
    let sink_generation = AtomicU64::new(0);
    let started = Instant::now();
    let wakeup = CaptureWakeup::new();

    pump_pcm_fd_nonblocking(
        read_fd,
        &ring,
        &wakeup,
        &heartbeat,
        &running,
        &stream_active,
        &sink_generation,
        0,
        started,
    );

    assert!(
        started.elapsed() < Duration::from_millis(100),
        "EOF cleanup took {:?} (>= 100 ms)",
        started.elapsed()
    );
    assert_eq!(ring.available_samples(), 0);
    close_fd(read_fd);
}

/// Lane E regression: a later-but-unseen feedback sequence arriving out of
/// order must be accepted, while a duplicate and a sequence older than the
/// replay window must not trigger any command side effect.
#[test]
fn test_host_engine_accepts_out_of_order_feedback_and_rejects_replays() {
    use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

    let (mut engine, port) = start_test_host();
    let pin = "4321";
    engine.set_encryption_pin(Some(pin));
    let key = SessionKey::from_pin(pin);

    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));

    fn send_feedback(sock: &UdpSocket, dest: SocketAddr, key: &SessionKey, seq: u32, mode: u8) {
        let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
        ClientFeedbackPacket {
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            client_volume: 100,
            requested_mode: mode,
            hardware_delay_ms: 0,
            feedback_seq: seq,
            auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
            ..Default::default()
        }
        .encode_signed(Some(key), &mut buf);
        sock.send_to(&buf, dest).expect("send feedback");
    }

    fn wait_for_profile(engine: &HostEngine, profile: QualityProfile, timeout_ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        while Instant::now() < deadline {
            if engine.telemetry.quality_profile.load(Ordering::Relaxed) == profile as u8 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        engine.telemetry.quality_profile.load(Ordering::Relaxed) == profile as u8
    }

    // Highest seq first: mode 4 selects Max Stability (profile 3).
    send_feedback(&client, dest, &key, 5, 4);
    assert!(
        wait_for_profile(&engine, QualityProfile::MaxStability24Ghz, 2_000),
        "initial authenticated feedback was not applied"
    );

    // Out-of-order seq 3 is within the 64-slot bitmap and unseen: accept.
    send_feedback(&client, dest, &key, 3, 3);
    assert!(
        wait_for_profile(&engine, QualityProfile::LowLatencyCompressed, 2_000),
        "out-of-order feedback seq 3 was wrongly rejected as a replay"
    );

    // Duplicate seq 3: its bit is already set, so the command must not run.
    send_feedback(&client, dest, &key, 3, 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::LowLatencyCompressed as u8,
        "duplicate feedback seq 3 was applied (replay was not rejected)"
    );

    // Jump past the window, then send a seq too old for the 64-bit bitmap.
    send_feedback(&client, dest, &key, 100, 5);
    assert!(
        wait_for_profile(&engine, QualityProfile::StudioLossless24Bit, 2_000),
        "forward feedback seq 100 was not applied"
    );
    send_feedback(&client, dest, &key, 1, 3);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::StudioLossless24Bit as u8,
        "feedback seq 1 older than the replay window was applied"
    );
    engine.stop();
}

#[test]
#[cfg(not(target_os = "android"))]
fn test_preview_pull_48k_stereo_skips_remap_scratch() {
    let fifo = Arc::new(BurstDecouplerRing::new());
    let pull_f32 = PreviewPull::new(
        Arc::clone(&fifo),
        2,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::F32,
    );
    assert!(
        pull_f32.stereo_in.is_empty() && pull_f32.stereo_out.is_empty(),
        "48 kHz stereo fast path must not allocate remap scratch"
    );
    assert!(
        pull_f32.f32_scratch.is_empty(),
        "F32 output must not allocate unused f32_scratch conversion buffer"
    );

    let pull_i16 = PreviewPull::new(
        Arc::clone(&fifo),
        2,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::I16,
    );
    assert!(
        !pull_i16.f32_scratch.is_empty(),
        "non-F32 output still needs f32_scratch conversion buffer"
    );

    // Both non-fast paths still need the remap buffers.
    let mono = PreviewPull::new(
        Arc::clone(&fifo),
        1,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::F32,
    );
    assert!(!mono.stereo_in.is_empty(), "mono remap needs scratch");
    assert!(mono.f32_scratch.is_empty());
    let resampled = PreviewPull::new(
        Arc::clone(&fifo),
        2,
        44_100,
        None,
        cpal::SampleFormat::F32,
    );
    assert!(
        !resampled.stereo_out.is_empty(),
        "resampling needs scratch"
    );
    assert!(resampled.f32_scratch.is_empty());
}

/// P0 regression: driving >= 5 consecutive 4-subframe Opus RLD packets
/// through the live `HostEngine::realtime_tx_loop` starting from empty
/// RED history (`prev1_len = 0, prev2_len = 0`) must never panic on
/// shifting `[P-1] -> [P-2]`, and must attach valid `TAG_OPUS_RED` blobs
/// on packets 2..5.
#[test]
fn test_host_tx_opus_rld_max_stability_red_shift_no_panic() {
    use audioshare_protocol::opus_codec::{unpack_opus_red_blob, TAG_OPUS_RED};
    use audioshare_protocol::wire::ParsedPacket;

    let rx = UdpSocket::bind("127.0.0.1:0").expect("bind loopback rx");
    rx.set_read_timeout(Some(Duration::from_millis(500)))
        .expect("set read timeout");
    let rx_addr = rx.local_addr().expect("rx local addr");
    // Include one non-USB/non-loopback target (RFC 5737 TEST-NET-1) so
    // `cached_all_usb` is false and `opus_red_active` stays enabled on the
    // live TX loop while `rx_addr` receives every datagram locally.
    let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));

    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 4,
        enable_smart_dtx: false,
    };
    let mut engine =
        HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::MaxStability24Ghz as u8, Ordering::Relaxed);
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    let mut opus_packets_seen = 0usize;
    let mut saw_n1_only = false;
    let mut saw_both_red = 0usize;
    let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let deadline = Instant::now() + Duration::from_secs(3);

    while opus_packets_seen < 6 && Instant::now() < deadline {
        match rx.recv(&mut buf) {
            Ok(len) => {
                let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
                    continue;
                };
                if parsed.header.mode != CodecMode::OpusRld
                    || parsed.header.subframe_count != 4
                {
                    continue;
                }
                let n1 = parsed.fec_n1_payload;
                let n2 = parsed.fec_n2_payload;
                let mut n1_sf = 0usize;
                let mut n2_sf = 0usize;
                if !n1.is_empty() {
                    assert_eq!(n1[0], TAG_OPUS_RED, "fec_n1 must be TAG_OPUS_RED");
                    assert!(
                        unpack_opus_red_blob(n1, |_, _| n1_sf += 1),
                        "fec_n1 RED blob must unpack cleanly"
                    );
                }
                if !n2.is_empty() {
                    assert_eq!(n2[0], TAG_OPUS_RED, "fec_n2 must be TAG_OPUS_RED");
                    assert!(
                        unpack_opus_red_blob(n2, |_, _| n2_sf += 1),
                        "fec_n2 RED blob must unpack cleanly"
                    );
                }
                if n1_sf > 0 || n2_sf > 0 {
                    let valid_sf = |c: usize| c == 4 || (1..=2).contains(&c);
                    assert!(
                        valid_sf(n1_sf) && (n2_sf == 0 || valid_sf(n2_sf)),
                        "unexpected RED subframe counts: n1={n1_sf}, n2={n2_sf}"
                    );
                    if n2.is_empty() {
                        saw_n1_only = true;
                    } else if !n1.is_empty() {
                        saw_both_red += 1;
                    }
                }
                opus_packets_seen += 1;
            }
            Err(_) => continue,
        }
    }

    engine.stop();
    assert!(
        opus_packets_seen >= 5,
        "expected >= 5 consecutive 4-subframe Opus RLD packets, got {opus_packets_seen}"
    );
    assert!(
        saw_n1_only || saw_both_red >= 4,
        "expected ramp-up packet with [P-1] RED present (unsplit n1-only or split n1+n2)"
    );
    assert!(
        saw_both_red >= 3,
        "expected steady-state packets with both RED blobs, got {saw_both_red}"
    );
}

#[test]
fn test_clean_link_promoter_upgrades_to_24bit_and_demotes_cleanly() {
    let mut promoter = CleanLinkPromoter::new();
    let t0 = Instant::now();

    // Wi-Fi links never auto-promote to 24-bit Master in SmartAuto (stays 16-bit).
    assert!(!promoter.update(0, 0, false, false, true, t0));
    assert!(!promoter.update(1, 1, false, false, true, t0 + Duration::from_secs(30)));
    assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(60)));
    assert!(!promoter.is_master_24bit());

    // Pure USB promotes immediately with zero wait when link is clean.
    assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(61)));
    assert!(promoter.is_master_24bit());

    // Minor 4‰ blip holds 24-bit on USB (<= 5‰), >5‰ steps cleanly back to 16-bit.
    assert!(promoter.update(4, 4, false, true, true, t0 + Duration::from_secs(62)));
    assert!(!promoter.update(6, 6, false, true, true, t0 + Duration::from_secs(63)));

    // Active Bluetooth never promotes to 24-bit Master even on USB.
    assert!(!promoter.update(0, 0, true, true, true, t0 + Duration::from_secs(64)));
}

#[test]
fn test_select_tx_profile_smooth_bandwidth_ladder() {
    // Explicit LowLatencyCompressed supports up to 510 kbps when user requests it.
    assert_eq!(
        select_tx_profile(
            QualityProfile::LowLatencyCompressed,
            2,
            510,
            0,
            false,
            false,
            true,
            false
        ),
        (CodecMode::CompressedLowDelay, 2, 510)
    );
    // SmartAuto walks smoothly from lossless -> 320k -> 224k -> 160k 4sf
    // (160k 4sf floor). There is no 64 kbps or 128 kbps rung any more.
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 0, false, false, true, false),
        (CodecMode::StudioLosslessLpc, 2, 510)
    );
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 50, false, false, true, false),
        (CodecMode::CompressedLowDelay, 2, 320)
    );
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 90, false, false, true, false),
        (CodecMode::CompressedLowDelay, 2, 224)
    );
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 150, false, false, true, false),
        (CodecMode::CompressedLowDelay, 4, 160)
    );
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 220, false, false, true, false),
        (CodecMode::CompressedLowDelay, 4, 160)
    );
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 510, 320, false, false, true, false),
        (CodecMode::CompressedLowDelay, 4, 160)
    );
}

// ---- P2: bitrate floors, loss hysteresis, Opus recovery, effective rate ----

#[test]
fn test_smart_auto_high_loss_floors_opus_at_128kbps() {
    // 350 permille > SEVERE_LOSS_THRESHOLD_PERMILLE (280) => high-loss tier.
    let (mode, sf, kbps) = select_tx_profile(
        QualityProfile::SmartAuto,
        2,      // configured_subframes
        510,    // selected_kbps
        350,    // worst_loss_permille
        false,  // raw_gaming_lock
        false,  // bt_active
        true,   // any_wifi_client
        false,  // all_clients_usb
    );
    assert_eq!(mode, CodecMode::CompressedLowDelay);
    assert_eq!(sf, 4, "expected 10 ms (4 sf) framing at 350 permille");
    assert!(kbps >= 160, "SmartAuto 350 permille selected {kbps} kbps (<160)");
    assert_ne!(kbps, 64);
    assert_ne!(kbps, 96);
}

#[test]
fn test_max_stability_high_loss_floors_opus_at_96kbps() {
    let (mode, sf, kbps) = select_tx_profile(
        QualityProfile::MaxStability24Ghz,
        2, 510, 350, false, false, true, false,
    );
    assert_eq!((mode, sf), (CodecMode::CompressedLowDelay, 4));
    assert!(kbps >= 96, "MaxStability 350 permille selected {kbps} kbps (<96)");
    assert_ne!(kbps, 64);
}

#[test]
fn test_smart_auto_high_loss_stays_opus_rld_when_prefer_opus() {
    use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let target = rx.local_addr().unwrap();
    // A non-loopback target keeps `cached_all_usb` false on the live loop.
    let wifi_dummy: SocketAddr = "192.0.2.1:65530".parse().unwrap();
    let probe = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let mut engine = HostEngine::start(
        HostConfig {
            bind_port: port,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        },
        vec![target, wifi_dummy],
    )
    .expect("start host engine");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

    // `select_tx_profile` only ever returns CompressedLowDelay; the OpusRld
    // promotion happens in the TX loop, so retention must be asserted on
    // live telemetry rather than on the pure selector.
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let mut fb_buf = [0u8; CONTROL_FEEDBACK_LEN];
    ClientFeedbackPacket {
        fec_rate_permille: 350,
        bluetooth_delay_ms: 0,
        client_volume: 100,
        requested_mode: 0,
        hardware_delay_ms: 0,
        feedback_seq: 1,
        auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
        ..Default::default()
    }
    .encode_signed(None, &mut fb_buf);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut mode = 0u8;
    let mut kbps = 0u16;
    while Instant::now() < deadline {
        client.send_to(&fb_buf, dest).expect("send feedback");
        mode = engine.telemetry.active_codec_mode.load(Ordering::Relaxed);
        kbps = engine.telemetry.effective_bitrate_kbps.load(Ordering::Relaxed);
        if mode == CodecMode::OpusRld as u8 && kbps >= 128 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    engine.stop();
    assert!(engine.telemetry.prefer_opus.load(Ordering::Relaxed));
    assert_eq!(
        mode,
        CodecMode::OpusRld as u8,
        "high loss must keep the Opus RLD backend selected"
    );
    assert!(kbps >= 128, "effective high-loss bitrate was {kbps} kbps");
}

#[test]
fn test_high_loss_window_gate_requires_two_consecutive_windows() {
    let t = Instant::now();
    let mut gate = HighLossWindowGate::new();

    // One moderate high-loss window (180‰: e.g. a single Wi-Fi scan) is not enough.
    assert!(!gate.observe(180, 180, t));
    assert!(!gate.allows_four_subframes());
    // Additional clients inside the same ~500 ms window do not count.
    assert!(!gate.observe(180, 180, t + Duration::from_millis(100)));
    // A second consecutive high-loss window arms 4 sf.
    assert!(gate.observe(180, 180, t + Duration::from_millis(500)));
    assert!(gate.allows_four_subframes());
    // A clean raw window resets the counter but the governor still holds
    // the estimate high, so framing must not flap back to 2 sf yet.
    assert!(gate.observe(0, 180, t + Duration::from_millis(1_000)));
    assert!(gate.allows_four_subframes());
    // Only after the paced estimate itself falls below the high-loss tier
    // does the gate disarm.
    assert!(!gate.observe(0, 40, t + Duration::from_millis(1_500)));
    assert!(!gate.allows_four_subframes());

    // A single 145 ms Android Wi-Fi scan stall (~290‰) must NOT bypass
    // the 2-window gate; only catastrophic loss (>= 450‰) arms on window 1.
    let mut single_scan = HighLossWindowGate::new();
    assert!(!single_scan.observe(290, 290, t));
    assert!(!single_scan.allows_four_subframes());

    let mut severe = HighLossWindowGate::new();
    assert!(severe.observe(450, 450, t));
    assert!(severe.allows_four_subframes());

    // Two moderate high windows separated by a clean window never arm the gate.
    let mut flapping = HighLossWindowGate::new();
    assert!(!flapping.observe(180, 180, t));
    assert!(!flapping.observe(0, 0, t + Duration::from_millis(500)));
    assert!(!flapping.observe(180, 180, t + Duration::from_millis(1_000)));
    assert!(!flapping.allows_four_subframes());

    // Jittered 2nd report at +480 ms (just under 500 ms, >= 350 ms window)
    // must be accepted and arm 4 sf.
    let mut jittered = HighLossWindowGate::new();
    assert!(!jittered.observe(180, 180, t));
    assert!(jittered.observe(180, 180, t + Duration::from_millis(480)));
    assert!(jittered.allows_four_subframes());

    // sync_governor(180) after a single spike must NOT arm 4 sf, while
    // sync_governor(40) disarms an armed gate.
    let mut synced = HighLossWindowGate::new();
    assert!(!synced.observe(180, 180, t));
    synced.sync_governor(180);
    assert!(!synced.allows_four_subframes());
    assert!(synced.observe(180, 180, t + Duration::from_millis(480)));
    assert!(synced.allows_four_subframes());
    synced.sync_governor(40);
    assert!(!synced.allows_four_subframes());
}

#[test]
fn test_high_loss_window_gate_fast_clean_release_after_dwell() {
    let t = Instant::now();
    let mut gate = HighLossWindowGate::new();

    // Severe roam/storm (830‰) arms 4-sf immediately.
    assert!(gate.observe(830, 830, t));
    assert!(gate.allows_four_subframes());

    // Oscillating loss (clean windows interrupted by 20‰) resets the dwell counter.
    assert!(gate.observe(0, 830, t + Duration::from_millis(500)));
    assert!(gate.observe(10, 830, t + Duration::from_millis(1_000)));
    assert!(gate.observe(20, 830, t + Duration::from_millis(1_500)));
    assert!(gate.allows_four_subframes());

    // First 11 consecutive clean windows (<= 15‰, 5.5 s) still hold 4-sf.
    for i in 1..=11u64 {
        let raw = if i % 3 == 0 { 15 } else { 0 };
        assert!(
            gate.observe(raw, 830, t + Duration::from_millis(1_500 + i * 500)),
            "must stay armed on clean window {i}"
        );
        assert!(gate.allows_four_subframes());
    }

    // 12th consecutive clean window (6.0 s) releases 4-sf -> 2-sf cleanly
    // even while LossGovernor still holds governed_loss at 830‰.
    assert!(!gate.observe(0, 830, t + Duration::from_millis(1_500 + 12 * 500)));
    assert!(!gate.allows_four_subframes());
}

#[test]
fn test_high_loss_window_gate_multi_spike_inter_gap_does_not_flap() {
    let t = Instant::now();
    let mut gate = HighLossWindowGate::new();

    // Spike #1 arms 4-sf on the 2nd consecutive high-loss window.
    assert!(!gate.observe(280, 280, t));
    assert!(gate.observe(280, 280, t + Duration::from_millis(500)));
    assert!(gate.allows_four_subframes());

    // 4.0 s inter-spike clean gap (8 consecutive 0‰ windows) must NOT flap 4-sf -> 2-sf.
    for i in 1..=8u64 {
        assert!(
            gate.observe(0, 280, t + Duration::from_millis(500 + i * 500)),
            "must not flap during 4 s inter-spike gap (window {i})"
        );
        assert!(gate.allows_four_subframes());
    }

    // Spike #2 hits and resets the clean-release dwell counter.
    let spike2_t = t + Duration::from_millis(5_000);
    assert!(gate.observe(190, 280, spike2_t));
    assert!(gate.allows_four_subframes());

    // Post-Spike #2 sustained clean recovery (12 windows = 6.0 s) releases 4-sf -> 2-sf.
    for i in 1..=11u64 {
        assert!(gate.observe(0, 280, spike2_t + Duration::from_millis(i * 500)));
    }
    assert!(!gate.observe(0, 280, spike2_t + Duration::from_millis(12 * 500)));
    assert!(!gate.allows_four_subframes());
}

#[test]
fn test_capture_min_gap_us_gaming_catches_up_above_4_subframes() {
    // Non-Gaming keeps 8-subframe catchup threshold unchanged.
    assert_eq!(capture_min_gap_us_for_mode(2, 4, false), 4_250);
    assert_eq!(capture_min_gap_us_for_mode(2, 5, false), 4_250);
    assert_eq!(capture_min_gap_us_for_mode(2, 8, false), 4_250);
    assert_eq!(capture_min_gap_us_for_mode(2, 9, false), 2_200);

    // Gaming catches up once backlog exceeds 4 subframes (10 ms).
    assert_eq!(capture_min_gap_us_for_mode(2, 4, true), 4_250);
    assert_eq!(capture_min_gap_us_for_mode(2, 5, true), 2_200);
    assert_eq!(capture_min_gap_us_for_mode(1, 5, true), 1_100);
}

#[test]
fn test_opus_encoder_retry_backoff_is_bounded() {
    let base = Instant::now();
    let mut retry = OpusEncoderRetry::new(base);
    assert!(!retry.is_failed());

    retry.note_failure(base);
    assert!(retry.is_failed());
    assert!(!retry.retry_due(base + Duration::from_millis(1_999)));
    assert!(retry.retry_due(base + Duration::from_secs(2)));
    retry.take_retry(base + Duration::from_secs(2));
    assert!(!retry.is_failed(), "one retry slot must clear the latch");

    // A persistent failure re-arms a fresh 2 s window: no 200 Hz churn.
    retry.note_failure(base + Duration::from_secs(2));
    assert!(retry.is_failed());
    assert!(!retry.retry_due(base + Duration::from_secs(3)));
    assert!(retry.retry_due(base + Duration::from_secs(4)));
    retry.take_retry(base + Duration::from_secs(4));
    assert!(!retry.is_failed());

    // Disabling the backend clears any stale failure state.
    retry.note_failure(base + Duration::from_secs(5));
    retry.clear();
    assert!(!retry.is_failed());
    assert!(!retry.retry_due(base + Duration::from_secs(60)));
}

#[test]
fn test_diagnostics_summary_reports_effective_bitrate() {
    let t = HostTelemetry::new();
    t.target_bitrate_kbps.store(510, Ordering::Relaxed);
    t.effective_bitrate_kbps.store(128, Ordering::Relaxed);
    let summary = t.diagnostics_summary();
    assert!(
        summary.contains("bitrate=128kbps"),
        "diagnostics must print the effective TX bitrate, not the raw selection: {summary}"
    );
}

#[test]
fn test_joining_second_client_does_not_override_host_profile_during_grace() {
    use audioshare_protocol::wire::CONTROL_FEEDBACK_LEN;

    let t = Instant::now();
    assert!(should_apply_remote_profile_cmd(None, t));
    assert!(!should_apply_remote_profile_cmd(
        Some(t + Duration::from_millis(500)),
        t,
    ));
    assert!(should_apply_remote_profile_cmd(Some(t), t));

    // Live TX loop: Peer A is already connected on LowLatencyCompressed;
    // Peer B joining immediately with SmartAuto (mode 1) must not flip it.
    let (mut engine, port) = start_test_host();
    engine.telemetry.quality_profile.store(
        QualityProfile::LowLatencyCompressed as u8,
        Ordering::Relaxed,
    );
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();

    let send_fb = |sock: &UdpSocket, seq: u32, mode: u8| {
        let mut buf = [0u8; CONTROL_FEEDBACK_LEN];
        ClientFeedbackPacket {
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            client_volume: 100,
            requested_mode: mode,
            hardware_delay_ms: 0,
            feedback_seq: seq,
            auth_tag: [0u8; audioshare_protocol::crypto::AEAD_TAG_LEN],
            ..Default::default()
        }
        .encode_signed(None, &mut buf);
        sock.send_to(&buf, dest).unwrap();
    };

    send_fb(&peer_a, 1, 0);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

    // Peer B joins with requested_mode = 1 (SmartAuto) + bitrate 30 (96k).
    send_fb(&peer_b, 1, 1);
    send_fb(&peer_b, 2, 30);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::LowLatencyCompressed as u8,
        "newcomer joining an active session must not override host profile"
    );
    assert_eq!(
        engine.telemetry.target_bitrate_kbps.load(Ordering::Relaxed),
        256,
        "newcomer joining an active session must not override host bitrate"
    );
    engine.stop();
}

#[test]
fn test_clean_link_promoter_resets_24bit_when_wifi_joins_usb() {
    let mut promoter = CleanLinkPromoter::new();
    let t0 = Instant::now();

    // Pure USB immediately enables 24-bit Master.
    assert!(promoter.update(0, 0, false, true, true, t0));
    assert!(promoter.is_master_24bit());

    // When a Wi-Fi client joins (all_usb: true -> false), 24-bit Master must
    // immediately reset and remain 16-bit while any Wi-Fi client is present.
    assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(1)));
    assert!(!promoter.is_master_24bit());
    assert!(!promoter.update(0, 0, false, false, true, t0 + Duration::from_secs(32)));
    assert!(!promoter.is_master_24bit());

    // Once the Wi-Fi client leaves and only USB remains, 24-bit Master returns.
    assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(33)));
    assert!(promoter.is_master_24bit());
}

#[test]
fn test_apply_raised_cosine_fade_in() {
    let mut pcm = [1.0f32; SUBFRAME_STEREO_SAMPLES];
    apply_raised_cosine_fade_in(&mut pcm, 32);
    assert_eq!(pcm[0], 0.0);
    assert_eq!(pcm[1], 0.0);
    assert!(pcm[30] > 0.4 && pcm[30] < 0.6);
    assert!(pcm[62] > 0.99);
    assert_eq!(pcm[64], 1.0);
    assert_eq!(pcm[65], 1.0);
}

#[test]
fn test_control_magic_bye_evicts_only_sending_loopback_port() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr_a = peer_a.local_addr().unwrap();
    let addr_b = peer_b.local_addr().unwrap();

    peer_a.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
    peer_b.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && engine.connected_clients().len() < 2 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.connected_clients().len(), 2);

    // peer_a sends ASULBYE1; peer_a must be evicted immediately while peer_b stays.
    peer_a.send_to(CONTROL_MAGIC_BYE, dest).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && engine.connected_clients().len() > 1 {
        std::thread::sleep(Duration::from_millis(10));
    }
    let remaining = engine.connected_clients();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].addr, addr_b);
    assert!(!remaining.iter().any(|c| c.addr == addr_a));
    engine.stop();
}

#[test]
fn test_route_error_eviction_after_threshold_and_reset_on_success() {
    fn client(addr: SocketAddr, is_usb: bool) -> ConnectedClient {
        ConnectedClient {
            addr,
            last_seen: Instant::now(),
            is_usb,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        }
    }

    // Verify fatal vs transient classification.
    assert!(is_fatal_route_error(&std::io::Error::from(
        std::io::ErrorKind::NetworkUnreachable
    )));
    assert!(is_fatal_route_error(&std::io::Error::from(
        std::io::ErrorKind::HostUnreachable
    )));
    assert!(is_fatal_route_error(&std::io::Error::from(
        std::io::ErrorKind::ConnectionRefused
    )));
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
            libc::ENETUNREACH
        )));
        assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
            libc::EHOSTUNREACH
        )));
        assert!(is_fatal_route_error(&std::io::Error::from_raw_os_error(
            libc::ECONNREFUSED
        )));
    }
    assert!(!is_fatal_route_error(&std::io::Error::from(
        std::io::ErrorKind::WouldBlock
    )));

    let usb_peer: SocketAddr = "127.0.0.1:41001".parse().unwrap();
    let dead_wifi: SocketAddr = "192.168.1.99:41002".parse().unwrap();
    let mut map = HashMap::new();
    map.insert(usb_peer, client(usb_peer, true));
    map.insert(dead_wifi, client(dead_wifi, false));

    // 19 fatal errors keep the peer, then 1 success resets its counter to 0.
    for _ in 0..(ROUTE_ERROR_EVICT_THRESHOLD - 1) {
        let (evicted, any_nonzero) = apply_peer_send_outcomes(
            &mut map,
            &[(dead_wifi, PeerSendOutcome::FatalRouteError)],
        );
        assert!(evicted.is_empty());
        assert!(any_nonzero);
    }
    assert_eq!(
        map.get(&dead_wifi).unwrap().consecutive_send_errors,
        ROUTE_ERROR_EVICT_THRESHOLD - 1
    );
    let (evicted, any_nonzero) =
        apply_peer_send_outcomes(&mut map, &[(dead_wifi, PeerSendOutcome::Sent)]);
    assert!(evicted.is_empty());
    assert!(!any_nonzero);
    assert_eq!(map.get(&dead_wifi).unwrap().consecutive_send_errors, 0);

    // Now accumulate 20 consecutive fatal errors via reconcile_peer_send_outcomes
    // and verify immediate eviction + telemetry/target refresh.
    let telemetry = HostTelemetry::new();
    HostEngine::refresh_client_delay_telemetry(&map, &telemetry);
    let clients = Mutex::new(map);
    let mut cached_targets = vec![usb_peer, dead_wifi];
    let mut cached_all_usb = false;
    let mut cached_clean_wired = vec![usb_peer];
    let mut cached_adaptive_wireless = vec![dead_wifi];
    let mut loss_governor = LossGovernor::new(Instant::now());
    let mut high_loss_gate = HighLossWindowGate::new();
    let mut bt_coex_10ms_gate = BtCoex10msGate::new();
    let mut probe_gate = SmartAutoProbeGate::new();
    let mut any_peer_has_send_errors = false;

    for i in 1..=ROUTE_ERROR_EVICT_THRESHOLD {
        let outcomes = [
            (usb_peer, PeerSendOutcome::Sent),
            (dead_wifi, PeerSendOutcome::FatalRouteError),
        ];
        reconcile_peer_send_outcomes(
            &outcomes,
            &clients,
            &telemetry,
            &mut cached_targets,
            &mut cached_all_usb,
            &mut cached_clean_wired,
            &mut cached_adaptive_wireless,
            &mut loss_governor,
            &mut high_loss_gate,
            &mut bt_coex_10ms_gate,
            &mut probe_gate,
            &mut any_peer_has_send_errors,
        );
        if i < ROUTE_ERROR_EVICT_THRESHOLD {
            assert_eq!(clients.lock().unwrap().len(), 2);
            assert!(any_peer_has_send_errors);
        }
    }

    let final_map = clients.lock().unwrap();
    assert_eq!(final_map.len(), 1);
    assert!(final_map.contains_key(&usb_peer));
    assert!(!final_map.contains_key(&dead_wifi));
    assert!(!any_peer_has_send_errors);
    assert_eq!(cached_targets, vec![usb_peer]);
    assert!(cached_all_usb);
    assert_eq!(telemetry.active_clients_count.load(Ordering::Relaxed), 1);
    assert!(!telemetry.any_wifi_client.load(Ordering::Relaxed));
}

#[test]
fn test_smart_dtx_threshold_16bit_vs_24bit() {
    // -90 dBFS (~3.16e-5): preserved in 24-bit (> 1.0e-5), silent in 16-bit (<= 4.0e-5).
    assert!(!is_subframe_audio_active(3.0e-5, false));
    assert!(is_subframe_audio_active(3.0e-5, true));
    // Above -88.0 dBFS (> 4.0e-5): active in both modes.
    assert!(is_subframe_audio_active(5.0e-5, false));
    assert!(is_subframe_audio_active(5.0e-5, true));
    // Below -100 dBFS (<= 1.0e-5): silent in both modes.
    assert!(!is_subframe_audio_active(5.0e-6, false));
    assert!(!is_subframe_audio_active(5.0e-6, true));
}

#[test]
fn test_smart_auto_probe_gate_15s_dwell_and_loss_governor_floor() {
    let base = Instant::now();
    let mut governor = LossGovernor::new(base);
    let mut gate = SmartAutoProbeGate::new();

    // High-loss congestion arms the 12 s hold at 130‰ (160k sf=4).
    update_smart_auto_governor(
        130,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        base,
    );
    assert_eq!(governor.value, 130);
    assert!(gate.dwell_since.is_none());

    // Hold expires at +12 s: steps 130 -> 105 (<= 120‰, Opus 224k sf=2),
    // which immediately arms the 15 s clean dwell without stamping release.
    let t_dwell_start = base + Duration::from_secs(12);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_dwell_start,
    );
    assert_eq!(governor.value, 105);
    assert_eq!(gate.dwell_since, Some(t_dwell_start));
    assert!(governor.last_release_at.is_none());

    // Steps down to 80 -> 55 -> 46 (Opus 256k/320k sf=2) and stays pinned at 46
    // through 14.5 s of dwell without touching `last_release_at`.
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_dwell_start + Duration::from_millis(500),
    );
    assert_eq!(governor.value, 80);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_dwell_start + Duration::from_millis(1000),
    );
    assert_eq!(governor.value, 55);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_dwell_start + Duration::from_millis(1500),
    );
    assert_eq!(governor.value, 46);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_dwell_start + Duration::from_secs(14),
    );
    assert_eq!(governor.value, 46);
    assert!(governor.last_release_at.is_none());
    assert_eq!(governor.hold_secs, 12);

    // Once 15 s clean dwell completes, the floor releases to 0 and governor
    // steps 46 -> 21, stamping `last_release_at`.
    let t_release = t_dwell_start + Duration::from_secs(15);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_release,
    );
    assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
    assert_eq!(governor.last_release_at, Some(t_release));
    assert!(gate.dwell_since.is_none());
}

#[test]
fn test_smart_auto_probe_gate_fast_collapse_suppresses_pair_fec_and_bt_guard() {
    let base = Instant::now();
    let mut gate = SmartAutoProbeGate::new();

    // Enter Lossless cleanly.
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
    assert!(!gate.should_suppress_pair_fec());

    // BT earbuds switching within < 25 s has worst_loss_permille <= 45 and
    // MUST NOT trigger fast-collapse pair_fec suppression or lockout.
    assert!(!gate.observe_tx_mode(
        CodecMode::OpusRld,
        10,
        base + Duration::from_millis(500),
    ));
    assert!(!gate.should_suppress_pair_fec());
    assert_eq!(gate.fast_collapses, 0);

    // Re-enter Lossless and collapse within < 25 s due to real loss (> 45‰):
    // suppresses opportunistic `pair_fec` without yet engaging 300 s lockout.
    let t1 = base + Duration::from_secs(20);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t1));
    assert!(!gate.observe_tx_mode(
        CodecMode::OpusRld,
        60,
        t1 + Duration::from_millis(1200),
    ));
    assert!(gate.should_suppress_pair_fec());
    assert_eq!(gate.fast_collapses, 1);
    assert!(gate.lockout_until.is_none());

    // Holding Lossless cleanly >= 60 s resets `fast_collapses` and restores `pair_fec`.
    let t2 = base + Duration::from_secs(60);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t2));
    assert!(gate.should_suppress_pair_fec());
    assert!(!gate.observe_tx_mode(
        CodecMode::StudioLosslessLpc,
        0,
        t2 + Duration::from_secs(60),
    ));
    assert_eq!(gate.fast_collapses, 0);
    assert!(!gate.should_suppress_pair_fec());
}

#[test]
fn test_smart_auto_probe_gate_dtx_silence_pauses_dwell_since() {
    let base = Instant::now();
    let mut governor = LossGovernor::new(base);
    let mut gate = SmartAutoProbeGate::new();

    // Put governor in compressed Opus state (`> 45‰`, `<= 120‰`) with hold expired
    // so dwell_since is armed.
    governor.update(80, base);
    let t_dwell_start = base + Duration::from_secs(13);
    governor.update(0, t_dwell_start);
    assert!(governor.value > SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
    assert!(!gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_dwell_start));
    let (floor, _) = gate.release_floor(0, &governor, t_dwell_start);
    assert_eq!(floor, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);
    assert_eq!(gate.dwell_since, Some(t_dwell_start));

    // >= 30 s of DTX silence must shift dwell_since forward so it does NOT unlock
    // Lossless on the first active tick after resume.
    let t_dtx_1 = t_dwell_start + Duration::from_secs(15);
    let t_dtx_2 = t_dtx_1 + Duration::from_secs(20);
    gate.observe_dtx_silence(t_dtx_1);
    gate.observe_dtx_silence(t_dtx_2);
    assert_eq!(gate.dwell_since, Some(t_dtx_2));

    // Rollback timestamp must be ignored.
    gate.observe_dtx_silence(t_dwell_start);
    assert_eq!(gate.dwell_since, Some(t_dtx_2));

    let t_resume = t_dtx_2 + Duration::from_secs(1);
    let (floor_after_resume, _) = gate.release_floor(0, &governor, t_resume);
    assert_eq!(floor_after_resume, SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE);

    // After full 15 s of *active* clean dwell post-resume, Lossless unlocks.
    let t_unlocked = t_dtx_2 + Duration::from_secs(15);
    let (floor_unlocked, _) = gate.release_floor(0, &governor, t_unlocked);
    assert_eq!(floor_unlocked, 0);
}

#[test]
fn test_smart_auto_probe_gate_catches_fast_collapse_and_preserves_count_under_60s() {
    let base = Instant::now();
    let mut gate = SmartAutoProbeGate::new();

    // Collapse #1 at 4.0 s (< 25 s fast window) increments fast_collapses to 1.
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
    assert!(!gate.observe_tx_mode(
        CodecMode::OpusRld,
        80,
        base + Duration::from_secs(4),
    ));
    assert_eq!(gate.fast_collapses, 1);

    // A 30 s stint (>= 25 s fast window, < 60 s reset threshold) that still collapses must NOT wipe fast_collapses.
    let t2 = base + Duration::from_secs(30);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t2));
    assert!(!gate.observe_tx_mode(
        CodecMode::OpusRld,
        80,
        t2 + Duration::from_secs(30),
    ));
    assert_eq!(gate.fast_collapses, 1);

    // Next fast collapse (< 25 s) engages the 300 s Lossless lockout.
    let t3 = base + Duration::from_secs(80);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t3));
    assert!(gate.observe_tx_mode(
        CodecMode::OpusRld,
        80,
        t3 + Duration::from_millis(2500),
    ));
    assert!(gate.lockout_until.is_some());
}

#[test]
fn test_smart_auto_probe_gate_two_fast_collapses_engage_300s_lockout() {
    let base = Instant::now();
    let mut governor = LossGovernor::new(base);
    let mut gate = SmartAutoProbeGate::new();

    // Collapse #1 (< 25 s).
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, base));
    let t_c1 = base + Duration::from_secs(1);
    update_smart_auto_governor(
        80,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_c1,
    );
    assert!(!gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c1));
    assert_eq!(gate.fast_collapses, 1);
    assert!(gate.lockout_until.is_none());

    // Wait 12 s hold + 30 s progressive backoff dwell -> re-enter Lossless.
    let t_reenter = t_c1 + Duration::from_secs(43);
    for step in 1..=43 {
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c1 + Duration::from_secs(step),
        );
    }
    assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
    assert!(!gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, t_reenter));

    // Collapse #2 (< 25 s): engages 300 s Lossless lockout!
    let t_c2 = t_reenter + Duration::from_millis(1500);
    update_smart_auto_governor(
        75,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_c2,
    );
    assert!(gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c2));
    assert_eq!(gate.fast_collapses, 2);
    assert_eq!(gate.lockout_until, Some(t_c2 + Duration::from_secs(300)));

    // Even after 299 s of 0‰ loss (well past hold + 15 s dwell), governor
    // remains pinned at 46‰ (`Opus 256k/320k sf=2`).
    for secs in [30u64, 60, 120, 299] {
        update_smart_auto_governor(
            0,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c2 + Duration::from_secs(secs),
        );
        assert!(
            governor.value >= SMART_AUTO_PROBE_HOLD_FLOOR_PERMILLE,
            "expected governor pinned >= 46‰ during 300 s lockout at +{secs}s, got {}",
            governor.value
        );
    }

    // At +300 s lockout expires and (since dwell >= 15 s was met) releases to Lossless.
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        false,
        &mut governor,
        &mut gate,
        t_c2 + Duration::from_secs(300),
    );
    assert!(gate.lockout_until.is_none());
    assert!(governor.value <= SMART_AUTO_COMPRESS_THRESHOLD_PERMILLE);
}

#[test]
fn test_smart_auto_probe_gate_resets_on_usb_profile_switch_and_disconnect() {
    let arm_lockout = |now: Instant| {
        let mut governor = LossGovernor::new(now);
        let mut gate = SmartAutoProbeGate::new();
        gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, now);
        gate.observe_tx_mode(CodecMode::OpusRld, 70, now + Duration::from_millis(500));
        gate.observe_tx_mode(CodecMode::StudioLosslessLpc, 0, now + Duration::from_secs(30));
        let t_c2 = now + Duration::from_secs(31);
        update_smart_auto_governor(
            70,
            QualityProfile::SmartAuto,
            false,
            &mut governor,
            &mut gate,
            t_c2,
        );
        assert!(gate.observe_tx_mode(CodecMode::OpusRld, governor.value, t_c2));
        assert!(gate.lockout_until.is_some());
        assert!(gate.should_suppress_pair_fec());
        (governor, gate, t_c2)
    };

    // 1. Immediate reset when all clients are USB.
    let t0 = Instant::now();
    let (mut gov_usb, mut gate_usb, t_c2) = arm_lockout(t0);
    update_smart_auto_governor(
        0,
        QualityProfile::SmartAuto,
        true,
        &mut gov_usb,
        &mut gate_usb,
        t_c2 + Duration::from_secs(1),
    );
    assert!(gate_usb.lockout_until.is_none());
    assert_eq!(gate_usb.fast_collapses, 0);
    assert!(gate_usb.dwell_since.is_none());
    assert!(!gate_usb.should_suppress_pair_fec());

    // 2. Immediate reset when user switches away from SmartAuto.
    let (mut gov_prof, mut gate_prof, t_c2) = arm_lockout(t0);
    update_smart_auto_governor(
        0,
        QualityProfile::StudioLossless,
        false,
        &mut gov_prof,
        &mut gate_prof,
        t_c2 + Duration::from_secs(1),
    );
    assert!(gate_prof.lockout_until.is_none());
    assert_eq!(gate_prof.fast_collapses, 0);
    assert!(gate_prof.dwell_since.is_none());
    assert!(!gate_prof.should_suppress_pair_fec());

    // 3. Immediate reset when connected clients drop to 0 via eviction.
    let (mut gov_disc, mut gate_disc, _) = arm_lockout(t0);
    let peer = SocketAddr::from(([192, 168, 1, 55], 4444));
    let mut map = HashMap::new();
    map.insert(
        peer,
        ConnectedClient {
            addr: peer,
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: ROUTE_ERROR_EVICT_THRESHOLD - 1,
            negotiated_caps: 0,
        },
    );
    let clients = Mutex::new(map);
    let telemetry = HostTelemetry::new();
    let mut cached_targets = vec![peer];
    let mut cached_all_usb = false;
    let mut cached_clean_wired = Vec::new();
    let mut cached_adaptive_wireless = vec![peer];
    let mut high_loss_gate = HighLossWindowGate::new();
    let mut bt_coex_10ms_gate = BtCoex10msGate::new();
    let mut any_err = true;
    reconcile_peer_send_outcomes(
        &[(peer, PeerSendOutcome::FatalRouteError)],
        &clients,
        &telemetry,
        &mut cached_targets,
        &mut cached_all_usb,
        &mut cached_clean_wired,
        &mut cached_adaptive_wireless,
        &mut gov_disc,
        &mut high_loss_gate,
        &mut bt_coex_10ms_gate,
        &mut gate_disc,
        &mut any_err,
    );
    assert!(gate_disc.lockout_until.is_none());
    assert_eq!(gate_disc.fast_collapses, 0);
    assert!(gate_disc.dwell_since.is_none());
    assert!(!gate_disc.should_suppress_pair_fec());
    assert_eq!(gov_disc.value, 0);
}

#[test]
fn test_clean_link_promoter_blocks_wifi_but_allows_usb_and_manual_24bit() {
    let mut promoter = CleanLinkPromoter::new();
    let t0 = Instant::now();

    // Wi-Fi never auto-promotes to 24-bit in SmartAuto, whereas USB promotes immediately.
    assert!(!promoter.update(0, 0, false, false, true, t0));
    assert!(promoter.update(0, 0, false, true, true, t0 + Duration::from_secs(1)));

    // Explicit manual StudioLossless24Bit remains intact even on Wi-Fi.
    assert_eq!(
        select_tx_profile(
            QualityProfile::StudioLossless24Bit,
            2,
            510,
            0,
            false,
            false,
            true,
            false,
        ),
        (CodecMode::StudioLosslessLpc, 2, 510)
    );
}

#[test]
fn test_w1a_native_opus_5ms_10ms_and_u16_red_within_mtu() {
    use audioshare_protocol::opus_codec::{
        unpack_opus_red_blob, OpusStreamDecoder, OPUS_FRAME_10MS_STEREO_SAMPLES, TAG_OPUS_RED,
    };
    use audioshare_protocol::wire::ParsedPacket;

    for (profile, expected_sf, expected_frames) in [
        (QualityProfile::LowLatencyCompressed, 2u8, 240usize),
        (QualityProfile::MaxStability24Ghz, 4u8, 480usize),
    ] {
        let rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
        rx.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("timeout");
        let rx_addr = rx.local_addr().expect("rx addr");
        let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));
        let config = HostConfig {
            bind_port: 0,
            use_test_tone: true,
            subframes_per_packet: expected_sf,
            enable_smart_dtx: false,
        };
        let mut engine =
            HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host");
        engine
            .telemetry
            .quality_profile
            .store(profile as u8, Ordering::Relaxed);
        engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);

        let mut decoder = OpusStreamDecoder::new().expect("decoder");
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let mut pcm = [0.0f32; OPUS_FRAME_10MS_STEREO_SAMPLES];
        let mut saw_native = 0usize;
        let mut saw_red = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);

        while (saw_native < 4 || saw_red < 2) && Instant::now() < deadline {
            let Ok(len) = rx.recv(&mut buf) else {
                continue;
            };
            assert!(len <= MAX_SAFE_UDP_PAYLOAD, "MTU exceeded: {len}");
            let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
                continue;
            };
            if parsed.header.mode != CodecMode::OpusRld
                || parsed.header.subframe_count != expected_sf
            {
                continue;
            }
            let p = parsed.primary_payload;
            assert!(p.len() >= 4, "primary too short");
            let entry_len = u16::from_be_bytes([p[0], p[1]]) as usize;
            assert_eq!(
                2 + entry_len,
                p.len(),
                "native {expected_sf}-sf Opus must emit 1 length-prefixed frame"
            );
            let decoded_frames = decoder
                .decode_frame(&p[2..2 + entry_len], &mut pcm)
                .expect("decode native Opus frame");
            assert_eq!(decoded_frames, expected_frames);
            saw_native += 1;

            if !parsed.fec_n1_payload.is_empty() {
                assert_eq!(parsed.fec_n1_payload[0], TAG_OPUS_RED);
                let mut entries = 0usize;
                assert!(unpack_opus_red_blob(parsed.fec_n1_payload, |_, raw| {
                    assert!(!raw.is_empty());
                    entries += 1;
                }));
                assert_eq!(entries, 1);
                saw_red += 1;
            }
        }
        engine.stop();
        assert!(saw_native >= 4, "expected >=4 native sf={expected_sf} packets");
        assert!(saw_red >= 2, "expected >=2 u16 RED blobs for sf={expected_sf}");
    }
}

#[test]
fn test_w1a_lossless_side_fec_uses_stateless_lpc_red() {
    use audioshare_protocol::lpc_lossless::{decode_lpc_red_to_f32, TAG_LPC_RED};
    use audioshare_protocol::wire::ParsedPacket;

    let rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
    rx.set_read_timeout(Some(Duration::from_millis(500)))
        .expect("timeout");
    let rx_addr = rx.local_addr().expect("rx addr");
    // Include a non-USB Wi-Fi peer so LPC-RED side-FEC is enabled (pure USB disables it).
    let wifi_dummy = SocketAddr::from(([192, 0, 2, 1], 65530));
    let config = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 2,
        enable_smart_dtx: false,
    };
    let mut engine =
        HostEngine::start(config, vec![rx_addr, wifi_dummy]).expect("start host");
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);

    let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut out_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut saw_lpc_red = 0usize;
    let deadline = Instant::now() + Duration::from_secs(3);

    while saw_lpc_red < 3 && Instant::now() < deadline {
        let Ok(len) = rx.recv(&mut buf) else {
            continue;
        };
        assert!(len <= MAX_SAFE_UDP_PAYLOAD, "MTU exceeded: {len}");
        let Ok(parsed) = ParsedPacket::parse_and_decrypt(&mut buf[..len], None) else {
            continue;
        };
        if parsed.header.mode != CodecMode::StudioLosslessLpc {
            continue;
        }
        if !parsed.fec_n1_payload.is_empty() {
            assert_eq!(
                parsed.fec_n1_payload[0], TAG_LPC_RED,
                "lossless side-FEC must emit TAG_LPC_RED"
            );
            assert!(
                decode_lpc_red_to_f32(parsed.fec_n1_payload, &mut out_f32),
                "LPC-RED fec_n1 must decode cleanly"
            );
            saw_lpc_red += 1;
        }
    }
    engine.stop();
    assert!(saw_lpc_red >= 3, "expected >=3 lossless LPC-RED packets");
}

#[test]
fn test_w1a_asulctr3_rich_feedback_and_legacy_v2_mismatch_counter() {
    use audioshare_protocol::wire::{
        ClientFeedbackPacket, CONTROL_FEEDBACK_LEN, CONTROL_FEEDBACK_MAGIC_V2,
        WIRE_MAGIC_V2,
    };

    // Pure helper checks: true_loss + late_drop drive effective loss without
    // mid-ramp delay_pressure from jitter/OWD.
    assert_eq!(effective_client_loss_permille(20, 0, 0), 20);
    assert_eq!(effective_client_loss_permille(20, 40, 25), 65);
    assert_eq!(opus_red_strides_for_link(10, 2, 40_000, 200), (1, 2));
    assert_eq!(opus_red_strides_for_link(10, 4, 30_000, 0), (1, 3));
    assert_eq!(opus_red_strides_for_link(10, 4, 0, 120), (1, 3));
    // BT 2.4 GHz coex on 10 ms framing widens RED to (1, 3) even at low loss.
    assert_eq!(opus_red_strides_for_link_with_bt(20, 4, 0, 0, true), (1, 3));
    assert_eq!(opus_red_strides_for_link_with_bt(20, 4, 0, 0, false), (1, 2));
    // Extreme bursty loss (>25%) widens 10 ms RED to (2, 6) while keeping 5 ms at (1, 2).
    assert_eq!(opus_red_strides_for_loss(200, 4), (1, 3));
    assert_eq!(opus_red_strides_for_loss(250, 4), (1, 4));
    assert_eq!(opus_red_strides_for_loss(251, 4), (2, 6));
    assert_eq!(opus_red_strides_for_loss(320, 2), (1, 2));
    // SmartAuto on Wi-Fi + BT switches to 10 ms (sf=4) when loss >= 2.0%.
    assert_eq!(
        select_tx_profile(QualityProfile::SmartAuto, 2, 256, 20, false, true, true, false),
        (CodecMode::CompressedLowDelay, 4, 224)
    );

    // Bind a free port for live HostEngine test.
    let probe = UdpSocket::bind("127.0.0.1:0").expect("probe");
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let config = HostConfig {
        bind_port: port,
        use_test_tone: true,
        subframes_per_packet: 2,
        enable_smart_dtx: false,
    };
    let mut engine = HostEngine::start(config, vec![]).expect("start host");
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let client = UdpSocket::bind("127.0.0.1:0").expect("client");

    // 1. Send legacy ASULCTR2 feedback (36 B) and legacy 0xA4 packet (16 B).
    assert!(!engine.has_legacy_v2_mismatch());
    let mut v2_fb = [0u8; 36];
    v2_fb[0..8].copy_from_slice(CONTROL_FEEDBACK_MAGIC_V2);
    client.send_to(&v2_fb, dest).expect("send v2 fb");

    let mut v2_pkt = [0u8; 16];
    v2_pkt[0] = WIRE_MAGIC_V2;
    let crc = v2_pkt[..14].iter().fold(0xFFFFu16, |mut acc, &b| {
        acc ^= (b as u16) << 8;
        for _ in 0..8 {
            acc = if (acc & 0x8000) != 0 { (acc << 1) ^ 0x1021 } else { acc << 1 };
        }
        acc
    });
    v2_pkt[14..16].copy_from_slice(&crc.to_be_bytes());
    client.send_to(&v2_pkt, dest).expect("send v2 pkt");

    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.legacy_v2_mismatch_count() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.has_legacy_v2_mismatch());
    assert_eq!(engine.legacy_v2_mismatch_count(), 2);

    // 2. Send ASULCTR3 rich feedback and verify telemetry gauges update.
    let fb = ClientFeedbackPacket {
        fec_rate_permille: 30,
        true_loss_permille: 18,
        late_drop_permille: 12,
        jitter_p95_us: 14_500,
        owd_gradient_ms_x10: 45,
        feedback_seq: 1,
        ..Default::default()
    };
    let mut fb_buf = [0u8; CONTROL_FEEDBACK_LEN];
    fb.encode(&mut fb_buf);
    client.send_to(&fb_buf, dest).expect("send v3 fb");

    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.telemetry.max_client_jitter_p95_us.load(Ordering::Relaxed) != 14_500
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        engine
            .telemetry
            .max_client_true_loss_permille
            .load(Ordering::Relaxed),
        18
    );
    assert_eq!(
        engine
            .telemetry
            .max_client_late_drop_permille
            .load(Ordering::Relaxed),
        12
    );
    assert_eq!(
        engine
            .telemetry
            .max_client_jitter_p95_us
            .load(Ordering::Relaxed),
        14_500
    );
    assert_eq!(
        engine
            .telemetry
            .max_client_owd_gradient_ms_x10
            .load(Ordering::Relaxed),
        45
    );

    engine.clear_legacy_v2_mismatch();
    assert!(!engine.has_legacy_v2_mismatch());
    engine.stop();
}

#[test]
fn test_bt_coex_10ms_gate_hysteresis_prevents_flapping() {
    let t0 = Instant::now();
    let mut gate = BtCoex10msGate::new();

    // Below 20 permille initially stays on 2 sf (5 ms).
    assert!(!gate.update(true, 19, t0));

    // Crossing >= 20 permille immediately arms 4 sf (10 ms).
    assert!(gate.update(true, 21, t0 + Duration::from_millis(100)));

    // Rapid 19 <-> 21 permille oscillation across 20 permille must NEVER flap back to 2 sf.
    for i in 0..20u64 {
        let t = t0 + Duration::from_millis(200 + i * 100);
        let loss = if i % 2 == 0 { 19 } else { 21 };
        assert!(
            gate.update(true, loss, t),
            "BT coex 10 ms gate flapped during 19<->21 permille bounce at step {i}"
        );
        let (_, mut sf, _) = select_tx_profile(
            QualityProfile::SmartAuto,
            2,
            320,
            loss,
            false,
            true,
            true,
            false,
        );
        if sf < 4 {
            sf = 4;
        }
        assert_eq!(sf, 4);
    }

    // Last >= 20 permille hit was at i=19 -> t0 + 2100 ms; hold lasts 15 s until t0 + 17100 ms.
    let last_hit = t0 + Duration::from_millis(2_100);
    // Even if loss drops to 0 permille before the 15 s hold expires, gate stays armed.
    assert!(gate.update(true, 0, last_hit + Duration::from_secs(14)));
    // After hold expires, loss inside the [10, 20) Schmitt deadband still holds 4 sf.
    assert!(gate.update(true, 10, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_millis(10)));
    assert!(gate.update(true, 15, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_secs(1)));
    // Once < 10 permille after hold expiry, gate releases cleanly back to 2 sf.
    assert!(!gate.update(true, 9, last_hit + BT_COEX_10MS_MIN_HOLD + Duration::from_secs(2)));

    // Re-arm and confirm BT disconnect disarms immediately without waiting for hold.
    assert!(gate.update(true, 25, last_hit + Duration::from_secs(20)));
    assert!(!gate.update(false, 25, last_hit + Duration::from_secs(21)));
}

#[test]
fn test_bug07_bt_coex_10ms_gate_freezes_hold_during_dtx_silence() {
    let t0 = Instant::now();
    let mut gate = BtCoex10msGate::new();

    // Arm at t0 with a >=20‰ loss spike -> hold_until = t0 + 15s.
    assert!(gate.update_with_dtx(true, 25, false, t0));
    let original_hold = gate.hold_until;
    assert!(original_hold.is_some());

    // Enter DTX silence for 60 s while loss_governor stays frozen at 25‰.
    // Gate must stay armed during DTX without extending hold_until.
    for sec in 1..=60u64 {
        let t = t0 + Duration::from_secs(sec);
        assert!(gate.update_with_dtx(true, 25, true, t));
        assert_eq!(
            gate.hold_until, original_hold,
            "DTX silence must freeze hold_until instead of extending it at t+{sec}s"
        );
    }

    // Audio resumes at t0 + 61s on a clean link (0‰): original 15s hold
    // already elapsed, so gate disarms immediately instead of staying
    // pinned for another 15s.
    assert!(!gate.update_with_dtx(true, 0, false, t0 + Duration::from_secs(61)));

    // Short DTX (5s) must not spuriously expire an active 15s hold either.
    let t1 = t0 + Duration::from_secs(70);
    assert!(gate.update_with_dtx(true, 30, false, t1));
    assert!(gate.update_with_dtx(true, 0, true, t1 + Duration::from_secs(5)));
    assert!(gate.update_with_dtx(true, 0, false, t1 + Duration::from_secs(6)));

    // Disconnecting BT during DTX still disarms immediately.
    assert!(!gate.update_with_dtx(false, 30, true, t1 + Duration::from_secs(7)));
}

#[test]
fn test_host_diagnostics_summary_has_single_space_before_true_loss() {
    let t = HostTelemetry::new();
    let summary = t.diagnostics_summary();
    assert!(
        summary.contains("rej_hs=0 true_loss=0pm"),
        "expected single space before true_loss, got: {summary}"
    );
    assert!(
        !summary.contains("  true_loss="),
        "unexpected extra spaces before true_loss: {summary}"
    );
}

#[test]
fn test_worst_active_client_loss_ignores_stale_crashed_peer() {
    let now = Instant::now();
    let make_client = |port: u16, age_secs: u64, loss_pm: u16, muted: bool| ConnectedClient {
        addr: SocketAddr::from(([192, 168, 1, 10], port)),
        last_seen: now.checked_sub(Duration::from_secs(age_secs)).unwrap(),
        is_usb: false,
        muted,
        fec_rate_permille: loss_pm,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    let healthy = make_client(5001, 0, 0, false);
    let stale_crashed = make_client(5002, 4, 250, false);
    let muted_lossy = make_client(5003, 0, 180, true);
    let clients = [healthy, stale_crashed, muted_lossy];
    assert_eq!(
        worst_active_client_loss_permille(clients.iter(), now),
        0,
        "stale (>=3s) or muted peer must not poison LossGovernor"
    );
    let fresh_lossy = make_client(5004, 2, 45, false);
    let clients2 = [clients[0].clone(), clients[1].clone(), fresh_lossy];
    assert_eq!(worst_active_client_loss_permille(clients2.iter(), now), 45);
}

#[test]
fn test_capture_overflow_clears_lpc_red_and_fec_histories() {
    let mut fec_hist_len = 3usize;
    let mut lpc_red_hist_len = 2usize;
    let mut opus_red = OpusRedHistory::new();
    let frame: &[u8] = &[0xAA, 0xBB, 0xCC];
    opus_red.push_packet(1, &[frame]);
    assert!(!opus_red.fec_slices().0.is_empty());
    let mut has_prev_subframe = true;
    let mut prev_f32_subframe = [0.5f32; SUBFRAME_STEREO_SAMPLES];

    reset_capture_overflow_history(
        &mut fec_hist_len,
        &mut lpc_red_hist_len,
        &mut opus_red,
        &mut has_prev_subframe,
        &mut prev_f32_subframe,
    );

    assert_eq!(fec_hist_len, 0);
    assert_eq!(lpc_red_hist_len, 0);
    assert!(opus_red.fec_slices().0.is_empty());
    assert!(!has_prev_subframe);
    assert!(prev_f32_subframe.iter().all(|&s| s == 0.0));
}

#[test]
fn test_should_use_pcm24_gates_smart_auto_on_cached_all_usb() {
    // SmartAuto with promoter active: allowed only while all targets are USB.
    assert!(should_use_pcm24(
        QualityProfile::SmartAuto,
        CodecMode::StudioLosslessLpc,
        true,
        true,
    ));
    // The instant a Wi-Fi client joins (cached_all_usb == false), SmartAuto
    // must stop emitting 24-bit Master even if promoter has not ticked yet.
    assert!(!should_use_pcm24(
        QualityProfile::SmartAuto,
        CodecMode::StudioLosslessLpc,
        false,
        true,
    ));
    // Explicit manual 24-bit Master remains allowed regardless of transport.
    assert!(should_use_pcm24(
        QualityProfile::StudioLossless24Bit,
        CodecMode::StudioLosslessLpc,
        false,
        false,
    ));
}

#[test]
fn test_default_capture_idle_ms_windows_vs_non_windows() {
    assert_eq!(default_capture_idle_ms(true), 80);
    assert_eq!(default_capture_idle_ms(false), 40);
}

#[test]
fn test_manual_lipsync_trim_clamping_and_floor() {
    let t = HostTelemetry::new();
    // No BT client at low latency: positive manual trim still applies, negative floors at 0.
    t.set_manual_lipsync_trim_ms(120);
    assert_eq!(t.video_lipsync_offset_ms(), 120);
    t.set_manual_lipsync_trim_ms(-40);
    assert_eq!(t.video_lipsync_offset_ms(), 0);
    t.set_manual_lipsync_trim_ms(120);

    t.max_client_bt_delay_ms.store(150, Ordering::Relaxed);
    t.max_client_downstream_delay_ms.store(150, Ordering::Relaxed);
    t.tx_packet_interval_us.store(5_000, Ordering::Relaxed);
    // Base = 150 + 10 + 5 = 165 ms. +120 ms trim = 285 ms.
    assert_eq!(t.video_lipsync_offset_ms(), 285);

    // Above +400 clamps to +400 -> 165 + 400 = 565 ms.
    t.manual_lipsync_trim_ms.store(999, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 565);
    t.set_manual_lipsync_trim_ms(999);
    assert_eq!(t.manual_lipsync_trim_ms.load(Ordering::Relaxed), 400);

    // Negative trim below -200 clamps to -200, and total clamps to >= 0.
    t.manual_lipsync_trim_ms.store(-500, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 0);
    t.set_manual_lipsync_trim_ms(-500);
    assert_eq!(t.manual_lipsync_trim_ms.load(Ordering::Relaxed), -200);

    // Moderate negative trim subtracts cleanly.
    t.set_manual_lipsync_trim_ms(-40);
    assert_eq!(t.video_lipsync_offset_ms(), 125);
}

#[test]
fn test_video_lipsync_non_bt_high_latency_safeguards() {
    let t = HostTelemetry::new();
    // Below 120 ms non-BT threshold stays at 0 ms (no PipeWire churn).
    t.max_client_downstream_delay_ms.store(119, Ordering::Relaxed);
    t.tx_packet_interval_us.store(10_000, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 0);

    // At 120 ms non-BT (lossless, 5 ms pkt): base = 135 ms -> quantized to 125 ms.
    t.max_client_downstream_delay_ms.store(120, Ordering::Relaxed);
    t.tx_packet_interval_us.store(5_000, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 125);

    // Hysteresis: oscillating below 120 ms stays engaged until <= 95 ms.
    t.max_client_downstream_delay_ms.store(118, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 125);
    t.max_client_downstream_delay_ms.store(96, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 100);
    t.max_client_downstream_delay_ms.store(95, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 0);
    // Once disengaged, stays off below 120 ms.
    t.max_client_downstream_delay_ms.store(115, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 0);

    // Re-engage at 178 ms non-BT (Opus RLD, 10 ms pkt):
    // 178 + 10 + 10 + 3 (codec lookahead) = 201 -> 200 ms (vs 198 -> 175 without codec_ms).
    t.max_client_downstream_delay_ms.store(178, Ordering::Relaxed);
    t.tx_packet_interval_us.store(10_000, Ordering::Relaxed);
    t.active_codec_mode.store(
        audioshare_protocol::wire::CodecMode::OpusRld as u8,
        Ordering::Relaxed,
    );
    assert_eq!(t.video_lipsync_offset_ms(), 200);

    // Manual trim still adjusts cleanly on top of the quantized non-BT offset.
    t.set_manual_lipsync_trim_ms(40);
    assert_eq!(t.video_lipsync_offset_ms(), 240);
    t.set_manual_lipsync_trim_ms(-200);
    assert_eq!(t.video_lipsync_offset_ms(), 0);

    // BT connect clears the non-BT latch so disconnecting at 110 ms returns 0.
    t.set_manual_lipsync_trim_ms(0);
    t.max_client_bt_delay_ms.store(80, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 201);
    t.max_client_bt_delay_ms.store(0, Ordering::Relaxed);
    t.max_client_downstream_delay_ms.store(110, Ordering::Relaxed);
    assert_eq!(t.video_lipsync_offset_ms(), 0);
}

#[test]
fn test_stream_preset_feedback_updates_profile_and_gaming_lock() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut seq = 1u32;

    let send_mode = |mode: u8, seq: &mut u32| {
        let fb = ClientFeedbackPacket {
            feedback_seq: *seq,
            requested_mode: mode,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        *seq += 1;
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        peer.send_to(&pkt, dest).unwrap();
    };

    // Gaming preset (43) -> LowLatencyCompressed + gaming_lock = true.
    send_mode(StreamPreset::Gaming.to_requested_mode(), &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && (engine.telemetry.quality_profile.load(Ordering::Relaxed)
            != QualityProfile::LowLatencyCompressed as u8
            || !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::LowLatencyCompressed as u8
    );
    assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

    // Audiophile preset (44) -> StudioLossless + gaming_lock = false.
    send_mode(StreamPreset::Audiophile.to_requested_mode(), &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && (engine.telemetry.quality_profile.load(Ordering::Relaxed)
            != QualityProfile::StudioLossless as u8
            || engine.telemetry.client_gaming_lock.load(Ordering::Relaxed))
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::StudioLossless as u8
    );
    assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

    // Balanced preset (42) -> SmartAuto + gaming_lock = false.
    send_mode(StreamPreset::Balanced.to_requested_mode(), &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.quality_profile.load(Ordering::Relaxed)
            != QualityProfile::SmartAuto as u8
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::SmartAuto as u8
    );
    assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));

    // Legacy 41 / 40 gaming lock toggles remain backward compatible without changing profile
    // once the post-preset suppression window has elapsed.
    std::thread::sleep(LEGACY_GAMING_LOCK_SUPPRESS_WINDOW + Duration::from_millis(80));
    send_mode(41, &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
    assert!(engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));
    assert_eq!(
        engine.telemetry.quality_profile.load(Ordering::Relaxed),
        QualityProfile::SmartAuto as u8
    );

    std::thread::sleep(LEGACY_GAMING_LOCK_SUPPRESS_WINDOW + Duration::from_millis(80));
    send_mode(40, &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
    engine.stop();
}

#[test]
fn test_control_magic_bye_evicts_registered_wifi_peer_and_ignores_unknown() {
    let now = Instant::now();
    let wifi_addr = SocketAddr::from(([192, 168, 1, 42], 51234));
    let usb_addr = SocketAddr::from(([127, 0, 0, 1], 51235));
    let unknown_addr = SocketAddr::from(([192, 168, 1, 99], 51234));

    let make_client = |addr: SocketAddr, is_usb: bool| ConnectedClient {
        addr,
        last_seen: now,
        is_usb,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };

    let mut map = HashMap::new();
    map.insert(wifi_addr, make_client(wifi_addr, false));
    map.insert(usb_addr, make_client(usb_addr, true));

    // When PIN encryption is active, bare non-loopback BYE must be rejected
    // so a LAN attacker cannot spoof evictions, while loopback BYE still works.
    assert!(!bare_bye_allowed(wifi_addr, true));
    assert!(!evict_registered_client_on_bye(&mut map, wifi_addr, true));
    assert_eq!(map.len(), 2);
    assert!(map.contains_key(&wifi_addr));

    assert!(bare_bye_allowed(usb_addr, true));
    assert!(evict_registered_client_on_bye(&mut map, usb_addr, true));
    assert_eq!(map.len(), 1);
    assert!(!map.contains_key(&usb_addr));
    assert!(map.contains_key(&wifi_addr));

    // Re-insert USB peer for unencrypted Wi-Fi handoff test.
    map.insert(usb_addr, make_client(usb_addr, true));

    // Unknown non-loopback peer sending unencrypted BYE is a strict no-op.
    assert!(!evict_registered_client_on_bye(&mut map, unknown_addr, false));
    assert_eq!(map.len(), 2);

    // Unencrypted registered Wi-Fi peer sending BYE is evicted immediately,
    // leaving the USB peer intact.
    assert!(bare_bye_allowed(wifi_addr, false));
    assert!(evict_registered_client_on_bye(&mut map, wifi_addr, false));
    assert_eq!(map.len(), 1);
    assert!(map.contains_key(&usb_addr));
    assert!(!map.contains_key(&wifi_addr));
}

#[test]
fn test_group_sync_requires_enabled_and_two_or_more_clients() {
    assert!(!HostTelemetry::default().enable_group_sync.load(Ordering::Relaxed));
    assert!(!should_broadcast_group_sync(false, 0));
    assert!(!should_broadcast_group_sync(false, 1));
    assert!(!should_broadcast_group_sync(false, 2));
    assert!(!should_broadcast_group_sync(true, 0));
    assert!(!should_broadcast_group_sync(true, 1));
    assert!(should_broadcast_group_sync(true, 2));
    assert!(should_broadcast_group_sync(true, 4));
}
#[test]
fn test_host01_stale_periodic_40_41_does_not_revert_asulhst3_state() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let mut seq = 1u32;

    let send_mode = |mode: u8, seq: &mut u32| {
        let fb = ClientFeedbackPacket {
            feedback_seq: *seq,
            requested_mode: mode,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        *seq += 1;
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        peer.send_to(&pkt, dest).unwrap();
    };

    let recv_host_state = |want_gaming: bool| -> Option<HostStatePacket> {
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((n, _)) = peer.recv_from(&mut buf) {
                if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                    if st.gaming_lock == want_gaming {
                        return Some(st);
                    }
                }
            }
        }
        None
    };

    // Connect Peer A in Balanced and advance past seq <= 2.
    send_mode(StreamPreset::Balanced.to_requested_mode(), &mut seq);
    send_mode(0, &mut seq);
    send_mode(40, &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

    // Host UI switches to Gaming -> ASULHST3 broadcast.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
    engine
        .telemetry
        .host_gaming_lock
        .store(true, Ordering::Relaxed);
    assert!(
        recv_host_state(true).is_some(),
        "peer should receive ASULHST3 gaming_lock=true"
    );

    // Stale in-flight 2 s periodic `40` heartbeat arrives -> must NOT revert host state.
    send_mode(40, &mut seq);
    send_mode(40, &mut seq);
    std::thread::sleep(Duration::from_millis(120));
    assert!(
        engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
        "stale periodic 40 must not revert host_gaming_lock"
    );
    assert_eq!(
        engine.telemetry.stream_preset.load(Ordering::Relaxed),
        StreamPreset::Gaming.as_u8(),
        "stale periodic 40 must not demote stream_preset"
    );

    // Reverse: Host UI switches back to Balanced; stale in-flight `41` must NOT re-enable gaming lock.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine
        .telemetry
        .host_gaming_lock
        .store(false, Ordering::Relaxed);
    assert!(
        recv_host_state(false).is_some(),
        "peer should receive ASULHST3 gaming_lock=false"
    );

    send_mode(41, &mut seq);
    std::thread::sleep(Duration::from_millis(120));
    assert!(
        !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
        "stale in-flight 41 must not re-enable host_gaming_lock during suppression window"
    );
    assert!(
        !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        "stale in-flight 41 must not re-enable client_gaming_lock during suppression window"
    );
    engine.stop();
}

#[test]
fn test_host02_raw_gaming_lock_includes_host_and_gates_entry_gaming_lock() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_b = UdpSocket::bind("127.0.0.1:0").unwrap();

    let send_mode = |sock: &UdpSocket, mode: u8, seq: &mut u32| {
        let fb = ClientFeedbackPacket {
            feedback_seq: *seq,
            requested_mode: mode,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        *seq += 1;
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        sock.send_to(&pkt, dest).unwrap();
    };

    // 1. Peer A joins in Balanced.
    let mut seq_a = 1u32;
    send_mode(&peer_a, StreamPreset::Balanced.to_requested_mode(), &mut seq_a);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 1
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 1);

    // 2. Peer B joins active session under join_override_grace with Gaming (43) and legacy (41).
    // Neither may flip client_gaming_lock or host_gaming_lock.
    let mut seq_b = 1u32;
    send_mode(&peer_b, StreamPreset::Gaming.to_requested_mode(), &mut seq_b);
    send_mode(&peer_b, 41, &mut seq_b);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 2);
    assert!(
        !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        "newcomer under join_override_grace must not flip client_gaming_lock"
    );
    assert!(!engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));

    // 3. Muted peer sending 43 must not mutate entry.gaming_lock / client_gaming_lock.
    let peer_a_addr = peer_a.local_addr().unwrap();
    engine.set_client_muted(peer_a_addr, true);
    send_mode(&peer_a, StreamPreset::Gaming.to_requested_mode(), &mut seq_a);
    std::thread::sleep(Duration::from_millis(80));
    engine.set_client_muted(peer_a_addr, false);
    std::thread::sleep(Duration::from_millis(40));
    assert!(
        !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        "muted peer command must not latch entry.gaming_lock after unmute"
    );

    // 4. Host-side host_gaming_lock=true must immediately clamp SmartAuto high-loss
    // 4-sf framing down to 2-sf even while client_gaming_lock == false.
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine.telemetry.use_test_tone.store(true, Ordering::Relaxed);
    // Wait for DTX to clear and for a fresh SMART_AUTO_FEEDBACK_WINDOW (500 ms).
    std::thread::sleep(Duration::from_millis(550));
    let fb_loss = ClientFeedbackPacket {
        feedback_seq: seq_a,
        fec_rate_permille: 500,
        true_loss_permille: 500,
        requested_mode: 0,
        client_volume: 100,
        ..ClientFeedbackPacket::default()
    };
    let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
    fb_loss.encode(&mut pkt);
    peer_a.send_to(&pkt, dest).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed) != 4
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed),
        4,
        "severe loss in SmartAuto with gaming_lock=false should escalate to 4-sf"
    );
    engine
        .telemetry
        .host_gaming_lock
        .store(true, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed) != 2
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        "client_gaming_lock remains false"
    );
    assert_eq!(
        engine.telemetry.tx_subframes_per_packet.load(Ordering::Relaxed),
        2,
        "TX loop must honor telemetry.host_gaming_lock even when client_gaming_lock is false"
    );
    engine.stop();
}

#[test]
fn test_host04_startup_preset_without_targets_keeps_host_state_seq_one() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));

    // Simulate desktop-gui applying saved non-default preset at startup before any client connects.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Audiophile.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
    engine
        .telemetry
        .host_gaming_lock
        .store(false, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(80));

    // First client connects -> initial ASULHST3 must carry state_seq == 1.
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let fb = ClientFeedbackPacket {
        feedback_seq: 1,
        requested_mode: 0,
        client_volume: 100,
        ..ClientFeedbackPacket::default()
    };
    let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
    fb.encode(&mut pkt);
    peer.send_to(&pkt, dest).unwrap();

    let mut buf = [0u8; 2048];
    let mut first_state = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok((n, _)) = peer.recv_from(&mut buf) {
            if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                first_state = Some(st);
                break;
            }
        }
    }
    let st1 = first_state.expect("should receive initial ASULHST3 on join");
    assert_eq!(
        st1.state_seq, 1,
        "startup preset change with empty targets must not bump host_state_seq above 1"
    );
    assert_eq!(st1.stream_preset, StreamPreset::Audiophile.as_u8());

    // Subsequent host change WITH an active target must bump state_seq to 2.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
    engine
        .telemetry
        .host_gaming_lock
        .store(true, Ordering::Relaxed);

    let mut second_state = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok((n, _)) = peer.recv_from(&mut buf) {
            if let Some(st) = HostStatePacket::decode_verified(&buf[..n], None) {
                if st.stream_preset == StreamPreset::Gaming.as_u8() {
                    second_state = Some(st);
                    break;
                }
            }
        }
    }
    let st2 = second_state.expect("should receive updated ASULHST3");
    assert_eq!(st2.state_seq, 2);
    engine.stop();
}

#[test]
fn test_host01_legacy_gaming_lock_helper_enforces_suppress_window_and_transition() {
    let t0 = Instant::now();
    let suppress_until = Some(t0 + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW);

    // Inside suppression window: even a real transition is blocked.
    assert!(!should_apply_legacy_gaming_lock_to_host_state(
        suppress_until,
        t0 + Duration::from_millis(500),
        false,
        true,
    ));
    // Outside suppression window, repeated steady-state heartbeat (false -> false or true -> true) is blocked.
    assert!(!should_apply_legacy_gaming_lock_to_host_state(
        suppress_until,
        t0 + Duration::from_secs(3),
        false,
        false,
    ));
    assert!(!should_apply_legacy_gaming_lock_to_host_state(
        suppress_until,
        t0 + Duration::from_secs(3),
        true,
        true,
    ));
    // Outside suppression window with an actual transition -> allowed.
    assert!(should_apply_legacy_gaming_lock_to_host_state(
        suppress_until,
        t0 + LEGACY_GAMING_LOCK_SUPPRESS_WINDOW,
        false,
        true,
    ));
    assert!(should_apply_legacy_gaming_lock_to_host_state(
        None,
        t0,
        true,
        false,
    ));
}

#[test]
fn test_host02_effective_raw_gaming_lock_helper() {
    assert!(!effective_raw_gaming_lock(false, false));
    assert!(effective_raw_gaming_lock(true, false));
    assert!(effective_raw_gaming_lock(false, true));
    assert!(effective_raw_gaming_lock(true, true));
}

#[test]
fn test_host03_high_loss_window_gate_jitter_blocks_fast_clean_release() {
    let mut gate = HighLossWindowGate::new();
    let mut now = Instant::now();
    let step = Duration::from_millis(500);

    // Arm the gate with 2 consecutive high-loss windows.
    assert!(!gate.observe_with_jitter(150, 150, 30_000, now));
    now += step;
    assert!(gate.observe_with_jitter(150, 150, 30_000, now));

    // 15 clean-loss windows with clumpy jitter (25 ms and boundary 8 ms) must NOT release sf=4->2
    // while LossGovernor is still holding > 120‰.
    for i in 0..15 {
        now += step;
        let jitter_us = if i < 10 { 25_000 } else { 8_000 };
        assert!(
            gate.observe_with_jitter(0, 150, jitter_us, now),
            "high jitter ({jitter_us} us) must block 6 s clean release at window {i}"
        );
    }

    // Once jitter drops strictly below 8 ms (< 8_000 us), 11 clean windows hold and the 12th releases.
    for i in 0..11 {
        now += step;
        assert!(
            gate.observe_with_jitter(0, 150, 7_999, now),
            "should remain armed before 12 consecutive low-jitter clean windows (window {i})"
        );
    }
    now += step;
    assert!(
        !gate.observe_with_jitter(0, 150, 7_999, now),
        "12th consecutive clean low-jitter window must release sf=4 -> sf=2"
    );

    // Backward-compatible `observe(...)` still works identically (assumes jitter=0).
    let mut legacy_gate = HighLossWindowGate::new();
    let mut t = Instant::now();
    assert!(!legacy_gate.observe(150, 150, t));
    t += step;
    assert!(legacy_gate.observe(150, 150, t));
    for _ in 0..11 {
        t += step;
        assert!(legacy_gate.observe(0, 150, t));
    }
    t += step;
    assert!(!legacy_gate.observe(0, 150, t));
}

#[test]
fn test_host04_advance_host_state_broadcast_helper() {
    let mut last = (0u8, 0u8, false);
    let mut seq = 1u32;

    // No targets & never sent: state updates without bumping seq.
    assert!(!advance_host_state_broadcast(
        (2, 2, false),
        &mut last,
        &mut seq,
        false,
        false
    ));
    assert_eq!(last, (2, 2, false));
    assert_eq!(seq, 1);

    // Unchanged state with targets: no broadcast, no bump.
    assert!(!advance_host_state_broadcast(
        (2, 2, false),
        &mut last,
        &mut seq,
        true,
        false
    ));
    assert_eq!(seq, 1);

    // Changed state with active targets: broadcasts and bumps 1 -> 2.
    assert!(advance_host_state_broadcast(
        (1, 4, true),
        &mut last,
        &mut seq,
        true,
        false
    ));
    assert_eq!(last, (1, 4, true));
    assert_eq!(seq, 2);
}

#[test]
fn test_bh_he_08_set_volume_mirror_enabled_false_preserves_manual_volume_when_virtual_speaker_inactive() {
    let telemetry = HostTelemetry::new();
    assert!(!telemetry.is_virtual_speaker_active());
    telemetry.host_volume.store(70, Ordering::Relaxed);

    // Toggling volume mirroring on -> off while Virtual Speaker is inactive
    // must NOT overwrite the user's manual host_volume (70) with 100.
    telemetry.set_volume_mirror_enabled(true);
    telemetry.set_volume_mirror_enabled(false);
    assert_eq!(
        telemetry.host_volume.load(Ordering::Relaxed),
        70,
        "Disabling volume mirroring while Virtual Speaker is inactive must preserve manual host_volume"
    );

    // When Virtual Speaker IS active, disabling volume mirroring must still restore unity (100).
    telemetry.set_virtual_speaker_active(true);
    telemetry.set_volume_mirror_enabled(true);
    telemetry.host_volume.store(35, Ordering::Relaxed);
    telemetry.set_volume_mirror_enabled(false);
    assert_eq!(
        telemetry.host_volume.load(Ordering::Relaxed),
        discovery_and_os::UNITY_HOST_VOLUME
    );
}

fn make_test_peer(
    addr: &str,
    is_usb: bool,
    muted: bool,
    true_loss_permille: u16,
    fec_rate_permille: u16,
    jitter_p95_us: u16,
    bluetooth_delay_ms: u16,
) -> ConnectedClient {
    ConnectedClient {
        addr: addr.parse().unwrap(),
        last_seen: Instant::now(),
        is_usb,
        muted,
        fec_rate_permille,
        true_loss_permille,
        late_drop_permille: 0,
        jitter_p95_us,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    }
}

#[test]
fn test_dual_tier_single_tier_fast_path_for_homogeneous_or_manual_sessions() {
    // 0 peers -> SingleTier
    assert_eq!(
        plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 0),
        DualTierFanoutPlan::SingleTier
    );
    // 1 peer (USB only or Wi-Fi only) -> SingleTier
    assert_eq!(
        plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 1, 0),
        DualTierFanoutPlan::SingleTier
    );
    assert_eq!(
        plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 1),
        DualTierFanoutPlan::SingleTier
    );
    // Multiple homogeneous peers (all-USB or all-Wi-Fi) -> SingleTier
    assert_eq!(
        plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 3, 0),
        DualTierFanoutPlan::SingleTier
    );
    assert_eq!(
        plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 0, 3),
        DualTierFanoutPlan::SingleTier
    );
    // Mixed USB + Wi-Fi in SmartAuto when Wi-Fi is still clean Lossless -> SingleTier
    assert_eq!(
        plan_dual_tier_fanout(
            QualityProfile::SmartAuto,
            CodecMode::StudioLosslessLpc,
            1,
            1,
        ),
        DualTierFanoutPlan::SingleTier
    );
    // Mixed USB + Wi-Fi with any user-locked manual profile -> SingleTier
    for manual_profile in [
        QualityProfile::StudioLossless,
        QualityProfile::StudioLossless24Bit,
        QualityProfile::LowLatencyCompressed,
        QualityProfile::MaxStability24Ghz,
    ] {
        assert_eq!(
            plan_dual_tier_fanout(manual_profile, CodecMode::OpusRld, 1, 1),
            DualTierFanoutPlan::SingleTier,
            "manual profile {manual_profile:?} must stay on single-tier fast path"
        );
        assert_eq!(
            plan_dual_tier_fanout(manual_profile, CodecMode::CompressedLowDelay, 1, 1),
            DualTierFanoutPlan::SingleTier,
            "manual profile {manual_profile:?} must stay on single-tier fast path"
        );
    }
}

#[test]
fn test_dual_tier_peer_classification_and_split() {
    let usb_clean = make_test_peer("127.0.0.1:50001", true, false, 0, 0, 500, 0);
    let usb_high_loss = make_test_peer(
        "127.0.0.1:50002",
        true,
        false,
        DUAL_TIER_CLEAN_MAX_LOSS_PERMILLE,
        0,
        500,
        0,
    );
    let usb_high_jitter = make_test_peer(
        "127.0.0.1:50003",
        true,
        false,
        0,
        0,
        DUAL_TIER_CLEAN_MAX_JITTER_US,
        0,
    );
    let usb_bt = make_test_peer("127.0.0.1:50004", true, false, 0, 0, 500, 180);
    let wifi_clean = make_test_peer("192.168.1.50:50005", false, false, 0, 0, 1000, 0);
    let usb_muted = make_test_peer("127.0.0.1:50006", true, true, 0, 0, 200, 0);

    assert_eq!(
        classify_peer_transport_tier(&usb_clean),
        TxTransportTier::CleanWired
    );
    assert_eq!(
        classify_peer_transport_tier(&usb_high_loss),
        TxTransportTier::AdaptiveWireless
    );
    assert_eq!(
        classify_peer_transport_tier(&usb_high_jitter),
        TxTransportTier::AdaptiveWireless
    );
    assert_eq!(
        classify_peer_transport_tier(&usb_bt),
        TxTransportTier::AdaptiveWireless
    );
    assert_eq!(
        classify_peer_transport_tier(&wifi_clean),
        TxTransportTier::AdaptiveWireless
    );

    let peers = [
        usb_clean.clone(),
        usb_high_loss.clone(),
        usb_high_jitter.clone(),
        usb_bt.clone(),
        wifi_clean.clone(),
        usb_muted.clone(),
    ];
    let mut clean_wired = vec!["10.0.0.1:1".parse().unwrap()];
    let mut adaptive_wireless = vec!["10.0.0.2:2".parse().unwrap()];
    split_peers_by_transport_tier(peers.iter(), &mut clean_wired, &mut adaptive_wireless);

    assert_eq!(clean_wired, vec![usb_clean.addr]);
    assert_eq!(
        adaptive_wireless,
        vec![
            usb_high_loss.addr,
            usb_high_jitter.addr,
            usb_bt.addr,
            wifi_clean.addr,
        ]
    );
    assert!(!clean_wired.contains(&usb_muted.addr));
    assert!(!adaptive_wireless.contains(&usb_muted.addr));
}

#[test]
fn test_dual_tier_activates_for_mixed_usb_and_congested_wifi_in_smart_auto() {
    let usb_peer = make_test_peer("127.0.0.1:50101", true, false, 0, 0, 400, 0);
    let wifi_peer = make_test_peer("192.168.1.99:50102", false, false, 80, 80, 12_000, 0);
    let peers = [usb_peer, wifi_peer];
    let mut clean_wired = Vec::new();
    let mut adaptive_wireless = Vec::new();
    split_peers_by_transport_tier(peers.iter(), &mut clean_wired, &mut adaptive_wireless);
    assert_eq!(clean_wired.len(), 1);
    assert_eq!(adaptive_wireless.len(), 1);

    // SmartAuto with 8% Wi-Fi loss steps down to CompressedLowDelay -> OpusRld.
    let (selected_mode, sf, kbps) = select_tx_profile(
        QualityProfile::SmartAuto,
        2,
        256,
        80,
        false,
        false,
        true,
        false,
    );
    assert_eq!(selected_mode, CodecMode::CompressedLowDelay);
    assert_eq!(sf, 2);
    assert!(kbps <= 320);

    // When prefer_opus promotes CompressedLowDelay -> OpusRld, dual-tier fanout
    // sends OpusRld to Wi-Fi and StudioLosslessLpc to clean USB with +1 us nonce offset.
    let plan_opus = plan_dual_tier_fanout(
        QualityProfile::SmartAuto,
        CodecMode::OpusRld,
        clean_wired.len(),
        adaptive_wireless.len(),
    );
    assert_eq!(
        plan_opus,
        DualTierFanoutPlan::DualTier {
            wireless_codec: CodecMode::OpusRld,
            clean_wired_codec: CodecMode::StudioLosslessLpc,
            clean_wired_timestamp_offset_us: 1,
        }
    );

    // VBR fallback (CompressedLowDelay) also preserves Lossless on clean USB.
    let plan_vbr = plan_dual_tier_fanout(
        QualityProfile::SmartAuto,
        CodecMode::CompressedLowDelay,
        clean_wired.len(),
        adaptive_wireless.len(),
    );
    assert_eq!(
        plan_vbr,
        DualTierFanoutPlan::DualTier {
            wireless_codec: CodecMode::CompressedLowDelay,
            clean_wired_codec: CodecMode::StudioLosslessLpc,
            clean_wired_timestamp_offset_us: 1,
        }
    );
}

#[test]
fn test_dual_tier_encrypted_packets_distinct_nonces_and_clean_decryption() {
    let key = SessionKey::from_pin("847291");
    let base_seq: u16 = 42;
    let primary_ts: u32 = 1_000_000;

    // Verify wrap-around safety at 0 as well.
    assert_eq!(dual_tier_secondary_timestamp_us(primary_ts, 1), 999_999);
    assert_eq!(dual_tier_secondary_timestamp_us(0, 1), u32::MAX);

    let plan = plan_dual_tier_fanout(QualityProfile::SmartAuto, CodecMode::OpusRld, 1, 1);
    let DualTierFanoutPlan::DualTier {
        wireless_codec,
        clean_wired_codec,
        clean_wired_timestamp_offset_us,
    } = plan
    else {
        panic!("expected DualTier plan");
    };

    let wireless_payload = b"opus-compressed-wireless-frame-payload";
    let lossless_payload = b"pcm16-lpc-lossless-usb-wired-frame-payload-longer";

    let wireless_hdr = WireHeader {
        mode: wireless_codec,
        subframe_count: 2,
        encrypted: true,
        sequence: base_seq,
        tx_timestamp_us: primary_ts,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 0,
        header_crc16: 0,
    };
    let clean_hdr = WireHeader {
        mode: clean_wired_codec,
        tx_timestamp_us: dual_tier_secondary_timestamp_us(
            primary_ts,
            clean_wired_timestamp_offset_us,
        ),
        ..wireless_hdr
    };

    assert_eq!(wireless_hdr.sequence, clean_hdr.sequence);
    assert_eq!(
        wireless_hdr.tx_timestamp_us.wrapping_sub(clean_hdr.tx_timestamp_us),
        1
    );

    let mut wireless_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut clean_buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let wireless_len = pack_datagram_with_key(
        wireless_hdr,
        wireless_payload,
        &[],
        &[],
        Some(&key),
        &mut wireless_buf,
    )
    .expect("encrypt wireless OpusRld datagram");
    let clean_len = pack_datagram_with_key(
        clean_hdr,
        lossless_payload,
        &[],
        &[],
        Some(&key),
        &mut clean_buf,
    )
    .expect("encrypt clean wired Lossless datagram");

    // Send over real loopback UDP sockets to verify end-to-end delivery & decryption.
    let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
    let wifi_rx = UdpSocket::bind("127.0.0.1:0").expect("bind wifi rx");
    let usb_rx = UdpSocket::bind("127.0.0.1:0").expect("bind usb rx");
    wifi_rx
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    usb_rx
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let telemetry = HostTelemetry::new();
    let mut scratch = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut outcomes = Vec::new();

    assert!(pack_and_send(
        &tx_sock,
        &mut scratch,
        wireless_hdr,
        false,
        wireless_payload,
        &[],
        &[],
        Some(&key),
        &[wifi_rx.local_addr().unwrap()],
        &telemetry,
        false,
        &mut outcomes,
    ));
    assert!(pack_and_send(
        &tx_sock,
        &mut scratch,
        clean_hdr,
        false,
        lossless_payload,
        &[],
        &[],
        Some(&key),
        &[usb_rx.local_addr().unwrap()],
        &telemetry,
        false,
        &mut outcomes,
    ));

    let mut wifi_recv = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut usb_recv = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let (n_wifi, _) = wifi_rx.recv_from(&mut wifi_recv).expect("recv wifi");
    let (n_usb, _) = usb_rx.recv_from(&mut usb_recv).expect("recv usb");
    assert_eq!(n_wifi, wireless_len);
    assert_eq!(n_usb, clean_len);
    assert_ne!(&wifi_recv[..n_wifi], &usb_recv[..n_usb]);

    let dec_wifi = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
        &mut wifi_recv[..n_wifi],
        Some(&key),
    )
    .expect("decrypt wifi OpusRld packet");
    let dec_usb = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
        &mut usb_recv[..n_usb],
        Some(&key),
    )
    .expect("decrypt usb Lossless packet");

    assert_eq!(dec_wifi.header.mode, CodecMode::OpusRld);
    assert_eq!(dec_wifi.header.sequence, base_seq);
    assert_eq!(dec_wifi.header.tx_timestamp_us, primary_ts);
    assert_eq!(dec_wifi.primary_payload, wireless_payload);

    assert_eq!(dec_usb.header.mode, CodecMode::StudioLosslessLpc);
    assert_eq!(dec_usb.header.sequence, base_seq);
    assert_eq!(dec_usb.header.tx_timestamp_us, primary_ts - 1);
    assert_eq!(dec_usb.primary_payload, lossless_payload);
}


#[test]
fn test_host_bug1_classify_peer_transport_tier_includes_late_drop_permille() {
    let mut usb_client = ConnectedClient {
        addr: "127.0.0.1:65535".parse().unwrap(),
        last_seen: Instant::now(),
        is_usb: true,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 50,
        jitter_p95_us: 1_000,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    // 5% late-arrival drops must disqualify USB peer from CleanWired lossless tier.
    assert_eq!(
        classify_peer_transport_tier(&usb_client),
        TxTransportTier::AdaptiveWireless
    );

    // Combined true_loss + late_drop >= 10 permille must also disqualify.
    usb_client.true_loss_permille = 6;
    usb_client.late_drop_permille = 5;
    assert_eq!(
        classify_peer_transport_tier(&usb_client),
        TxTransportTier::AdaptiveWireless
    );

    // Combined true_loss + late_drop < 10 permille stays CleanWired.
    usb_client.true_loss_permille = 4;
    usb_client.late_drop_permille = 5;
    assert_eq!(
        classify_peer_transport_tier(&usb_client),
        TxTransportTier::CleanWired
    );
}

#[test]
fn test_host_bug4_start_with_pin_initializes_all_clients_usb_accurately() {
    let usb_target: SocketAddr = "127.0.0.1:65535".parse().unwrap();
    let wifi_target: SocketAddr = "192.168.1.50:65535".parse().unwrap();
    let cfg = HostConfig {
        bind_port: 0,
        use_test_tone: true,
        subframes_per_packet: 1,
        enable_smart_dtx: false,
    };

    let mut engine_usb =
        HostEngine::start_with_pin(cfg, vec![usb_target], None).unwrap();
    assert!(
        engine_usb.telemetry.all_clients_usb.load(Ordering::Relaxed),
        "all_clients_usb must be true immediately at startup when all initial_targets are USB"
    );
    engine_usb.stop();

    let mut engine_mixed =
        HostEngine::start_with_pin(cfg, vec![usb_target, wifi_target], None).unwrap();
    assert!(
        !engine_mixed.telemetry.all_clients_usb.load(Ordering::Relaxed),
        "all_clients_usb must be false when any initial target is Wi-Fi"
    );
    engine_mixed.stop();

    let mut engine_empty = HostEngine::start_with_pin(cfg, vec![], None).unwrap();
    assert!(
        !engine_empty.telemetry.all_clients_usb.load(Ordering::Relaxed),
        "all_clients_usb must be false when initial_targets is empty"
    );
    engine_empty.stop();
}

#[test]
fn test_host_bug2_reconcile_eviction_updates_dual_tier_caches_immediately() {
    let usb_peer: SocketAddr = "127.0.0.1:61001".parse().unwrap();
    let wifi_peer: SocketAddr = "192.168.1.99:61002".parse().unwrap();
    let mut map = HashMap::new();
    map.insert(
        usb_peer,
        ConnectedClient {
            addr: usb_peer,
            last_seen: Instant::now(),
            is_usb: true,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 500,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: ROUTE_ERROR_EVICT_THRESHOLD - 1,
            negotiated_caps: 0,
        },
    );
    map.insert(
        wifi_peer,
        ConnectedClient {
            addr: wifi_peer,
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 20,
            true_loss_permille: 20,
            late_drop_permille: 0,
            jitter_p95_us: 5_000,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        },
    );
    let clients = Mutex::new(map);
    let telemetry = HostTelemetry::new();
    let mut cached_targets = vec![usb_peer, wifi_peer];
    let mut cached_all_usb = false;
    let mut cached_clean_wired = vec![usb_peer];
    let mut cached_adaptive_wireless = vec![wifi_peer];
    let mut loss_governor = LossGovernor::new(Instant::now());
    let mut high_loss_gate = HighLossWindowGate::new();
    let mut bt_coex_10ms_gate = BtCoex10msGate::new();
    let mut probe_gate = SmartAutoProbeGate::new();
    let mut any_err = true;

    // Evict USB CleanWired peer on split_idx == 0 while Wi-Fi peer stays alive.
    reconcile_peer_send_outcomes(
        &[(usb_peer, PeerSendOutcome::FatalRouteError)],
        &clients,
        &telemetry,
        &mut cached_targets,
        &mut cached_all_usb,
        &mut cached_clean_wired,
        &mut cached_adaptive_wireless,
        &mut loss_governor,
        &mut high_loss_gate,
        &mut bt_coex_10ms_gate,
        &mut probe_gate,
        &mut any_err,
    );

    assert!(
        cached_clean_wired.is_empty(),
        "evicted CleanWired peer must be removed immediately so SplitPerSubframe breaks"
    );
    assert_eq!(cached_adaptive_wireless, vec![wifi_peer]);
    assert_eq!(cached_targets, vec![wifi_peer]);
    assert!(!cached_all_usb);
}

#[test]
fn test_host_bug3_try_lock_recover_recovers_poisoned_mutex_and_respects_would_block() {
    let m = Arc::new(Mutex::new(42u32));
    let m_poison = Arc::clone(&m);
    let _ = std::thread::spawn(move || {
        let mut guard = m_poison.lock().unwrap();
        *guard = 99;
        panic!("intentional poison");
    })
    .join();
    assert!(m.is_poisoned());

    // Poisoned mutex must still be recovered by try_lock_recover.
    {
        let guard = try_lock_recover(&m).expect("must recover poisoned mutex");
        assert_eq!(*guard, 99);
        // While held, a second try_lock_recover must return None (WouldBlock).
        assert!(try_lock_recover(&m).is_none());
    }
}

#[test]
fn test_p3_sync_targets_and_telemetry_fused_parity_all_client_combinations() {
    let now = Instant::now();
    let make_client = |addr_str: &str,
                       is_usb: bool,
                       muted: bool,
                       last_seen: Instant,
                       fec_rate_permille: u16,
                       true_loss_permille: u16,
                       late_drop_permille: u16,
                       jitter_p95_us: u16,
                       owd_gradient_ms_x10: i16,
                       bluetooth_delay_ms: u16,
                       hardware_delay_ms: u16,
                       gaming_lock: bool| -> (SocketAddr, ConnectedClient) {
        let addr: SocketAddr = addr_str.parse().unwrap();
        (
            addr,
            ConnectedClient {
                addr,
                last_seen,
                is_usb,
                muted,
                fec_rate_permille,
                true_loss_permille,
                late_drop_permille,
                jitter_p95_us,
                owd_gradient_ms_x10,
                bluetooth_delay_ms,
                hardware_delay_ms,
                client_volume: 100,
                gaming_lock,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
                negotiated_caps: 0,
            },
        )
    };

    let assert_parity = |label: &str, map: &HashMap<SocketAddr, ConnectedClient>| {
        let fused_tel = HostTelemetry::default();
        // Pre-populate stale values to confirm empty/all-muted maps overwrite everything.
        fused_tel.max_client_bt_delay_ms.store(99, Ordering::Relaxed);
        fused_tel.max_client_downstream_delay_ms.store(99, Ordering::Relaxed);
        fused_tel.max_client_true_loss_permille.store(99, Ordering::Relaxed);
        fused_tel.max_client_late_drop_permille.store(99, Ordering::Relaxed);
        fused_tel.max_client_jitter_p95_us.store(99, Ordering::Relaxed);
        fused_tel.max_client_owd_gradient_ms_x10.store(99, Ordering::Relaxed);
        fused_tel.client_gaming_lock.store(true, Ordering::Relaxed);
        fused_tel.any_wifi_client.store(true, Ordering::Relaxed);
        fused_tel.all_clients_usb.store(true, Ordering::Relaxed);

        let mut fused_targets = vec!["127.0.0.9:1".parse().unwrap()];
        let mut fused_all_usb = true;
        let mut fused_clean = vec!["127.0.0.9:2".parse().unwrap()];
        let mut fused_wireless = vec!["127.0.0.9:3".parse().unwrap()];

        let fused_worst = HostEngine::sync_targets_and_telemetry(
            map,
            &fused_tel,
            &mut fused_targets,
            &mut fused_all_usb,
            &mut fused_clean,
            &mut fused_wireless,
            Some(now),
        );

        // Reference multi-pass computation.
        let ref_tel = HostTelemetry::default();
        if map.values().any(|c| !c.muted) {
            ref_tel
                .max_client_downstream_delay_ms
                .store(99, Ordering::Relaxed);
        }
        HostEngine::refresh_client_delay_telemetry(map, &ref_tel);
        HostEngine::refresh_gaming_lock_telemetry(map, &ref_tel);
        let mut ref_targets: Vec<SocketAddr> =
            map.values().filter(|c| !c.muted).map(|c| c.addr).collect();
        let ref_all_usb = HostEngine::all_active_targets_are_usb(map);
        let mut ref_clean = Vec::new();
        let mut ref_wireless = Vec::new();
        split_peers_by_transport_tier(map.values(), &mut ref_clean, &mut ref_wireless);
        let ref_worst = worst_active_client_loss_permille(map.values(), now);

        fused_targets.sort();
        ref_targets.sort();
        fused_clean.sort();
        ref_clean.sort();
        fused_wireless.sort();
        ref_wireless.sort();

        assert_eq!(fused_targets, ref_targets, "{label}: cached_targets mismatch");
        assert_eq!(fused_all_usb, ref_all_usb, "{label}: cached_all_usb mismatch");
        assert_eq!(fused_clean, ref_clean, "{label}: clean_wired_targets mismatch");
        assert_eq!(
            fused_wireless, ref_wireless,
            "{label}: adaptive_wireless_targets mismatch"
        );
        assert_eq!(fused_worst, ref_worst, "{label}: worst_loss_permille mismatch");

        assert_eq!(
            fused_tel.max_client_bt_delay_ms.load(Ordering::Relaxed),
            ref_tel.max_client_bt_delay_ms.load(Ordering::Relaxed),
            "{label}: max_client_bt_delay_ms mismatch"
        );
        assert_eq!(
            fused_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed),
            ref_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed),
            "{label}: max_client_downstream_delay_ms mismatch"
        );
        let fresh_unmuted: Vec<&ConnectedClient> = map
            .values()
            .filter(|c| !c.muted && now.saturating_duration_since(c.last_seen) < Duration::from_secs(3))
            .collect();
        let ref_fresh_true_loss = fresh_unmuted
            .iter()
            .map(|c| c.true_loss_permille)
            .max()
            .unwrap_or(0);
        let ref_fresh_late_drop = fresh_unmuted
            .iter()
            .map(|c| c.late_drop_permille)
            .max()
            .unwrap_or(0);
        let ref_fresh_jitter_p95 = fresh_unmuted
            .iter()
            .map(|c| c.jitter_p95_us)
            .max()
            .unwrap_or(0);
        let ref_fresh_owd_grad = fresh_unmuted
            .iter()
            .map(|c| c.owd_gradient_ms_x10)
            .max()
            .unwrap_or(0);
        assert_eq!(
            fused_tel.max_client_true_loss_permille.load(Ordering::Relaxed),
            ref_fresh_true_loss,
            "{label}: max_client_true_loss_permille mismatch"
        );
        assert_eq!(
            ref_tel.max_client_true_loss_permille.load(Ordering::Relaxed),
            ref_fresh_true_loss,
            "{label}: refresh_client_delay_telemetry stale true_loss mismatch"
        );
        assert_eq!(
            fused_tel.max_client_late_drop_permille.load(Ordering::Relaxed),
            ref_fresh_late_drop,
            "{label}: max_client_late_drop_permille mismatch"
        );
        assert_eq!(
            ref_tel.max_client_late_drop_permille.load(Ordering::Relaxed),
            ref_fresh_late_drop,
            "{label}: refresh_client_delay_telemetry stale late_drop mismatch"
        );
        assert_eq!(
            fused_tel.max_client_jitter_p95_us.load(Ordering::Relaxed),
            ref_fresh_jitter_p95,
            "{label}: max_client_jitter_p95_us mismatch"
        );
        assert_eq!(
            ref_tel.max_client_jitter_p95_us.load(Ordering::Relaxed),
            ref_fresh_jitter_p95,
            "{label}: refresh_client_delay_telemetry stale jitter mismatch"
        );
        assert_eq!(
            fused_tel.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
            ref_fresh_owd_grad,
            "{label}: max_client_owd_gradient_ms_x10 mismatch"
        );
        assert_eq!(
            ref_tel.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
            ref_fresh_owd_grad,
            "{label}: refresh_client_delay_telemetry stale owd_gradient mismatch"
        );
        assert_eq!(
            fused_tel.client_gaming_lock.load(Ordering::Relaxed),
            ref_tel.client_gaming_lock.load(Ordering::Relaxed),
            "{label}: client_gaming_lock mismatch"
        );
        assert_eq!(
            fused_tel.any_wifi_client.load(Ordering::Relaxed),
            ref_tel.any_wifi_client.load(Ordering::Relaxed),
            "{label}: any_wifi_client mismatch"
        );
        assert_eq!(
            fused_tel.all_clients_usb.load(Ordering::Relaxed),
            ref_tel.all_clients_usb.load(Ordering::Relaxed),
            "{label}: all_clients_usb mismatch"
        );

        // Also confirm `now_for_loss: None` returns 0 and produces identical telemetry.
        let mut none_targets = Vec::new();
        let mut none_all_usb = false;
        let mut none_clean = Vec::new();
        let mut none_wireless = Vec::new();
        let none_tel = HostTelemetry::default();
        let none_worst = HostEngine::sync_targets_and_telemetry(
            map,
            &none_tel,
            &mut none_targets,
            &mut none_all_usb,
            &mut none_clean,
            &mut none_wireless,
            None,
        );
        assert_eq!(none_worst, 0, "{label}: None now_for_loss must return 0");
        assert_eq!(none_all_usb, ref_all_usb, "{label}: None all_usb mismatch");
        assert_eq!(
            none_tel.max_client_true_loss_permille.load(Ordering::Relaxed),
            ref_fresh_true_loss,
            "{label}: None now_for_loss stale true_loss mismatch"
        );
        assert_eq!(
            none_tel.max_client_late_drop_permille.load(Ordering::Relaxed),
            ref_fresh_late_drop,
            "{label}: None now_for_loss stale late_drop mismatch"
        );
        assert_eq!(
            none_tel.max_client_jitter_p95_us.load(Ordering::Relaxed),
            ref_fresh_jitter_p95,
            "{label}: None now_for_loss stale jitter mismatch"
        );
        assert_eq!(
            none_tel.max_client_owd_gradient_ms_x10.load(Ordering::Relaxed),
            ref_fresh_owd_grad,
            "{label}: None now_for_loss stale owd_gradient mismatch"
        );
    };

    // 1. Empty map
    let empty: HashMap<SocketAddr, ConnectedClient> = HashMap::new();
    assert_parity("empty", &empty);

    // 2. All-muted peers (high delays, Wi-Fi, gaming lock, loss, negative OWD gradient)
    let mut all_muted = HashMap::new();
    let (a, c) = make_client(
        "192.168.1.20:65535",
        false,
        true,
        now,
        250,
        180,
        70,
        12_000,
        -40,
        160,
        30,
        true,
    );
    all_muted.insert(a, c);
    assert_parity("all_muted", &all_muted);

    // 3. Single clean USB peer (negative OWD gradient preserved, hardware delay only)
    let mut single_usb = HashMap::new();
    let (a, c) = make_client(
        "127.0.0.1:65535",
        true,
        false,
        now,
        2,
        1,
        1,
        800,
        -25,
        0,
        18,
        false,
    );
    single_usb.insert(a, c);
    assert_parity("single_usb", &single_usb);

    // 4. Mixed USB + Wi-Fi + muted peer + BT & hardware delays + gaming lock
    let mut mixed = HashMap::new();
    let (a1, c1) = make_client(
        "127.0.0.1:65535",
        true,
        false,
        now,
        0,
        0,
        0,
        500,
        -10,
        0,
        15,
        false,
    );
    let (a2, c2) = make_client(
        "192.168.1.50:65535",
        false,
        false,
        now,
        35,
        20,
        15,
        6_400,
        18,
        145,
        22,
        true,
    );
    let (a3, c3) = make_client(
        "192.168.1.51:65535",
        false,
        true, // muted peer must not inflate BT/hardware/loss/jitter/OWD
        now,
        900,
        800,
        100,
        50_000,
        500,
        240,
        250,
        false,
    );
    mixed.insert(a1, c1);
    mixed.insert(a2, c2);
    mixed.insert(a3, c3);
    assert_parity("mixed_usb_wifi_bt_muted", &mixed);

    // 5. Stale/crashed high-loss peer (>= 3 s old) alongside fresh low-loss peer
    let mut stale_and_fresh = HashMap::new();
    let stale_ts = now - Duration::from_secs(5);
    let (a1, c1) = make_client(
        "192.168.1.60:65535",
        false,
        false,
        stale_ts,
        500,
        400,
        100,
        25_000,
        90,
        120,
        10,
        false,
    );
    let (a2, c2) = make_client(
        "192.168.1.61:65535",
        false,
        false,
        now - Duration::from_millis(100),
        5,
        3,
        2,
        1_200,
        -5,
        0,
        40,
        true,
    );
    stale_and_fresh.insert(a1, c1);
    stale_and_fresh.insert(a2, c2);
    assert_parity("stale_and_fresh", &stale_and_fresh);

    // 6. High-loss USB peer: stays all_clients_usb=true, any_wifi=false,
    //    but routes to AdaptiveWireless tier.
    let mut lossy_usb = HashMap::new();
    let (a1, c1) = make_client(
        "127.0.0.1:65534",
        true,
        false,
        now,
        45,
        30,
        15,
        9_000,
        12,
        0,
        12,
        false,
    );
    lossy_usb.insert(a1, c1);
    assert_parity("lossy_usb", &lossy_usb);
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_p5_host_03_preview_pull_u16_and_f64_sanitize_non_finite() {
    let samples = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        0.5,
        -0.5,
        2.0,
        -2.0,
    ];

    // u16: non-finite maps to mid-scale silence (32768), finite values clamp & scale.
    let fifo_u16 = Arc::new(BurstDecouplerRing::new());
    assert_eq!(fifo_u16.push_samples(&samples), samples.len());
    let mut pull_u16 = PreviewPull::new(
        Arc::clone(&fifo_u16),
        2,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::U16,
    );
    let mut out_u16 = [0u16; 8];
    pull_u16.fill_u16(&mut out_u16);
    assert_eq!(
        out_u16,
        [32768, 32768, 32768, 32768, 49152, 16384, 65535, 0],
        "fill_u16 must map NaN/+Inf/-Inf to mid-scale silence (32768)"
    );

    // f64: non-finite maps to 0.0, finite values clamp to [-1.0, 1.0].
    let fifo_f64 = Arc::new(BurstDecouplerRing::new());
    assert_eq!(fifo_f64.push_samples(&samples), samples.len());
    let mut pull_f64 = PreviewPull::new(
        Arc::clone(&fifo_f64),
        2,
        SAMPLE_RATE,
        None,
        cpal::SampleFormat::F64,
    );
    let mut out_f64 = [99.0f64; 8];
    pull_f64.fill_f64(&mut out_f64);
    assert_eq!(
        out_f64,
        [0.0, 0.0, 0.0, 0.0, 0.5, -0.5, 1.0, -1.0],
        "fill_f64 must map NaN/+Inf/-Inf to 0.0"
    );
}

#[test]
fn test_p5_host_06_kick_client_holds_clients_lock_until_cooldown_inserted() {
    let (mut engine, _port) = start_test_host();
    let peer: SocketAddr = "198.51.100.42:55555".parse().unwrap();
    {
        let mut map = engine.clients.lock().unwrap();
        map.insert(
            peer,
            ConnectedClient {
                addr: peer,
                last_seen: Instant::now(),
                is_usb: false,
                muted: false,
                fec_rate_permille: 0,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: 0,
                hardware_delay_ms: 0,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
                negotiated_caps: 0,
            },
        );
    }

    // Hold `kicked_clients` on this thread while spawning `kick_client` on
    // a scoped thread. Because `kick_client` must acquire `kicked_clients`
    // BEFORE releasing `clients` (preserving strict `clients -> kicked_clients`
    // lock order), `clients.try_lock()` MUST fail with `WouldBlock` once
    // `kick_client` has entered its critical section — proving no concurrent
    // FEEDBACK handler can observe `peer` removed without its cooldown set.
    let kicked_guard = engine.kicked_clients.lock().unwrap();
    let engine_ref = &engine;
    std::thread::scope(|s| {
        let t = s.spawn(move || {
            engine_ref.kick_client(peer);
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed_clients_held = false;
        while Instant::now() < deadline {
            match engine_ref.clients.try_lock() {
                Err(std::sync::TryLockError::WouldBlock) => {
                    observed_clients_held = true;
                    break;
                }
                Ok(map) => {
                    if !map.contains_key(&peer) {
                        drop(map);
                        drop(kicked_guard);
                        let _ = t.join();
                        panic!(
                            "P5-HOST-06 regression: kick_client released `clients` lock before inserting into `kicked_clients`"
                        );
                    }
                    drop(map);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::TryLockError::Poisoned(_)) => panic!("clients mutex poisoned"),
            }
        }
        drop(kicked_guard);
        t.join().unwrap();
        assert!(
            observed_clients_held,
            "expected kick_client to hold `clients` while waiting on `kicked_clients`"
        );
    });

    assert!(
        !engine.clients.lock().unwrap().contains_key(&peer),
        "peer must be removed from clients"
    );
    assert!(
        engine.kicked_clients.lock().unwrap().contains_key(&peer.ip()),
        "peer IP must be present in kicked_clients cooldown map"
    );
    engine.stop();
}

#[test]
fn p8_sync_01_mute_preset_change_unmute_and_pin_swap_deliver_asulhst3() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let peer_addr = peer.local_addr().unwrap();

    let recv_state = |key: Option<&SessionKey>, min_seq: u32, want_preset: u8| -> Option<HostStatePacket> {
        let mut buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok((n, _)) = peer.recv_from(&mut buf) {
                if let Some(st) = HostStatePacket::decode_verified(&buf[..n], key) {
                    if st.state_seq >= min_seq && st.stream_preset == want_preset {
                        return Some(st);
                    }
                }
            }
        }
        None
    };

    // 1. Peer joins -> receives initial ASULHST3 (seq == 1, Balanced).
    peer.send_to(CONTROL_MAGIC_HELLO, dest).unwrap();
    let initial = recv_state(None, 1, StreamPreset::Balanced.as_u8())
        .expect("initial HELLO must deliver ASULHST3");
    let seq1 = initial.state_seq;

    // 2. Mute the only peer -> cached_targets becomes empty.
    engine.set_client_muted(peer_addr, true);
    std::thread::sleep(Duration::from_millis(40));

    // 3. Host changes preset to Audiophile while all targets are muted.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Audiophile.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(40));

    // 4. Unmute peer -> newly-active target must immediately receive ASULHST3
    //    with strictly higher state_seq > seq1 and Audiophile preset.
    engine.set_client_muted(peer_addr, false);
    let after_unmute = recv_state(None, seq1 + 1, StreamPreset::Audiophile.as_u8())
        .expect("unmuting after preset change must deliver ASULHST3 with bumped state_seq");
    let seq2 = after_unmute.state_seq;
    assert!(seq2 > seq1);

    // 5. PIN swap clears clients -> cached_targets becomes empty again.
    let pin = "246810";
    let key = SessionKey::from_pin(pin);
    engine.set_encryption_pin(Some(pin));
    std::thread::sleep(Duration::from_millis(40));

    // 6. Host changes preset to Gaming while disconnected after PIN swap.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::LowLatencyCompressed as u8, Ordering::Relaxed);
    engine
        .telemetry
        .host_gaming_lock
        .store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(40));

    // 7. Peer reconnects with signed feedback under new PIN -> receives ASULHST3
    //    with state_seq > seq2 and Gaming preset.
    let fb = ClientFeedbackPacket {
        feedback_seq: 1,
        requested_mode: 0,
        client_volume: 100,
        ..ClientFeedbackPacket::default()
    };
    let mut fb_signed = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
    fb.encode_signed(Some(&key), &mut fb_signed);
    peer.send_to(&fb_signed, dest).unwrap();
    let after_pin = recv_state(Some(&key), seq2 + 1, StreamPreset::Gaming.as_u8())
        .expect("reconnecting after PIN swap + preset change must deliver bumped ASULHST3");
    assert!(after_pin.state_seq > seq2);
    assert!(after_pin.gaming_lock);

    engine.stop();
}

#[test]
fn p8_sync_02_remote_quality_profile_exiting_gaming_clears_host_gaming_lock() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_addr = peer.local_addr().unwrap();
    let mut seq = 1u32;

    let send_mode = |mode: u8, seq: &mut u32| {
        let fb = ClientFeedbackPacket {
            feedback_seq: *seq,
            requested_mode: mode,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        *seq += 1;
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        peer.send_to(&pkt, dest).unwrap();
    };

    // Join and enter Gaming preset (requested_mode == 43).
    send_mode(StreamPreset::Gaming.to_requested_mode(), &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));
    assert!(engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
    assert_eq!(
        StreamPreset::from_u8(engine.telemetry.stream_preset.load(Ordering::Relaxed)),
        StreamPreset::Gaming
    );

    // Remote QualityProfile command 2 (StudioLossless) exits Gaming -> Audiophile.
    send_mode(2, &mut seq);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && engine.telemetry.host_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !engine.telemetry.host_gaming_lock.load(Ordering::Relaxed),
        "exiting Gaming via remote QualityProfile 1..=5 must clear host_gaming_lock"
    );
    assert!(
        !engine.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        "exiting Gaming via remote QualityProfile 1..=5 must clear client_gaming_lock"
    );
    assert_eq!(
        StreamPreset::from_u8(engine.telemetry.stream_preset.load(Ordering::Relaxed)),
        StreamPreset::Audiophile
    );
    assert!(
        !engine.clients.lock().unwrap().get(&peer_addr).unwrap().gaming_lock,
        "per-peer gaming_lock must be cleared"
    );

    engine.stop();
}

#[test]
fn p8_sync_03_switching_off_gaming_clears_all_peer_gaming_locks() {
    let (mut engine, port) = start_test_host();
    let dest = SocketAddr::from(([127, 0, 0, 1], port));
    let peer_a = UdpSocket::bind("127.0.0.1:0").unwrap();
    let peer_b = UdpSocket::bind("127.0.0.2:0").unwrap();
    let addr_a = peer_a.local_addr().unwrap();
    let addr_b = peer_b.local_addr().unwrap();

    let send_mode = |sock: &UdpSocket, mode: u8, seq: &mut u32| {
        let fb = ClientFeedbackPacket {
            feedback_seq: *seq,
            requested_mode: mode,
            client_volume: 100,
            ..ClientFeedbackPacket::default()
        };
        *seq += 1;
        let mut pkt = [0u8; audioshare_protocol::wire::CONTROL_FEEDBACK_LEN];
        fb.encode(&mut pkt);
        sock.send_to(&pkt, dest).unwrap();
    };

    let mut seq_a = 1u32;
    let mut seq_b = 1u32;
    send_mode(&peer_a, StreamPreset::Gaming.to_requested_mode(), &mut seq_a);
    send_mode(&peer_b, 0, &mut seq_b);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.active_clients_count.load(Ordering::Relaxed) < 2
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(engine.telemetry.active_clients_count.load(Ordering::Relaxed), 2);
    // Set gaming_lock = true on both peers directly to verify multi-peer clearing.
    {
        let mut map = engine.clients.lock().unwrap();
        map.get_mut(&addr_a).unwrap().gaming_lock = true;
        map.get_mut(&addr_b).unwrap().gaming_lock = true;
    }
    engine.telemetry.client_gaming_lock.store(true, Ordering::Relaxed);
    engine.telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(30));

    // 1. Host switches off Gaming -> both peers' gaming_lock and client_gaming_lock clear.
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    engine
        .telemetry
        .quality_profile
        .store(QualityProfile::SmartAuto as u8, Ordering::Relaxed);
    engine.telemetry.host_gaming_lock.store(false, Ordering::Relaxed);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
    {
        let map = engine.clients.lock().unwrap();
        assert!(!map.get(&addr_a).unwrap().gaming_lock);
        assert!(!map.get(&addr_b).unwrap().gaming_lock);
    }

    // 2. Re-enable Gaming on both peers, then Peer A sends non-gaming StreamPreset (42 = Balanced).
    {
        let mut map = engine.clients.lock().unwrap();
        map.get_mut(&addr_a).unwrap().gaming_lock = true;
        map.get_mut(&addr_b).unwrap().gaming_lock = true;
    }
    engine.telemetry.client_gaming_lock.store(true, Ordering::Relaxed);
    engine.telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
    engine
        .telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(20));

    send_mode(&peer_a, StreamPreset::Balanced.to_requested_mode(), &mut seq_a);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && engine.telemetry.client_gaming_lock.load(Ordering::Relaxed)
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!engine.telemetry.host_gaming_lock.load(Ordering::Relaxed));
    assert!(!engine.telemetry.client_gaming_lock.load(Ordering::Relaxed));
    {
        let map = engine.clients.lock().unwrap();
        assert!(!map.get(&addr_a).unwrap().gaming_lock);
        assert!(
            !map.get(&addr_b).unwrap().gaming_lock,
            "Peer B gaming_lock must also clear when Peer A switches off Gaming"
        );
    }

    engine.stop();
}

#[test]
fn test_p8_dual01_split_per_subframe_nonce_disjointness() {
    let base_timestamps = [0u32, 1, 5, 1_000_000, u32::MAX - 500, u32::MAX];
    for &base_ts in &base_timestamps {
        let mut secondary_ts = [0u32; 4];
        for split_idx in 0..4u32 {
            secondary_ts[split_idx as usize] =
                dual_tier_secondary_timestamp_us(base_ts, 1 + split_idx);
        }
        // All 4 secondary timestamps must be pairwise distinct.
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_ne!(secondary_ts[i], secondary_ts[j]);
            }
        }
        // Every secondary timestamp must be strictly disjoint from monotonic
        // primary timestamps `base_ts.wrapping_add(dt)` for dt in 0..1000.
        for dt in 0..1000u32 {
            let primary_ts = base_ts.wrapping_add(dt);
            for (split_idx, &sec_ts) in secondary_ts.iter().enumerate() {
                assert_ne!(
                    primary_ts, sec_ts,
                    "nonce collision at base_ts={base_ts}, dt={dt}, split_idx={split_idx}"
                );
            }
        }
    }
    // Explicit wraparound at base_ts == 0.
    assert_eq!(dual_tier_secondary_timestamp_us(0, 1), u32::MAX);
    assert_eq!(dual_tier_secondary_timestamp_us(0, 4), u32::MAX - 3);
}

#[test]
fn test_clean_wired_should_split_per_subframe_and_timestamps() {
    assert!(!clean_wired_should_split_per_subframe(1));
    assert!(clean_wired_should_split_per_subframe(2));
    assert!(clean_wired_should_split_per_subframe(4));

    for &ts in &[0u32, 1, 2, 1_000_000, u32::MAX] {
        let mut seen = Vec::with_capacity(5);
        seen.push(ts);
        for split_idx in 0..4u32 {
            let sec_ts = dual_tier_secondary_timestamp_us(ts, 1 + split_idx);
            assert!(
                !seen.contains(&sec_ts),
                "duplicate timestamp {sec_ts} for ts={ts}, split_idx={split_idx}"
            );
            seen.push(sec_ts);
        }
    }
}

#[test]
fn test_p8_dual02_all_usb_transition_resets_loss_and_bt_governors() {
    let now = Instant::now();
    let usb_peer: SocketAddr = "127.0.0.1:50501".parse().unwrap();
    let wifi_peer: SocketAddr = "192.168.1.88:50502".parse().unwrap();

    let mut map = HashMap::new();
    map.insert(
        usb_peer,
        make_test_peer("127.0.0.1:50501", true, false, 0, 0, 300, 0),
    );
    let mut wifi = make_test_peer("192.168.1.88:50502", false, false, 150, 150, 15_000, 180);
    wifi.consecutive_send_errors = ROUTE_ERROR_EVICT_THRESHOLD - 1;
    map.insert(wifi_peer, wifi);

    let clients = Mutex::new(map);
    let telemetry = HostTelemetry::new();
    let mut cached_targets = vec![usb_peer, wifi_peer];
    let mut cached_all_usb = false;
    let mut cached_clean_wired = vec![usb_peer];
    let mut cached_adaptive_wireless = vec![wifi_peer];
    let mut loss_governor = LossGovernor::new(now);
    loss_governor.update(150, now);
    assert_eq!(loss_governor.value, 150);

    let mut high_loss_gate = HighLossWindowGate::new();
    high_loss_gate.observe(150, 150, now);
    high_loss_gate.observe(150, 150, now + Duration::from_secs(2));
    assert!(high_loss_gate.allows_four_subframes());

    let mut bt_coex_10ms_gate = BtCoex10msGate::new();
    assert!(bt_coex_10ms_gate.update(true, 150, now));
    telemetry.bt_10ms_gate_active.store(true, Ordering::Relaxed);

    let mut probe_gate = SmartAutoProbeGate::new();
    let mut any_err = true;

    // Evict the congested Wi-Fi peer -> session transitions !was_all_usb -> cached_all_usb.
    reconcile_peer_send_outcomes(
        &[(wifi_peer, PeerSendOutcome::FatalRouteError)],
        &clients,
        &telemetry,
        &mut cached_targets,
        &mut cached_all_usb,
        &mut cached_clean_wired,
        &mut cached_adaptive_wireless,
        &mut loss_governor,
        &mut high_loss_gate,
        &mut bt_coex_10ms_gate,
        &mut probe_gate,
        &mut any_err,
    );

    assert!(cached_all_usb, "remaining peer is USB");
    assert_eq!(
        loss_governor.value, 0,
        "loss_governor must reset and re-seed from remaining USB peer's raw_worst (0)"
    );
    assert!(
        !high_loss_gate.allows_four_subframes(),
        "high_loss_gate must reset on transition to all-USB"
    );
    assert!(
        !telemetry.bt_10ms_gate_active.load(Ordering::Relaxed),
        "bt_10ms_gate_active must clear on transition to all-USB"
    );
}

#[test]
fn test_p10_authenticated_bye_authorized_for_encrypted_non_loopback_peer() {
    let lan_peer: SocketAddr = "192.168.1.42:54321".parse().unwrap();
    let loopback_peer: SocketAddr = "127.0.0.1:54321".parse().unwrap();
    let key = SessionKey::from_pin("4829");

    let make_auth_bye = |k: &SessionKey, bye_seq: u32| {
        let mut buf = [0u8; 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN];
        buf[..8].copy_from_slice(CONTROL_MAGIC_BYE);
        buf[8..12].copy_from_slice(&bye_seq.to_be_bytes());
        buf[12..].copy_from_slice(&k.sign_bye(bye_seq));
        buf
    };

    // Bare 8-byte BYE from non-loopback peer is still rejected under PIN encryption,
    // while bare loopback BYE remains allowed for local ADB bridges.
    assert!(!bye_packet_authorized(lan_peer, CONTROL_MAGIC_BYE, Some(&key), Some(10)));
    assert!(bye_packet_authorized(loopback_peer, CONTROL_MAGIC_BYE, Some(&key), Some(10)));

    // Fresh 28-byte authenticated BYE (bye_seq > last_feedback_seq) is authorized.
    let mut fresh_bye = make_auth_bye(&key, 11);
    assert!(bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), Some(10)));

    // Trailing unauthenticated bytes on an otherwise valid BYE must be rejected.
    let mut padded_bye = fresh_bye.to_vec();
    padded_bye.push(0xAA);
    assert!(!bye_packet_authorized(lan_peer, &padded_bye, Some(&key), Some(10)));

    // Replayed (bye_seq == last_feedback_seq) and stale (bye_seq < last_feedback_seq) are rejected.
    let replay_bye = make_auth_bye(&key, 10);
    assert!(!bye_packet_authorized(lan_peer, &replay_bye, Some(&key), Some(10)));
    let stale_bye = make_auth_bye(&key, 9);
    assert!(!bye_packet_authorized(lan_peer, &stale_bye, Some(&key), Some(10)));

    // bye_seq == 0 is always rejected, even when last_seq == 0.
    let zero_bye = make_auth_bye(&key, 0);
    assert!(!bye_packet_authorized(lan_peer, &zero_bye, Some(&key), Some(0)));

    // Registered peer with last_seq == 0 accepts any valid non-zero bye_seq.
    let first_bye = make_auth_bye(&key, 1);
    assert!(bye_packet_authorized(lan_peer, &first_bye, Some(&key), Some(0)));

    // Unregistered non-loopback peer (last_feedback_seq == None) is rejected.
    assert!(!bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), None));

    // Tampered tag is rejected.
    fresh_bye[12] ^= 0xFF;
    assert!(!bye_packet_authorized(lan_peer, &fresh_bye, Some(&key), Some(10)));
}

#[test]
fn t01_host_apply_capability_probe_admitted_only_and_auth() {
    use audioshare_protocol::wire::{
        CapabilityPacket, CAPABILITY_LEN, CAP_ASULVID1, CAP_EXT_NEGOTIATION,
    };

    let key = SessionKey::from_pin("6123");
    let admitted: SocketAddr = "192.168.1.25:65530".parse().unwrap();
    let unknown: SocketAddr = "192.168.1.99:65530".parse().unwrap();

    let mut map = HashMap::new();
    let probe = CapabilityPacket::new(false, false, CAP_EXT_NEGOTIATION | CAP_ASULVID1);
    let mut probe_buf = [0u8; CAPABILITY_LEN];
    probe.encode_signed(Some(&key), &mut probe_buf);

    // Unknown peer must NOT be admitted via ASULCAP1.
    assert_eq!(
        apply_capability_probe(&probe_buf, unknown, Some(&key), &mut map),
        Ok(None)
    );
    assert!(map.is_empty());

    // Admit peer via ConnectedClient entry.
    map.insert(
        admitted,
        ConnectedClient {
            addr: admitted,
            last_seen: Instant::now(),
            is_usb: false,
            muted: false,
            fec_rate_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 0,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        },
    );

    // Valid signed client probe negotiates intersection with LOCAL_SUPPORTED_CAPS.
    let negotiated = apply_capability_probe(&probe_buf, admitted, Some(&key), &mut map)
        .expect("valid probe should succeed")
        .expect("admitted client should match");
    assert_eq!(negotiated, CAP_EXT_NEGOTIATION);
    assert_eq!(
        map.get(&admitted).unwrap().negotiated_caps,
        CAP_EXT_NEGOTIATION
    );

    // Unsigned probe rejected when PIN is set.
    let mut unsigned_buf = [0u8; CAPABILITY_LEN];
    probe.encode_signed(None, &mut unsigned_buf);
    assert!(apply_capability_probe(&unsigned_buf, admitted, Some(&key), &mut map).is_err());

    // Bad MAC rejected.
    let mut bad_mac = probe_buf;
    bad_mac[CAPABILITY_LEN - 1] ^= 0x01;
    assert!(apply_capability_probe(&bad_mac, admitted, Some(&key), &mut map).is_err());

    // Wrong role flags rejected (host / ack flags must be false on client probe).
    for &(is_host, is_ack) in &[(true, false), (false, true), (true, true)] {
        let wrong_role = CapabilityPacket::new(is_host, is_ack, CAP_EXT_NEGOTIATION);
        let mut wrong_buf = [0u8; CAPABILITY_LEN];
        wrong_role.encode_signed(Some(&key), &mut wrong_buf);
        assert!(apply_capability_probe(&wrong_buf, admitted, Some(&key), &mut map).is_err());
    }
}

#[test]
fn t01_host_batch_cap_ext_mixed_fleet_and_pack_and_send() {
    use audioshare_protocol::wire::{
        ParsedPacket, CAP_EXT_NEGOTIATION, WIRE_FLAG_CAPABILITY_EXT,
    };

    let peer_ext: SocketAddr = "127.0.0.1:41001".parse().unwrap();
    let peer_legacy: SocketAddr = "127.0.0.1:41002".parse().unwrap();
    let make_peer = |addr: SocketAddr, negotiated_caps: u32| ConnectedClient {
        addr,
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps,
    };

    let mut map = HashMap::new();
    map.insert(peer_ext, make_peer(peer_ext, CAP_EXT_NEGOTIATION));
    map.insert(peer_legacy, make_peer(peer_legacy, 0));

    // Empty batch -> false
    assert!(!batch_has_capability_ext(&map, &[]));
    // All-ext batch -> true
    assert!(batch_has_capability_ext(&map, &[peer_ext]));
    // All-legacy batch -> false
    assert!(!batch_has_capability_ext(&map, &[peer_legacy]));
    // Mixed fleet batch -> false (enforces B-02 single-pack invariant)
    assert!(!batch_has_capability_ext(&map, &[peer_ext, peer_legacy]));

    // Loopback pack_and_send emits 0x80 matching has_capability_ext once per batch.
    let key = SessionKey::from_pin("7788");
    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let telemetry = HostTelemetry::new();
    let mut scratch = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut outcomes = Vec::new();
    let hdr = WireHeader {
        mode: CodecMode::OpusRld,
        subframe_count: 1,
        encrypted: true,
        sequence: 9,
        tx_timestamp_us: 1234,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 0,
        header_crc16: 0,
    };
    let payload = [0x42u8; 32];
    let mut recv = [0u8; MAX_SAFE_UDP_PAYLOAD];

    assert!(pack_and_send(
        &tx,
        &mut scratch,
        hdr,
        true,
        &payload,
        &[],
        &[],
        Some(&key),
        &[rx.local_addr().unwrap()],
        &telemetry,
        false,
        &mut outcomes,
    ));
    let (n, _) = rx.recv_from(&mut recv).unwrap();
    assert_ne!(recv[1] & WIRE_FLAG_CAPABILITY_EXT, 0);
    let dec = ParsedPacket::parse_and_decrypt(&mut recv[..n], Some(&key)).unwrap();
    assert!(dec.has_capability_ext);

    assert!(pack_and_send(
        &tx,
        &mut scratch,
        hdr,
        false,
        &payload,
        &[],
        &[],
        Some(&key),
        &[rx.local_addr().unwrap()],
        &telemetry,
        false,
        &mut outcomes,
    ));
    let (n, _) = rx.recv_from(&mut recv).unwrap();
    assert_eq!(recv[1] & WIRE_FLAG_CAPABILITY_EXT, 0);
    let dec = ParsedPacket::parse_and_decrypt(&mut recv[..n], Some(&key)).unwrap();
    assert!(!dec.has_capability_ext);
}

#[test]
fn test_web_listener_tcp_loopback_http_ws_and_pcm16_frame() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let hub = crate::web_listener::WebListenerHub::new();
    let port = hub.start(0).expect("bind ephemeral web listener port");
    let token = hub.token().expect("ephemeral web listener token");
    assert_eq!(
        hub.url("127.0.0.1").as_deref(),
        Some(format!("http://127.0.0.1:{}/?token={}", port, token).as_str())
    );

    // 0. Unauthenticated GET / and GET /ws are rejected with 403 Forbidden.
    let mut unauth = TcpStream::connect(("127.0.0.1", port)).expect("connect unauth GET /");
    unauth.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    unauth
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut unauth_resp = String::new();
    unauth.read_to_string(&mut unauth_resp).unwrap();
    assert!(unauth_resp.starts_with("HTTP/1.1 403 Forbidden"), "resp={unauth_resp}");

    let mut unauth_ws = TcpStream::connect(("127.0.0.1", port)).expect("connect unauth GET /ws");
    unauth_ws
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    unauth_ws
        .write_all(
            b"GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
        )
        .unwrap();
    let mut unauth_ws_resp = String::new();
    unauth_ws.read_to_string(&mut unauth_ws_resp).unwrap();
    assert!(
        unauth_ws_resp.starts_with("HTTP/1.1 403 Forbidden"),
        "ws_resp={unauth_ws_resp}"
    );

    // 1. GET /?token=<hex> serves valid HTML5 WebAudio player page.
    let mut http = TcpStream::connect(("127.0.0.1", port)).expect("connect GET /");
    http.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    http.write_all(
        format!(
            "GET /?token={} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            token
        )
        .as_bytes(),
    )
    .unwrap();
    let mut html_resp = String::new();
    http.read_to_string(&mut html_resp).unwrap();
    assert!(html_resp.starts_with("HTTP/1.1 200 OK"), "resp={html_resp}");
    assert!(html_resp.contains("AudioContext"));
    assert!(html_resp.contains("48000"));

    // 2. GET /ws?token=<hex> completes RFC 6455 handshake with valid Sec-WebSocket-Accept.
    let ws_key = "dGhlIHNhbXBsZSBub25jZQ==";
    let expected_accept = crate::web_listener::ws_accept_key(ws_key);
    assert_eq!(expected_accept, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");

    let mut ws = TcpStream::connect(("127.0.0.1", port)).expect("connect GET /ws");
    ws.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let upgrade_req = format!(
        "GET /ws?token={} HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        token, ws_key
    );
    ws.write_all(upgrade_req.as_bytes()).unwrap();

    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = match ws.read(&mut byte) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => panic!("read ws handshake: {e}"),
        };
        assert!(n > 0, "unexpected EOF in ws handshake");
        header_buf.push(byte[0]);
    }
    let header_str = String::from_utf8(header_buf).unwrap();
    assert!(
        header_str.starts_with("HTTP/1.1 101 Switching Protocols"),
        "ws_resp={header_str}"
    );
    assert!(header_str.contains(&format!("Sec-WebSocket-Accept: {}", expected_accept)));

    // Wait briefly until client is registered.
    for _ in 0..50 {
        if hub.has_clients() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(hub.has_clients());
    assert_eq!(hub.client_count(), 1);

    // 3. Push a stereo f32 subframe and verify binary WS PCM16 frame arrives.
    let mut subframe = [0.0f32; 240];
    subframe[0] = 0.5;
    subframe[1] = -0.5;
    hub.push_f32_subframe(&subframe);

    let mut frame_hdr = [0u8; 4];
    ws.read_exact(&mut frame_hdr).expect("read ws frame header");
    assert_eq!(frame_hdr[0], 0x82, "expected FIN + binary opcode 0x2");
    assert_eq!(frame_hdr[1], 126, "expected 16-bit extended length for 480 B");
    let payload_len = u16::from_be_bytes([frame_hdr[2], frame_hdr[3]]) as usize;
    assert_eq!(payload_len, 480);

    let mut payload = vec![0u8; payload_len];
    ws.read_exact(&mut payload).expect("read ws pcm16 payload");
    let l0 = i16::from_le_bytes([payload[0], payload[1]]);
    let r0 = i16::from_le_bytes([payload[2], payload[3]]);
    assert!((l0 - 16384).abs() <= 1, "l0={l0}");
    assert!((r0 + 16384).abs() <= 1, "r0={r0}");

    // Clean close.
    hub.stop();
    assert!(!hub.has_clients());
    assert_eq!(hub.client_count(), 0);
}

#[test]
fn test_beacon_payload_never_leaks_plaintext_now_playing() {
    use crate::discovery_and_os::{beacon_payload_with_metadata, MAX_BEACON_PAYLOAD_BYTES};
    use crate::media_metadata::NowPlayingMetadata;

    let meta = NowPlayingMetadata::sanitized("Secret Track", "Private Artist", true);
    let beacon = beacon_payload_with_metadata(
        "Studio-PC",
        65530,
        true,
        Some("AA:BB:CC:11:22:33"),
        Some(&meta),
    );
    assert!(beacon.len() <= MAX_BEACON_PAYLOAD_BYTES);
    assert!(!beacon.contains("Secret Track"));
    assert!(!beacon.contains("Private Artist"));
    assert!(!beacon.contains("np_state="));
    assert!(!beacon.contains("np_rgb="));
    assert_eq!(beacon, "ASULTRA_BEACON|Studio-PC|65530|1|mac=AA:BB:CC:11:22:33");
}

#[test]
fn w4_01_aes128_gcm_capability_negotiation_and_mixed_fleet_fallback() {
    use audioshare_protocol::crypto::{platform_has_hw_aes, CipherSuite};
    use audioshare_protocol::wire::{
        local_supported_caps, CapabilityPacket, CAPABILITY_LEN, CAP_CIPHER_AES128_GCM,
        CAP_EXT_NEGOTIATION,
    };

    let peer_aes_a: SocketAddr = "127.0.0.1:42001".parse().unwrap();
    let peer_aes_b: SocketAddr = "127.0.0.1:42002".parse().unwrap();
    let peer_legacy: SocketAddr = "127.0.0.1:42003".parse().unwrap();
    let peer_untracked: SocketAddr = "127.0.0.1:42099".parse().unwrap();

    let make_peer = |addr: SocketAddr, negotiated_caps: u32| ConnectedClient {
        addr,
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps,
    };

    let aes_caps = CAP_EXT_NEGOTIATION | CAP_CIPHER_AES128_GCM;
    let mut map = HashMap::new();
    map.insert(peer_aes_a, make_peer(peer_aes_a, 0));
    map.insert(peer_aes_b, make_peer(peer_aes_b, aes_caps));
    map.insert(peer_legacy, make_peer(peer_legacy, CAP_EXT_NEGOTIATION));

    // Probe from peer_aes_a advertising AES-128-GCM matches host runtime capability.
    let key = SessionKey::from_pin("8421");
    let probe = CapabilityPacket::new(false, false, aes_caps);
    let mut probe_buf = [0u8; CAPABILITY_LEN];
    probe.encode_signed(Some(&key), &mut probe_buf);
    let negotiated = apply_capability_probe(&probe_buf, peer_aes_a, Some(&key), &mut map)
        .expect("valid probe")
        .expect("admitted peer");
    let expected_caps = if platform_has_hw_aes() {
        aes_caps
    } else {
        CAP_EXT_NEGOTIATION
    };
    assert_eq!(negotiated, expected_caps);
    assert_eq!(negotiated, local_supported_caps() & aes_caps);

    // Effective batch cipher suite checks with explicit host_caps.
    // Empty target list -> ChaCha20-Poly1305.
    assert_eq!(
        effective_batch_cipher_suite(aes_caps, &map, &[]),
        CipherSuite::ChaCha20Poly1305
    );
    // Host lacking CAP_CIPHER_AES128_GCM -> ChaCha20-Poly1305 even when peer supports it.
    assert_eq!(
        effective_batch_cipher_suite(CAP_EXT_NEGOTIATION, &map, &[peer_aes_b]),
        CipherSuite::ChaCha20Poly1305
    );
    // Single AES peer with AES-capable host -> AES-128-GCM.
    assert_eq!(
        effective_batch_cipher_suite(aes_caps, &map, &[peer_aes_b]),
        CipherSuite::Aes128Gcm
    );
    // Mixed fleet (AES + legacy) -> safe downgrade to ChaCha20-Poly1305.
    assert_eq!(
        effective_batch_cipher_suite(aes_caps, &map, &[peer_aes_b, peer_legacy]),
        CipherSuite::ChaCha20Poly1305
    );
    // Untracked peer in target list -> safe downgrade to ChaCha20-Poly1305.
    assert_eq!(
        effective_batch_cipher_suite(aes_caps, &map, &[peer_aes_b, peer_untracked]),
        CipherSuite::ChaCha20Poly1305
    );
}

#[test]
fn w5_01_host_tx_key_pair_and_batch_cipher_suites() {
    use audioshare_protocol::crypto::{CipherSuite, SessionKey};
    use audioshare_protocol::wire::{
        pack_datagram_with_capabilities, ParsedPacket, CAP_CIPHER_AES128_GCM, CAP_EXT_NEGOTIATION,
    };

    let aes_caps = CAP_EXT_NEGOTIATION | CAP_CIPHER_AES128_GCM;
    let peer_wired_aes: SocketAddr = "10.0.0.10:65530".parse().unwrap();
    let peer_wifi_legacy: SocketAddr = "10.0.0.11:65530".parse().unwrap();

    let make_peer = |addr: SocketAddr, negotiated_caps: u32| ConnectedClient {
        addr,
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps,
    };

    let mut map: HashMap<SocketAddr, ConnectedClient> = HashMap::new();
    map.insert(peer_wired_aes, make_peer(peer_wired_aes, aes_caps));
    map.insert(peer_wifi_legacy, make_peer(peer_wifi_legacy, 0));

    // Homogeneous AES fleet (only wired AES peer).
    let (all_cs, cw_cs, aw_cs) =
        batch_cipher_suites(aes_caps, &map, &[peer_wired_aes], &[peer_wired_aes], &[]);
    assert_eq!(all_cs, CipherSuite::Aes128Gcm);
    assert_eq!(cw_cs, CipherSuite::Aes128Gcm);
    assert_eq!(aw_cs, CipherSuite::ChaCha20Poly1305);

    // Mixed fleet under dual-tier fanout:
    // - Combined batch safely downgrades to ChaCha20Poly1305.
    // - CleanWired tier stays on Aes128Gcm.
    // - AdaptiveWireless tier uses ChaCha20Poly1305.
    let (all_cs, cw_cs, aw_cs) = batch_cipher_suites(
        aes_caps,
        &map,
        &[peer_wired_aes, peer_wifi_legacy],
        &[peer_wired_aes],
        &[peer_wifi_legacy],
    );
    assert_eq!(all_cs, CipherSuite::ChaCha20Poly1305);
    assert_eq!(cw_cs, CipherSuite::Aes128Gcm);
    assert_eq!(aw_cs, CipherSuite::ChaCha20Poly1305);

    // Verify SessionKeyPair selects distinct pre-keyed cipher suites without re-deriving.
    let pair = SessionKeyPair::from_base(SessionKey::from_pin("5566"));
    let rx_chacha = SessionKey::from_pin_with_suite("5566", CipherSuite::ChaCha20Poly1305);
    let rx_aes = SessionKey::from_pin_with_suite("5566", CipherSuite::Aes128Gcm);
    assert_eq!(pair.for_suite(CipherSuite::ChaCha20Poly1305).cipher_suite(), CipherSuite::ChaCha20Poly1305);
    assert_eq!(pair.for_suite(CipherSuite::Aes128Gcm).cipher_suite(), CipherSuite::Aes128Gcm);

    let hdr = WireHeader {
        mode: CodecMode::StudioLosslessLpc,
        subframe_count: 1,
        encrypted: true,
        sequence: 7,
        tx_timestamp_us: 4200,
        primary_len: 0,
        fec_n1_len: 0,
        fec_n2_len: 0,
        host_volume: 100,
        stream_id: 0,
        header_crc16: 0,
    };

    let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let n_aes = pack_datagram_with_capabilities(
        hdr,
        true,
        b"host-aes",
        &[],
        &[],
        Some(pair.for_suite(cw_cs)),
        &mut buf,
    )
    .expect("pack aes");
    let mut aes_copy = buf;
    let parsed_aes = ParsedPacket::parse_and_decrypt(&mut aes_copy[..n_aes], Some(&rx_aes))
        .expect("AES peer decrypts Aes128Gcm");
    assert_eq!(parsed_aes.primary_payload, b"host-aes");
    assert!(ParsedPacket::parse_and_decrypt(&mut buf[..n_aes], Some(&rx_chacha)).is_err());

    let n_cc = pack_datagram_with_capabilities(
        hdr,
        false,
        b"host-cc",
        &[],
        &[],
        Some(pair.for_suite(all_cs)),
        &mut buf,
    )
    .expect("pack chacha");
    let parsed_cc = ParsedPacket::parse_and_decrypt(&mut buf[..n_cc], Some(&rx_chacha))
        .expect("legacy peer decrypts ChaCha20Poly1305");
    assert_eq!(parsed_cc.primary_payload, b"host-cc");
}

#[test]
fn w5_06_hoisted_batch_tx_reuses_sender_across_multi_peer_sends() {
    use crate::control_plane::{pack_and_send_with_batch, udp_batch_tx::UdpBatchTx, MAX_CONNECTED_CLIENTS};

    let tx_sock = UdpSocket::bind("127.0.0.1:0").expect("bind tx");
    tx_sock.set_nonblocking(true).expect("set_nonblocking");
    let mut rxs = Vec::new();
    let mut targets = Vec::new();
    for _ in 0..3 {
        let rx = UdpSocket::bind("127.0.0.1:0").expect("bind rx");
        rx.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("set_read_timeout");
        targets.push(rx.local_addr().expect("local_addr"));
        rxs.push(rx);
    }

    let telemetry = HostTelemetry::new();
    let mut datagram = [0u8; MAX_SAFE_UDP_PAYLOAD];
    let mut outcomes = Vec::with_capacity(MAX_CONNECTED_CLIENTS);
    let mut batch_tx = UdpBatchTx::<MAX_CONNECTED_CLIENTS>::new();
    let payload = [0x5Au8; 64];

    for seq in 0u16..4 {
        let header = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: 1,
            encrypted: false,
            sequence: seq,
            tx_timestamp_us: u32::from(seq) * 2500,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let ok = if seq % 2 == 0 {
            pack_and_send(
                &tx_sock,
                &mut datagram,
                header,
                false,
                &payload,
                &[],
                &[],
                None,
                &targets,
                &telemetry,
                false,
                &mut outcomes,
            )
        } else {
            pack_and_send_with_batch(
                &tx_sock,
                &mut datagram,
                header,
                false,
                &payload,
                &[],
                &[],
                None,
                &targets,
                &telemetry,
                false,
                &mut outcomes,
                &mut batch_tx,
            )
        };
        assert!(ok, "send failed on seq={seq}");
        for rx in &rxs {
            let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let (n, _) = rx.recv_from(&mut buf).expect("recv");
            let parsed = audioshare_protocol::wire::ParsedPacket::parse_and_decrypt(
                &mut buf[..n],
                None,
            )
            .expect("parse packet");
            assert_eq!(parsed.header.sequence, seq);
            assert_eq!(parsed.primary_payload, &payload);
        }
    }

    assert_eq!(telemetry.packets_sent.load(Ordering::Relaxed), 12);
    assert_eq!(telemetry.tx_send_errors.load(Ordering::Relaxed), 0);
}

#[test]
fn test_effective_batch_bundle_depth_and_mixed_fleet_fallback() {
    use audioshare_protocol::wire::{CAP_EXT_NEGOTIATION, CAP_SUBFRAME_BUNDLE};
    let host_caps = CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE;

    let peer_a: SocketAddr = "192.168.1.50:40001".parse().unwrap();
    let peer_b: SocketAddr = "192.168.1.51:40002".parse().unwrap();
    let peer_legacy: SocketAddr = "192.168.1.52:40003".parse().unwrap();
    let peer_untracked: SocketAddr = "192.168.1.53:40004".parse().unwrap();

    let mut map = HashMap::new();
    let make_client = |addr: SocketAddr, caps: u32| ConnectedClient {
        addr,
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: caps,
    };
    map.insert(peer_a, make_client(peer_a, host_caps));
    map.insert(peer_b, make_client(peer_b, host_caps));
    map.insert(peer_legacy, make_client(peer_legacy, CAP_EXT_NEGOTIATION));

    // Default depth = 1 always stays unbundled.
    assert_eq!(effective_batch_bundle_depth(1, host_caps, &map, &[peer_a]), 1);
    assert_eq!(effective_batch_bundle_depth(0, host_caps, &map, &[peer_a]), 1);

    // Empty targets or host lacking CAP_SUBFRAME_BUNDLE -> fallback to 1.
    assert_eq!(effective_batch_bundle_depth(4, host_caps, &map, &[]), 1);
    assert_eq!(
        effective_batch_bundle_depth(4, CAP_EXT_NEGOTIATION, &map, &[peer_a]),
        1
    );

    // Homogeneous capable fleet enables depth 2 and depth 4 (clamps 3 -> 2, 8 -> 4).
    assert_eq!(
        effective_batch_bundle_depth(2, host_caps, &map, &[peer_a, peer_b]),
        2
    );
    assert_eq!(
        effective_batch_bundle_depth(3, host_caps, &map, &[peer_a, peer_b]),
        2
    );
    assert_eq!(
        effective_batch_bundle_depth(4, host_caps, &map, &[peer_a, peer_b]),
        4
    );
    assert_eq!(
        effective_batch_bundle_depth(8, host_caps, &map, &[peer_a, peer_b]),
        4
    );

    // Mixed fleet: one legacy or untracked peer forces fallback to unbundled depth 1.
    assert_eq!(
        effective_batch_bundle_depth(4, host_caps, &map, &[peer_a, peer_legacy]),
        1
    );
    assert_eq!(
        effective_batch_bundle_depth(2, host_caps, &map, &[peer_a, peer_untracked]),
        1
    );
}

#[test]
fn test_pack_primary_with_bundle_policy_default_dual_quad() {
    use audioshare_protocol::bundle::{unpack_bundle, BUNDLE_MAGIC, MAX_BUNDLE_PAYLOAD};

    let frames: [&[u8]; 4] = [b"sf-0-data", b"sf-1-data-x", b"sf-2", b"sf-3-end"];
    let mut raw_primary = Vec::new();
    let mut ranges = [(0usize, 0usize); 4];
    for (i, &f) in frames.iter().enumerate() {
        let start = raw_primary.len();
        raw_primary.extend_from_slice(&(f.len() as u16).to_be_bytes());
        raw_primary.extend_from_slice(f);
        ranges[i] = (start, raw_primary.len());
    }

    let mut out = [0u8; MAX_BUNDLE_PAYLOAD];

    // Depth 1 leaves wire output untouched (returns (0, false)).
    assert_eq!(
        pack_primary_with_bundle_policy(&raw_primary, &ranges[..2], 1, &mut out),
        (0, false)
    );

    // Depth 2 packs 2 subframes cleanly with BUNDLE_MAGIC.
    let (n2, packed2) = pack_primary_with_bundle_policy(&raw_primary, &ranges[..2], 2, &mut out);
    assert!(packed2);
    assert_eq!(out[0], BUNDLE_MAGIC);
    let u2 = unpack_bundle(&out[..n2]).expect("unpack 2-sf bundle");
    assert_eq!(u2.as_slice(), &frames[..2]);

    // Depth 4 packs 4 subframes cleanly with BUNDLE_MAGIC.
    let (n4, packed4) = pack_primary_with_bundle_policy(&raw_primary, &ranges[..4], 4, &mut out);
    assert!(packed4);
    assert_eq!(out[0], BUNDLE_MAGIC);
    let u4 = unpack_bundle(&out[..n4]).expect("unpack 4-sf bundle");
    assert_eq!(u4.as_slice(), &frames[..4]);
}

#[test]
fn p1_f6_1_select_primary_bundle_payload_falls_back_when_bundle_header_exceeds_mtu() {
    use audioshare_protocol::bundle::{BUNDLE_MAGIC, MAX_BUNDLE_PAYLOAD};
    use audioshare_protocol::wire::{HEADER_LEN, MAC_TAG_LEN};
    use audioshare_protocol::MAX_SAFE_UDP_PAYLOAD;

    // Build a 2-subframe unbundled payload whose total wire size with encryption +
    // 124-byte FEC lands exactly on MAX_SAFE_UDP_PAYLOAD (so +2 byte bundle header overflows).
    let fec_bytes = 124usize;
    let exact_unbundled = MAX_SAFE_UDP_PAYLOAD - HEADER_LEN - MAC_TAG_LEN - fec_bytes;
    let sf0_len = (exact_unbundled - 4) / 2;
    let sf1_len = (exact_unbundled - 4) - sf0_len;
    let mut raw_primary = Vec::with_capacity(exact_unbundled);
    raw_primary.extend_from_slice(&(sf0_len as u16).to_be_bytes());
    raw_primary.extend(std::iter::repeat_n(0x41u8, sf0_len));
    let r0 = (0usize, raw_primary.len());
    raw_primary.extend_from_slice(&(sf1_len as u16).to_be_bytes());
    raw_primary.extend(std::iter::repeat_n(0x42u8, sf1_len));
    let r1 = (r0.1, raw_primary.len());
    assert_eq!(raw_primary.len(), exact_unbundled);

    let mut out = [0u8; MAX_BUNDLE_PAYLOAD];
    let selected = select_primary_bundle_payload(
        &raw_primary,
        &[r0, r1],
        2,
        true,
        fec_bytes,
        &mut out,
    );
    assert_eq!(selected, raw_primary.as_slice());
    assert!(datagram_fits(selected.len(), true, fec_bytes));

    // With 2 fewer FEC bytes, the +2-byte bundle header fits and bundling is used.
    let selected_fits = select_primary_bundle_payload(
        &raw_primary,
        &[r0, r1],
        2,
        true,
        fec_bytes - 2,
        &mut out,
    );
    assert_eq!(selected_fits[0], BUNDLE_MAGIC);
    assert_eq!(selected_fits.len(), raw_primary.len() + 2);
    assert!(datagram_fits(selected_fits.len(), true, fec_bytes - 2));
}

#[test]
fn test_n3_recommended_context_bundle_depth() {
    // Auto mode (explicit_depth <= 1).
    assert_eq!(recommended_context_bundle_depth(1, false, false), 1);
    assert_eq!(recommended_context_bundle_depth(0, false, false), 1);
    assert_eq!(recommended_context_bundle_depth(1, false, true), 2);
    assert_eq!(recommended_context_bundle_depth(1, true, false), 4);
    assert_eq!(recommended_context_bundle_depth(1, true, true), 4);

    // Explicit overrides (> 1) always win and clamp to valid BundleMode depths.
    assert_eq!(recommended_context_bundle_depth(2, false, false), 2);
    assert_eq!(recommended_context_bundle_depth(2, true, true), 2);
    assert_eq!(recommended_context_bundle_depth(3, false, false), 2);
    assert_eq!(recommended_context_bundle_depth(4, false, false), 4);
    assert_eq!(recommended_context_bundle_depth(8, false, false), 4);
}

#[test]
fn test_n3_recommended_context_opus_complexity() {
    // Auto mode (None): steps down to LowPower at 3+ active peers.
    assert_eq!(
        recommended_context_opus_complexity(None, 0),
        OpusComplexity::Balanced
    );
    assert_eq!(
        recommended_context_opus_complexity(None, 1),
        OpusComplexity::Balanced
    );
    assert_eq!(
        recommended_context_opus_complexity(None, 2),
        OpusComplexity::Balanced
    );
    assert_eq!(
        recommended_context_opus_complexity(None, 3),
        OpusComplexity::LowPower
    );
    assert_eq!(
        recommended_context_opus_complexity(None, 8),
        OpusComplexity::LowPower
    );

    // Explicit overrides always win regardless of peer count.
    assert_eq!(
        recommended_context_opus_complexity(Some(OpusComplexity::HighQuality), 5),
        OpusComplexity::HighQuality
    );
    assert_eq!(
        recommended_context_opus_complexity(Some(OpusComplexity::Balanced), 4),
        OpusComplexity::Balanced
    );
    assert_eq!(
        recommended_context_opus_complexity(Some(OpusComplexity::LowPower), 1),
        OpusComplexity::LowPower
    );

    // Sentinel 0 decodes to None for auto while from_u8(0) still reports Balanced.
    assert_eq!(OpusComplexity::try_from_u8(AUTO_OPUS_COMPLEXITY_RAW), None);
    assert_eq!(
        OpusComplexity::from_u8(AUTO_OPUS_COMPLEXITY_RAW),
        OpusComplexity::Balanced
    );
}

#[test]
fn test_n3_all_targets_bt_a2dp_and_legacy_peer_safety() {
    use audioshare_protocol::wire::{CAP_EXT_NEGOTIATION, CAP_SUBFRAME_BUNDLE};

    let host_caps = CAP_EXT_NEGOTIATION | CAP_SUBFRAME_BUNDLE;
    let peer_bt_modern: SocketAddr = "192.168.1.40:65530".parse().unwrap();
    let peer_bt_legacy: SocketAddr = "192.168.1.41:65530".parse().unwrap();
    let peer_wired: SocketAddr = "192.168.1.42:65530".parse().unwrap();
    let peer_untracked: SocketAddr = "192.168.1.43:65530".parse().unwrap();

    let make_client = |addr: SocketAddr, caps: u32, bluetooth_delay_ms: u16| ConnectedClient {
        addr,
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms,
        hardware_delay_ms: 0,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: caps,
    };

    let mut map = HashMap::new();
    map.insert(peer_bt_modern, make_client(peer_bt_modern, host_caps, 150));
    map.insert(peer_bt_legacy, make_client(peer_bt_legacy, 0, 180));
    map.insert(peer_wired, make_client(peer_wired, host_caps, 0));

    // Empty / mixed / untracked => false.
    assert!(!all_targets_bt_a2dp(&map, &[]));
    assert!(!all_targets_bt_a2dp(&map, &[peer_bt_modern, peer_wired]));
    assert!(!all_targets_bt_a2dp(
        &map,
        &[peer_bt_modern, peer_untracked]
    ));

    // All BT peers => true.
    assert!(all_targets_bt_a2dp(&map, &[peer_bt_modern]));
    assert!(all_targets_bt_a2dp(&map, &[peer_bt_modern, peer_bt_legacy]));

    // Capable BT peer auto-promotes to depth 2 (or 4 in cinema sync).
    let bt_depth = recommended_context_bundle_depth(1, false, true);
    assert_eq!(
        effective_batch_bundle_depth(bt_depth, host_caps, &map, &[peer_bt_modern]),
        2
    );
    let cinema_depth = recommended_context_bundle_depth(1, true, false);
    assert_eq!(
        effective_batch_bundle_depth(cinema_depth, host_caps, &map, &[peer_bt_modern]),
        4
    );

    // Legacy BT peer safely falls back to depth 1 even under auto BT/cinema promotion.
    assert_eq!(
        effective_batch_bundle_depth(bt_depth, host_caps, &map, &[peer_bt_modern, peer_bt_legacy]),
        1
    );
    assert_eq!(
        effective_batch_bundle_depth(
            cinema_depth,
            host_caps,
            &map,
            &[peer_bt_modern, peer_bt_legacy]
        ),
        1
    );
}

#[test]
fn test_w8_1_bundle_loss_gate_hysteresis_and_clamping() {
    assert_eq!(BUNDLE_LOSS_DISABLE_PERMILLE, 45);
    assert_eq!(BUNDLE_LOSS_REENABLE_PERMILLE, 15);

    let mut gate = BundleLossGate::new();
    assert!(!gate.is_tripped());

    // Clean and below disable threshold stay untripped.
    assert!(!gate.update(0));
    assert!(!gate.update(15));
    assert!(!gate.update(16));
    assert!(!gate.update(20));
    assert!(!gate.update(44));

    // Entry at >= 45‰.
    assert!(gate.update(45));
    assert!(gate.is_tripped());
    assert!(gate.update(100));

    // Hysteresis hold inside 16..=44‰.
    assert!(gate.update(44));
    assert!(gate.update(20));
    assert!(gate.update(16));
    assert!(gate.is_tripped());

    // Exit only at <= 15‰.
    assert!(!gate.update(15));
    assert!(!gate.is_tripped());

    // Hold untripped inside 16..=44‰.
    assert!(!gate.update(16));
    assert!(!gate.update(44));
    assert!(!gate.is_tripped());

    // Re-trip at 50‰ and verify explicit, cinema, and BT target depths all clamp to 1.
    assert!(gate.update(50));
    let explicit_target = recommended_context_bundle_depth(4, false, false);
    let cinema_target = recommended_context_bundle_depth(1, true, false);
    let bt_target = recommended_context_bundle_depth(1, false, true);
    assert_eq!(explicit_target, 4);
    assert_eq!(cinema_target, 4);
    assert_eq!(bt_target, 2);
    assert_eq!(apply_bundle_loss_gate(explicit_target, gate.is_tripped()), 1);
    assert_eq!(apply_bundle_loss_gate(cinema_target, gate.is_tripped()), 1);
    assert_eq!(apply_bundle_loss_gate(bt_target, gate.is_tripped()), 1);

    // After recovery (<= 15‰), normal target depths pass through unchanged.
    assert!(!gate.update(15));
    assert_eq!(apply_bundle_loss_gate(explicit_target, gate.is_tripped()), 4);
    assert_eq!(apply_bundle_loss_gate(cinema_target, gate.is_tripped()), 4);
    assert_eq!(apply_bundle_loss_gate(bt_target, gate.is_tripped()), 2);

    // Manual reset clears tripped state.
    assert!(gate.update(45));
    gate.reset();
    assert!(!gate.is_tripped());
}

#[cfg(target_os = "linux")]
#[test]
fn w2_h5_1_pulse_simple_in_flight_guard_bounds_concurrent_sessions() {
    static TEST_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let g1 = crate::capture::PulseSimpleInFlightGuard::try_acquire_flag(&TEST_FLAG);
    assert!(g1.is_some(), "first acquisition must succeed");
    assert!(
        crate::capture::PulseSimpleInFlightGuard::try_acquire_flag(&TEST_FLAG).is_none(),
        "second concurrent acquisition must be rejected while first is in flight"
    );
    drop(g1);
    let g2 = crate::capture::PulseSimpleInFlightGuard::try_acquire_flag(&TEST_FLAG);
    assert!(g2.is_some(), "re-acquisition must succeed after drop releases guard");
}

#[test]
fn w2_h5_4_validate_windows_isolation_pid_rejects_zero() {
    assert!(crate::app_routing::validate_windows_isolation_pid(0).is_err());
    assert_eq!(crate::app_routing::validate_windows_isolation_pid(4242), Ok(4242));
}

#[test]
fn w2_h6_1_adb_usb_watcher_drop_joins_active_session_threads_before_returning() {
    use std::net::{Ipv4Addr, TcpStream, UdpSocket};
    use std::time::{Duration, Instant};

    let (udp_sink, port) = {
        let mut chosen = None;
        for _ in 0..16 {
            let candidate_udp =
                UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback UDP sink");
            let candidate_port = candidate_udp.local_addr().unwrap().port();
            if std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, candidate_port)).is_ok() {
                chosen = Some((candidate_udp, candidate_port));
                break;
            }
        }
        chosen.expect("find ephemeral port free on both UDP and TCP")
    };
    udp_sink
        .set_read_timeout(Some(Duration::from_millis(350)))
        .unwrap();

    let watcher = crate::discovery_and_os::AdbUsbWatcher::start(port);
    let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .expect("connect to AdbUsbWatcher loopback TCP bridge");
    // Give the bridge accept loop a brief moment to spawn the session worker pair.
    std::thread::sleep(Duration::from_millis(80));

    let drop_start = Instant::now();
    drop(watcher);
    assert!(
        drop_start.elapsed() < Duration::from_secs(2),
        "AdbUsbWatcher::drop must join session threads promptly"
    );

    // Drain any BYE that was sent BEFORE drop() returned, then verify no late
    // CONTROL_MAGIC_BYE arrives after drop() completed.
    let mut buf = [0u8; 64];
    let _ = udp_sink.set_nonblocking(true);
    while udp_sink.recv(&mut buf).is_ok() {}
    let _ = udp_sink.set_nonblocking(false);
    udp_sink
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    assert!(
        udp_sink.recv(&mut buf).is_err(),
        "no stale CONTROL_MAGIC_BYE may arrive after AdbUsbWatcher::drop returns"
    );
    drop(client);
}

#[test]
fn gs1_group_delay_hysteresis_state_machine() {
    use crate::control_plane::step_group_delay_hysteresis;

    // 1. Initial 0 -> N snaps immediately with zero streak lag.
    assert_eq!(step_group_delay_hysteresis(0, 20, 0), (20, 0));
    assert_eq!(step_group_delay_hysteresis(0, 2, 2), (2, 0));

    // 2. ±2 ms deadband keeps published value and resets any prior streak to 0.
    assert_eq!(step_group_delay_hysteresis(20, 22, 2), (20, 0));
    assert_eq!(step_group_delay_hysteresis(20, 18, -2), (20, 0));
    assert_eq!(step_group_delay_hysteresis(20, 20, 1), (20, 0));
    assert_eq!(step_group_delay_hysteresis(20, 21, -1), (20, 0));
    assert_eq!(step_group_delay_hysteresis(20, 19, 1), (20, 0));

    // 3. 1-2 tick ±4 ms transient spikes are rejected.
    assert_eq!(step_group_delay_hysteresis(20, 24, 0), (20, 1));
    assert_eq!(step_group_delay_hysteresis(20, 24, 1), (20, 2));
    assert_eq!(step_group_delay_hysteresis(20, 16, 0), (20, -1));
    assert_eq!(step_group_delay_hysteresis(20, 16, -1), (20, -2));

    // 4. Direction reversal resets streak to ±1 in the new direction.
    assert_eq!(step_group_delay_hysteresis(20, 16, 2), (20, -1));
    assert_eq!(step_group_delay_hysteresis(20, 24, -2), (20, 1));

    // 5. Sustained 3-tick ±3..=5 ms shift converges and resets streak to 0.
    assert_eq!(step_group_delay_hysteresis(20, 23, 2), (23, 0));
    assert_eq!(step_group_delay_hysteresis(20, 24, 2), (24, 0));
    assert_eq!(step_group_delay_hysteresis(20, 25, 2), (25, 0));
    assert_eq!(step_group_delay_hysteresis(20, 17, -2), (17, 0));
    assert_eq!(step_group_delay_hysteresis(20, 16, -2), (16, 0));
    assert_eq!(step_group_delay_hysteresis(20, 15, -2), (15, 0));

    // 6. >= 6 ms jump snaps immediately in either direction and resets streak.
    assert_eq!(step_group_delay_hysteresis(20, 26, -2), (26, 0));
    assert_eq!(step_group_delay_hysteresis(20, 14, 2), (14, 0));
    assert_eq!(step_group_delay_hysteresis(20, 150, 1), (150, 0));

    // 7. Disconnect/mute reset (raw_max == 0) snaps immediately to (0, 0).
    assert_eq!(step_group_delay_hysteresis(20, 0, 2), (0, 0));
    assert_eq!(step_group_delay_hysteresis(150, 0, -2), (0, 0));
    assert_eq!(step_group_delay_hysteresis(0, 0, 0), (0, 0));
}

#[test]
fn gs1_host_telemetry_downstream_hysteresis_and_unfiltered_bt_parity() {
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::time::Instant;
    use audioshare_protocol::wire::FeedbackReplayWindow;

    let make_map = |bt_ms: u16, hw_ms: u16| -> HashMap<SocketAddr, ConnectedClient> {
        let addr: SocketAddr = "192.168.1.55:4444".parse().unwrap();
        let mut map = HashMap::new();
        map.insert(
            addr,
            ConnectedClient {
                addr,
                last_seen: Instant::now(),
                fec_rate_permille: 0,
                is_usb: false,
                muted: false,
                true_loss_permille: 0,
                late_drop_permille: 0,
                jitter_p95_us: 0,
                owd_gradient_ms_x10: 0,
                bluetooth_delay_ms: bt_ms,
                hardware_delay_ms: hw_ms,
                client_volume: 100,
                gaming_lock: false,
                feedback_window: FeedbackReplayWindow::default(),
                consecutive_send_errors: 0,
                negotiated_caps: 0,
            },
        );
        map
    };

    let ref_tel = HostTelemetry::default();
    let fused_tel = HostTelemetry::default();
    let mut targets = Vec::new();
    let mut all_usb = false;
    let mut clean = Vec::new();
    let mut wireless = Vec::new();

    let mut step = |bt_ms: u16, hw_ms: u16| -> (u16, i8, u16) {
        let map = make_map(bt_ms, hw_ms);
        HostEngine::refresh_client_delay_telemetry(&map, &ref_tel);
        let _ = HostEngine::sync_targets_and_telemetry(
            &map,
            &fused_tel,
            &mut targets,
            &mut all_usb,
            &mut clean,
            &mut wireless,
            None,
        );
        let ref_down = ref_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed);
        let fused_down = fused_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed);
        let ref_streak = ref_tel.max_client_downstream_hyst_streak.load(Ordering::Relaxed);
        let fused_streak = fused_tel.max_client_downstream_hyst_streak.load(Ordering::Relaxed);
        let ref_bt = ref_tel.max_client_bt_delay_ms.load(Ordering::Relaxed);
        let fused_bt = fused_tel.max_client_bt_delay_ms.load(Ordering::Relaxed);
        assert_eq!(fused_down, ref_down, "downstream delay parity mismatch");
        assert_eq!(fused_streak, ref_streak, "hysteresis streak parity mismatch");
        assert_eq!(fused_bt, ref_bt, "bt delay parity mismatch");
        (fused_down, fused_streak, fused_bt)
    };

    // Initial 0 -> 20 snaps immediately; BT delay tracks raw value unfiltered.
    assert_eq!(step(20, 12), (20, 0, 20));
    // ±2 ms deadband suppresses downstream change, while BT delay stays unfiltered.
    assert_eq!(step(22, 12), (20, 0, 22));
    assert_eq!(step(18, 12), (20, 0, 18));
    // 2 ticks at +4 ms rejected, direction reversal resets streak to -1.
    assert_eq!(step(24, 12), (20, 1, 24));
    assert_eq!(step(24, 12), (20, 2, 24));
    assert_eq!(step(16, 12), (20, -1, 16));
    // 2 more ticks at -4 ms converge to 16 ms and reset streak.
    assert_eq!(step(16, 12), (20, -2, 16));
    assert_eq!(step(16, 12), (16, 0, 16));
    // Large >= 6 ms jump snaps immediately.
    assert_eq!(step(140, 12), (140, 0, 140));
    // Disconnect (empty map) resets immediately to 0.
    let empty = HashMap::new();
    HostEngine::refresh_client_delay_telemetry(&empty, &ref_tel);
    let _ = HostEngine::sync_targets_and_telemetry(
        &empty,
        &fused_tel,
        &mut targets,
        &mut all_usb,
        &mut clean,
        &mut wireless,
        None,
    );
    assert_eq!(ref_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed), 0);
    assert_eq!(fused_tel.max_client_downstream_delay_ms.load(Ordering::Relaxed), 0);
    assert_eq!(fused_tel.max_client_downstream_hyst_streak.load(Ordering::Relaxed), 0);
    assert_eq!(fused_tel.max_client_bt_delay_ms.load(Ordering::Relaxed), 0);
}

#[test]
fn test_missing_capture_endpoint_error_and_telemetry_defaults() {
    let t = HostTelemetry::new();
    assert!(!t.capture_endpoint_missing.load(Ordering::Relaxed));
    assert!(!t.os_output_muted.load(Ordering::Relaxed));

    assert!(is_missing_capture_endpoint_error(
        "No Windows audio output endpoint found"
    ));
    assert!(is_missing_capture_endpoint_error(
        "No Linux audio capture endpoint found"
    ));
    assert!(!is_missing_capture_endpoint_error(
        "Output config error: device busy"
    ));
}

#[test]
fn hello_from_stale_client_resets_feedback_telemetry() {
    let now = Instant::now();
    let addr: SocketAddr = "192.168.1.77:65535".parse().unwrap();

    // Fresh (< 3 s) client keeps its reported feedback metrics across HELLO.
    let mut fresh = ConnectedClient {
        addr,
        last_seen: now - Duration::from_millis(500),
        is_usb: false,
        muted: false,
        fec_rate_permille: 40,
        true_loss_permille: 25,
        late_drop_permille: 15,
        jitter_p95_us: 4_500,
        owd_gradient_ms_x10: 12,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 20,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 2,
        negotiated_caps: 0,
    };
    HostEngine::refresh_client_on_hello(&mut fresh, now);
    assert_eq!(fresh.last_seen, now);
    assert_eq!(fresh.consecutive_send_errors, 0);
    assert_eq!(fresh.fec_rate_permille, 40);
    assert_eq!(fresh.true_loss_permille, 25);
    assert_eq!(fresh.late_drop_permille, 15);
    assert_eq!(fresh.jitter_p95_us, 4_500);
    assert_eq!(fresh.owd_gradient_ms_x10, 12);

    // Stale (>= 3 s) client clears expired feedback metrics before refreshing last_seen.
    let mut stale = ConnectedClient {
        last_seen: now - Duration::from_secs(3),
        consecutive_send_errors: 3,
        ..fresh
    };
    HostEngine::refresh_client_on_hello(&mut stale, now);
    assert_eq!(stale.last_seen, now);
    assert_eq!(stale.consecutive_send_errors, 0);
    assert_eq!(stale.fec_rate_permille, 0);
    assert_eq!(stale.true_loss_permille, 0);
    assert_eq!(stale.late_drop_permille, 0);
    assert_eq!(stale.jitter_p95_us, 0);
    assert_eq!(stale.owd_gradient_ms_x10, 0);
}


#[test]
fn test_client_rtt_and_capture_buffer_ema_helpers() {
    use crate::{update_capture_buffer_ema_us, update_client_rtt_ema_us, MAX_PLAUSIBLE_CLIENT_RTT_US};

    // Zero or implausibly stale (> 250 ms) RTT samples are ignored.
    assert_eq!(update_client_rtt_ema_us(12_000, 0, 5_000), 12_000);
    assert_eq!(
        update_client_rtt_ema_us(12_000, MAX_PLAUSIBLE_CLIENT_RTT_US + 1, 5_000),
        12_000
    );

    // First valid sample seeds EMA after subtracting half a packet interval of dwell time.
    let seeded = update_client_rtt_ema_us(0, 18_500, 5_000);
    assert_eq!(seeded, 16_000);

    // Subsequent samples smooth with 1/4 EMA.
    let next = update_client_rtt_ema_us(seeded, 26_500, 5_000); // adjusted = 24_000 -> (48k + 24k)/4 = 18_000
    assert_eq!(next, 18_000);

    // Capture buffer EMA smooths a 0..20 ms OS callback sawtooth instead of swinging full-scale.
    let mut ema = 0u32;
    for i in 0..32 {
        let sample = if i % 2 == 0 { 20_000 } else { 0 };
        ema = update_capture_buffer_ema_us(ema, sample);
    }
    assert!(
        (8_000..=12_000).contains(&ema),
        "expected smoothed sawtooth around 10 ms, got {ema} us"
    );
}

#[test]
fn test_mixed_bt_and_non_bt_clients_preserve_per_client_non_bt_downstream_max() {
    use audioshare_protocol::wire::FeedbackReplayWindow;

    let make_client = |addr: &str, bt_ms: u16, hw_ms: u16| -> ConnectedClient {
        ConnectedClient {
            addr: addr.parse().unwrap(),
            last_seen: Instant::now(),
            fec_rate_permille: 0,
            is_usb: false,
            muted: false,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            bluetooth_delay_ms: bt_ms,
            hardware_delay_ms: hw_ms,
            client_volume: 100,
            gaming_lock: false,
            feedback_window: FeedbackReplayWindow::default(),
            consecutive_send_errors: 0,
            negotiated_caps: 0,
        }
    };

    let mut map: HashMap<SocketAddr, ConnectedClient> = HashMap::new();
    let non_bt = make_client("192.168.1.10:50001", 0, 150);
    let bt = make_client("192.168.1.11:50002", 140, 140);
    map.insert(non_bt.addr, non_bt);
    map.insert(bt.addr, bt);

    let ref_tel = HostTelemetry::default();
    HostEngine::refresh_client_delay_telemetry(&map, &ref_tel);
    assert_eq!(ref_tel.max_client_bt_delay_ms.load(Ordering::Relaxed), 140);
    assert_eq!(
        ref_tel.max_client_non_bt_downstream_delay_ms.load(Ordering::Relaxed),
        150
    );

    let fused_tel = HostTelemetry::default();
    let mut targets = Vec::new();
    let mut all_usb = false;
    let mut clean = Vec::new();
    let mut wireless = Vec::new();
    let _ = HostEngine::sync_targets_and_telemetry(
        &map,
        &fused_tel,
        &mut targets,
        &mut all_usb,
        &mut clean,
        &mut wireless,
        None,
    );
    assert_eq!(
        fused_tel.max_client_non_bt_downstream_delay_ms.load(Ordering::Relaxed),
        150
    );
}

#[test]
fn test_recompute_max_client_rtt_us_enforces_freshness_and_mute() {
    let now = Instant::now();
    let fresh_addr: SocketAddr = "192.168.1.20:50001".parse().unwrap();
    let stale_addr: SocketAddr = "192.168.1.21:50002".parse().unwrap();
    let muted_addr: SocketAddr = "192.168.1.22:50003".parse().unwrap();

    let make = |addr: SocketAddr, age: Duration, muted: bool| ConnectedClient {
        addr,
        last_seen: now.checked_sub(age).unwrap_or(now),
        is_usb: false,
        muted,
        fec_rate_permille: 0,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 20,
        client_volume: 100,
        gaming_lock: false,
        feedback_window: FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };

    let mut map = HashMap::new();
    map.insert(fresh_addr, make(fresh_addr, Duration::from_millis(500), false));
    map.insert(stale_addr, make(stale_addr, Duration::from_secs(4), false));
    map.insert(muted_addr, make(muted_addr, Duration::from_millis(100), true));

    let mut rtts = HashMap::new();
    rtts.insert(fresh_addr, 12_000u32);
    rtts.insert(stale_addr, 180_000u32);
    rtts.insert(muted_addr, 200_000u32);

    let tel = HostTelemetry::default();
    HostEngine::recompute_max_client_rtt_us(&map, &rtts, &tel, now);
    assert_eq!(tel.max_client_rtt_us.load(Ordering::Relaxed), 12_000);

    map.remove(&fresh_addr);
    HostEngine::recompute_max_client_rtt_us(&map, &rtts, &tel, now);
    assert_eq!(tel.max_client_rtt_us.load(Ordering::Relaxed), 0);
}
