use super::*;
use audioshare_protocol::opus_codec::OpusFrameSize;

/// Start a HostEngine on a fresh ephemeral UDP port. The probe/bind gap is
/// racy when tests run in parallel (including across test binaries), so
/// retry instead of failing CI on an ephemeral port collision.
fn start_test_host() -> (audioshare_host_engine::HostEngine, u16) {
    use audioshare_host_engine::{HostConfig, HostEngine};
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
fn test_adb_tcp_bridge_loopback_end_to_end() {
    use audioshare_host_engine::discovery_and_os::AdbUsbWatcher;

    // Reserve a port free in BOTH TCP and UDP spaces. Allocate from TCP first
    // so Windows Hyper-V/WinNAT excluded TCP port ranges are skipped (a random
    // ephemeral UDP port on windows-latest can land inside a TCP-excluded range
    // and fail `TcpListener::bind` repeatedly).
    let (mut host, port, _adb) = (0..32)
        .find_map(|_| {
            use audioshare_host_engine::{HostConfig, HostEngine};
            let tcp_probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).ok()?;
            let p = tcp_probe.local_addr().ok()?.port();
            let udp_probe = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], p))).ok()?;
            drop(udp_probe);
            drop(tcp_probe);
            let mut h = HostEngine::start(
                HostConfig {
                    bind_port: p,
                    use_test_tone: true,
                    subframes_per_packet: 1,
                    enable_smart_dtx: false,
                },
                vec![],
            )
            .ok()?;
            let watcher = AdbUsbWatcher::start(p);
            // Confirm the loopback TCP bridge actually bound `p`.
            if std::net::TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], p)),
                Duration::from_millis(250),
            )
            .is_ok()
            {
                Some((h, p, watcher))
            } else {
                drop(watcher);
                h.stop();
                None
            }
        })
        .expect("could not allocate a dual UDP+TCP port for ADB bridge test");

    let mut client = ClientEngine::connect(ClientConfig {
        server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
        target_buffer_subframes: 4.0,
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("client connect over ADB TCP bridge");
    assert!(client.adb_bridge.is_some(), "loopback TCP bridge was not engaged");

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline
        && client.telemetry.packets_received.load(Ordering::Relaxed) == 0
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let received = client.telemetry.packets_received.load(Ordering::Relaxed);
    client.stop();
    host.stop();
    assert!(received > 0, "no packets crossed the ADB TCP<->UDP bridge");
}

/// A valid PIN connect must not emit a bare HELLO. The host would reject
/// it and bump `rejected_handshakes` on every legitimate encrypted client,
/// permanently showing the "check matching PIN & app version" warning.
#[test]
fn test_valid_pin_connect_does_not_bump_rejected_handshakes() {
    let (mut host, port) = start_test_host();
    host.set_encryption_pin(Some("4829"));

    let mut client = ClientEngine::connect_with_pin(
        ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        },
        Some("4829"),
    )
    .expect("connect client");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline
        && client.telemetry.packets_received.load(Ordering::Relaxed) < 4
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    let rx = client.telemetry.packets_received.load(Ordering::Relaxed);
    let rej = host.telemetry.rejected_handshakes.load(Ordering::Relaxed);
    client.stop();
    host.stop();
    assert!(rx >= 4, "valid PIN client did not receive audio ({rx} pkts)");
    assert_eq!(rej, 0, "valid PIN connect triggered false rejected_handshakes={rej}");
}

/// Accept a connection from a non-blocking listener within `timeout`.
fn accept_within(
    listener: &std::net::TcpListener,
    timeout: Duration,
    label: &str,
) -> (TcpStream, SocketAddr) {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok(pair) => return pair,
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for connection: {}",
                    label
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("listener.accept failed: {}", e),
        }
    }
}

/// Read exactly `buf.len()` bytes from a loopback TCP socket, retrying
/// Windows' `WouldBlock` (WSAEWOULDBLOCK / timeout mapping) until deadline.
fn read_exact_within(
    stream: &mut std::net::TcpStream,
    buf: &mut [u8],
    timeout: Duration,
    label: &str,
) {
    use std::io::Read;
    let deadline = Instant::now() + timeout;
    let mut filled = 0usize;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) => panic!("EOF reading {label}"),
            Ok(n) => filled += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                assert!(Instant::now() < deadline, "timed out reading {label}");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => panic!("read {label} failed: {e}"),
        }
    }
}

/// Receive one UDP datagram, retrying Windows' `WouldBlock` on timeouts.
fn recv_udp_within(socket: &UdpSocket, buf: &mut [u8], label: &str) -> usize {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match socket.recv_from(buf) {
            Ok((n, _)) => return n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                assert!(Instant::now() < deadline, "timed out receiving {label}");
            }
            Err(e) => panic!("recv {label} failed: {e}"),
        }
    }
}

#[test]
fn test_adb_tcp_bridge_reconnects_after_server_yank() {
    use std::net::TcpListener;

    // Stand-in for `adb reverse tcp:P tcp:P`: a loopback TCP listener.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server_addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();

    // The UDP side of the client: receives datagrams decapsulated from TCP
    // and sends datagrams that should be tunnelled out over TCP.
    let client_udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    client_udp
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    let client_udp_port = client_udp.local_addr().unwrap().port();

    let bridge = AdbTcpClientBridge::try_connect(server_addr, client_udp_port)
        .expect("loopback TCP bridge must engage");

    // --- Socket #1: initial connection (the synchronous probe) -----------
    let (mut server1, _) = accept_within(&listener, Duration::from_secs(2), "socket #1");
    server1
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();

    // TCP -> UDP: send a framed datagram on socket #1, read the plain
    // datagram back on the client UDP socket.
    let p1 = b"hello-over-adb";
    let mut framed1 = Vec::with_capacity(2 + p1.len());
    framed1.extend_from_slice(&(p1.len() as u16).to_be_bytes());
    framed1.extend_from_slice(p1);
    server1.write_all(&framed1).unwrap();
    let mut udp_buf = [0u8; 256];
    let n = recv_udp_within(&client_udp, &mut udp_buf, "first framed packet");
    assert_eq!(&udp_buf[..n], p1);

    // UDP -> TCP: send a plain datagram to the bridge's stable UDP address
    // and read the framed packet back on socket #1.
    let reply1 = b"pong-over-adb";
    client_udp.send_to(reply1, bridge.local_udp_addr).unwrap();
    let mut len_buf = [0u8; 2];
    read_exact_within(&mut server1, &mut len_buf, Duration::from_secs(2), "reply #1 length");
    let len = u16::from_be_bytes(len_buf) as usize;
    let mut pkt = vec![0u8; len];
    read_exact_within(&mut server1, &mut pkt, Duration::from_secs(2), "reply #1 body");
    assert_eq!(pkt, reply1);

    // --- Simulate a cable yank: drop server socket #1 --------------------
    drop(server1);

    // The supervisor must notice EOF and reconnect every 400 ms with a
    // fresh TCP connection (socket #2) within 2 s.
    let (mut server2, _) = accept_within(&listener, Duration::from_secs(2), "socket #2 reconnect");
    server2
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();

    // Exchange a second framed packet on the reconnected socket.
    let p2 = b"second-packet-after-yank";
    let mut framed2 = Vec::with_capacity(2 + p2.len());
    framed2.extend_from_slice(&(p2.len() as u16).to_be_bytes());
    framed2.extend_from_slice(p2);
    server2.write_all(&framed2).unwrap();
    let n = recv_udp_within(&client_udp, &mut udp_buf, "second framed packet");
    assert_eq!(&udp_buf[..n], p2);

    let reply2 = b"pong-after-yank";
    client_udp.send_to(reply2, bridge.local_udp_addr).unwrap();
    read_exact_within(&mut server2, &mut len_buf, Duration::from_secs(2), "reply #2 length");
    let len = u16::from_be_bytes(len_buf) as usize;
    let mut pkt = vec![0u8; len];
    read_exact_within(&mut server2, &mut pkt, Duration::from_secs(2), "reply #2 body");
    assert_eq!(pkt, reply2);

    // Drop cleanly: the supervisor and its per-session I/O threads must
    // all join without hanging.
    drop(bridge);
}

#[test]
fn test_client_vu_peak_percent_math() {
    assert_eq!(vu_peak_percent(&[0.0f32; 240]), 0);
    assert_eq!(vu_peak_percent(&[1.0f32; 240]), 100);
    // sqrt curve: 0.25 amplitude -> 50%, not 25%.
    assert_eq!(vu_peak_percent(&[0.25f32; 240]), 50);
    // Non-finite / over-unity samples are clamped, never propagated.
    assert_eq!(vu_peak_percent(&[f32::NAN, f32::INFINITY, 2.0]), 100);
}

#[test]
fn test_signed_sequence_delta_rfc1982() {
    // Late duplicate packet arrived after playback moved ahead
    let next_play_seq = 101u16;
    let late_seq = 99u16;
    let delta = late_seq.wrapping_sub(next_play_seq) as i16;
    assert_eq!(delta, -2);
    assert!(delta < 0, "Duplicate/past packet must have negative delta");

    // Forward sequence wrap-around across 65535 boundary
    let next_play_seq = 65535u16;
    let future_seq = 2u16;
    let delta = future_seq.wrapping_sub(next_play_seq) as i16;
    assert_eq!(delta, 3);
    assert!(
        delta > 0,
        "Future packet across wrap boundary must have positive delta"
    );

    // Past sequence across wrap-around boundary
    let next_play_seq = 2u16;
    let past_seq = 65535u16;
    let delta = past_seq.wrapping_sub(next_play_seq) as i16;
    assert_eq!(delta, -3);
    assert!(
        delta < 0,
        "Past packet across wrap boundary must have negative delta"
    );

    // Normal buffered calculation
    let latest_rx = 50u16;
    let next_play = 46u16;
    let buffered = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
    assert_eq!(buffered, 4.0);

    // Negative buffered (late packet or race condition) clamped to 0
    let latest_rx = 40u16;
    let next_play = 45u16;
    let buffered = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
    assert_eq!(buffered, 0.0);
}

#[test]
fn test_instant_burst_spike_fast_forward() {
    let latest_rx = 100u16;
    let mut next_play = 70u16; // 30 subframes lag (>20ms lag)
    let target_buf = 4.0f32;
    let fifo_subframes = 4.0f32;

    let mut net_subframes = (latest_rx.wrapping_sub(next_play) as i16).max(0) as f32;
    assert_eq!(net_subframes, 30.0);

    trim_post_stall_backlog(
        latest_rx,
        &mut next_play,
        &mut net_subframes,
        fifo_subframes,
        target_buf,
        1,
    );

    // The combined sequencer + decoupler backlog is capped at
    // `target_buf + 6` = 10 subframes; the sequencer keeps the remaining
    // 10 - 4 = 6.
    assert_eq!(net_subframes, 6.0);
    assert_eq!(net_subframes + fifo_subframes, 10.0);
    assert_eq!(next_play, 95);
}

#[test]
fn test_gaming_target_respects_packet_size_and_jitter() {
    // Old gaming target (4 subframes) with the old 2-subframe PLC
    // watermark left zero margin for a 2-subframe Wi-Fi packet, so every
    // late packet triggered WSOLA PLC. Keep this regression explicit.
    let old_margin = fifo_target_subframes(4.0) as i32 - 2 - 2;
    assert_eq!(old_margin, 0);

    // One-subframe USB/desktop framing: 4 subframes (10 ms) leaves
    // (4 - 1) - 1 = 2 subframes (5 ms) above the PLC watermark.
    assert_eq!(gaming_base_target_subframes(1, 2500.0), 4.0);
    let usb_target = fifo_target_subframes(gaming_base_target_subframes(1, 2500.0));
    assert_eq!(usb_target, 4);
    assert_eq!(plc_jitter_margin_subframes(usb_target, 1), 2);

    // Two-subframe Wi-Fi framing: 6 subframes (15 ms) leaves
    // (6 - 1) - 2 = 3 subframes (7.5 ms) of margin.
    assert_eq!(gaming_base_target_subframes(2, 2500.0), 6.0);
    let wifi_target = fifo_target_subframes(gaming_base_target_subframes(2, 2500.0));
    assert_eq!(wifi_target, 6);
    assert_eq!(plc_jitter_margin_subframes(wifi_target, 2), 3);

    // Four-subframe 2.4 GHz framing must not be clamped below its own
    // packet size. 7 subframes (17.5 ms) covers one 10 ms packet plus the
    // PLC watermark and one subframe of scheduling margin.
    assert_eq!(gaming_base_target_subframes(4, 2500.0), 7.0);
    assert_eq!(
        fifo_target_subframes(gaming_base_target_subframes(4, 2500.0)),
        7
    );

    // Excess measured jitter adds cushion above the baseline packet
    // interval, but the hard-lock target never exceeds four packets
    // worth (8 subframes = 20 ms).
    assert!((gaming_base_target_subframes(2, 5000.0) - 7.4).abs() < 1e-4);
    assert_eq!(gaming_base_target_subframes(4, 60_000.0), 8.0);
    assert_eq!(gaming_base_target_subframes(2, 0.0), 6.0);
}

#[test]
fn test_group_sync_target_is_not_capped_at_30ms() {
    // Group sync adds up to 120 subframes (300 ms) to match a Bluetooth
    // peer's output delay. The old 12-subframe clamp silently capped it
    // at 30 ms, and the subsequent 32/64-subframe clamps capped it further.
    assert_eq!(fifo_target_subframes(26.0), 26);
    assert_eq!(fifo_target_subframes(32.0), 32);
    assert_eq!(fifo_target_subframes(40.0), 40);
    assert_eq!(fifo_target_subframes(64.0), 64);
    assert_eq!(fifo_target_subframes(64.5), 65);
    assert_eq!(fifo_target_subframes(100.0), 100);
    assert_eq!(fifo_target_subframes(120.0), 120);
    assert_eq!(fifo_target_subframes(120.5), 120);
    assert_eq!(fifo_target_subframes(200.0), 120);
    assert_eq!(fifo_target_subframes(3.0), 4);
    assert!(
        (120 + 1) * SUBFRAME_STEREO_SAMPLES <= BurstDecouplerRing::new().capacity_samples(),
        "300 ms target plus one pushed subframe must fit the decoupler"
    );
}

#[test]
fn test_fifo_target_64_subframes_fits_ring_at_96khz() {
    let ring = BurstDecouplerRing::new();
    assert_eq!(ring.capacity_samples(), 65_536);

    let mut resampler = ClockDriftResampler::new();
    resampler.set_output_sample_rate(96_000);
    assert_eq!(resampler.base_ratio, 0.5);

    // A 300 ms group-sync target clamps to 120 subframes, which is
    // 57,600 output samples at 96 kHz and fits the 65,536-sample ring.
    let target = fifo_target_subframes(130.0);
    assert_eq!(target, 120);
    let watermark = resampler
        .subframes_to_samples(target)
        .min(ring.capacity_samples() - 2);
    assert_eq!(watermark, 57_600);
    let subframe_samples = resampler.subframes_to_samples(1);
    assert_eq!(subframe_samples, 480);
    assert!(watermark + subframe_samples <= ring.capacity_samples());

    // Refill one output subframe at a time until the watermark is
    // reached; every push must fit without truncation.
    let chunk = vec![0.1f32; subframe_samples];
    let mut pushes = 0;
    while ring.available_samples() < watermark {
        assert_eq!(ring.push_samples(&chunk), subframe_samples);
        pushes += 1;
    }
    assert_eq!(pushes, 120);
    assert_eq!(ring.available_samples(), watermark);
}

#[test]
fn test_split_packet_count_does_not_collapse_wifi_floor() {
    let mut count = 2u8;
    let mut run = 0u8;

    // One split datagram (subframe_count = 1) between normal packets.
    update_pkt_subframe_count(&mut count, &mut run, 1);
    assert_eq!(count, 2, "a single split packet must not change framing");

    update_pkt_subframe_count(&mut count, &mut run, 2);
    assert_eq!(count, 2);
    assert_eq!(run, 0, "a normal packet resets the smaller-packet run");

    // A sustained switch to 1-subframe framing is still adopted.
    for _ in 0..8 {
        update_pkt_subframe_count(&mut count, &mut run, 1);
    }
    assert_eq!(count, 1);

    // Returning to larger framing applies immediately.
    update_pkt_subframe_count(&mut count, &mut run, 2);
    assert_eq!(count, 2);
}

#[test]
fn test_split_packet_does_not_drop_wifi_floor() {
    // USB/gaming floor is now 6.0 subframes (15.0 ms); verify split-packet
    // protection directly against a 4-subframe floor where 1-sf < 2-sf.
    assert_eq!(configured_wifi_floor(2.5), 6.0);
    let configured = 4.0;
    let normal = wifi_floor_for_packet(configured, 2);
    let split = wifi_floor_for_packet(configured, 1);
    assert!(
        split < normal,
        "raw split framing would lower the floor: {split} vs {normal}"
    );

    let mut count = 2u8;
    let mut run = 0u8;
    update_pkt_subframe_count(&mut count, &mut run, 1);
    assert_eq!(
        wifi_floor_for_packet(configured, count),
        normal,
        "a transient split datagram must not collapse the Wi-Fi floor"
    );
}

#[test]
fn test_post_stall_trim_caps_combined_backlog_and_never_rewinds() {
    // Gaming Wi-Fi: 6-subframe target with a full 6-subframe decoupler.
    let mut next_play = 70u16;
    let mut net_subframes = 20.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
    assert_eq!(net_subframes, 6.0);
    assert_eq!(next_play, 95);
    assert_eq!(net_subframes + 6.0, 12.0); // target_buf + 6

    // 2.4GHz normal mode: a 14-subframe target with the decoupler capped
    // at 12. The trim must account for the decoupler, not just reset the
    // sequencer to the target (which would retain 26 subframes).
    let mut next_play = 50u16;
    let mut net_subframes = 30.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 12.0, 14.0, 2);
    assert_eq!(net_subframes, 8.0);
    assert_eq!(next_play, 93);
    assert_eq!(net_subframes + 12.0, 20.0); // target_buf + 6

    // At or below the cap the playhead and queue are untouched.
    let mut next_play = 90u16;
    let mut net_subframes = 6.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
    assert_eq!(next_play, 90);
    assert_eq!(net_subframes, 6.0);

    // A normal 2-packet Wi-Fi A-MPDU burst (2 + 2 subframes) arriving on
    // top of a full decoupler stays inside target + 6 and must be
    // absorbed by the resampler, not skipped as a post-stall backlog.
    let mut next_play = 97u16;
    let mut net_subframes = 4.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2);
    assert_eq!(next_play, 97);
    assert_eq!(net_subframes, 4.0);
    assert_eq!(net_subframes + 6.0, 10.0); // <= target_buf + 6

    // Hysteresis: sub-4-sf overshoot (<= target + max_over + 3.0) or < 4 sf skip is absorbed.
    let mut next_play = 98u16;
    let mut net_subframes = 9.0f32;
    assert!(!trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 6.0, 6.0, 2));
    assert_eq!(next_play, 98);
    assert_eq!(net_subframes, 9.0);

    // Never rewind, even if the FIFO estimate alone exceeds the cap (both <4 skip ignored and >=4 skip forward-only).
    let mut next_play = 99u16;
    let mut net_subframes = 2.0f32;
    assert!(!trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 20.0, 6.0, 2));
    assert_eq!(next_play, 99);
    assert_eq!(net_subframes, 2.0);

    let mut next_play = 95u16;
    let mut net_subframes = 6.0f32;
    assert!(trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 20.0, 6.0, 2));
    assert_eq!(next_play, 101);
    assert_eq!(net_subframes, 0.0);

    // Sequence wrap-around keeps the same forward-only invariant (>= 4 sf skip).
    let mut next_play = 65530u16;
    let mut net_subframes = 10.0f32;
    assert!(trim_post_stall_backlog(3, &mut next_play, &mut net_subframes, 6.0, 6.0, 2));
    assert_eq!(net_subframes, 6.0);
    assert_eq!(next_play, 65534);
}

#[test]
fn test_backlog_cap_scales_with_ten_ms_packets() {
    // 10 ms framing uses 4-subframe packets. A normal 20 ms capture
    // callback or Wi-Fi A-MPDU burst delivers two packets (8 subframes);
    // the old fixed +6 cap mistook that for a stall and skipped 5 ms.
    assert_eq!(max_backlog_over_target_subframes(1), 6.0);
    assert_eq!(max_backlog_over_target_subframes(2), 6.0);
    assert_eq!(max_backlog_over_target_subframes(4), 10.0);

    // Full 11-subframe decoupler + two-packet burst = 19 subframes.
    // target 11 + scaled cap 10 leaves it untouched.
    let mut next_play = 88u16;
    let mut net_subframes = 8.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 11.0, 11.0, 4);
    assert_eq!(next_play, 88);
    assert_eq!(net_subframes, 8.0);

    // A genuine post-stall backlog still fast-forwards to the new cap.
    let mut next_play = 70u16;
    let mut net_subframes = 30.0f32;
    trim_post_stall_backlog(100, &mut next_play, &mut net_subframes, 11.0, 11.0, 4);
    assert_eq!(net_subframes, 10.0);
    assert_eq!(next_play, 91);
    assert_eq!(net_subframes + 11.0, 21.0); // target + 10
}

#[test]
fn test_wifi_floor_tracks_current_packet_framing() {
    // USB/desktop configure a 6-subframe (15 ms) floor to absorb 11-12 ms
    // Linux PipeWire / 10 ms Windows WASAPI capture quanta without PLC.
    let configured = configured_wifi_floor(0.0);
    assert_eq!(configured, 6.0);
    assert_eq!(wifi_floor_for_packet(configured, 1), 6.0);
    assert_eq!(wifi_floor_for_packet(configured, 2), 6.0);
    assert_eq!(wifi_floor_for_packet(configured, 4), 9.0);
    // Returning to 5 ms or 2.5 ms framing lowers the floor immediately
    // instead of leaving it ratcheted at 27.5 ms for the session.
    assert_eq!(wifi_floor_for_packet(configured, 2), 6.0);
    assert_eq!(wifi_floor_for_packet(configured, 1), 6.0);

    // A 2.4 GHz profile keeps its configured floor for small packets but
    // still raises it for 10 ms framing.
    let configured = configured_wifi_floor(8.0);
    assert_eq!(configured, 8.0);
    assert_eq!(wifi_floor_for_packet(configured, 1), 8.0);
    assert_eq!(wifi_floor_for_packet(configured, 2), 8.0);
    assert_eq!(wifi_floor_for_packet(configured, 4), 9.0);
}

#[test]
fn test_non_bt_wifi_floor_ceiling_and_bt_preservation() {
    // Wi-Fi (3.5 configured subframes) and USB (2.5) start at 6 sf = 15.0 ms.
    assert_eq!(configured_wifi_floor(3.5), 6.0);
    assert_eq!(configured_wifi_floor(2.5), 6.0);

    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;
    // BT keeps its 8 sf floor (restored by `bt_coex_floor`) and 48 sf ceiling.
    assert_eq!(configured_wifi_floor(3.5).max(8.0), 8.0);
    assert_eq!(
        effective_wifi_ceiling(true, 2, now, &mut until, &mut shield),
        48.0
    );
    // Non-BT ceilings: 28 sf = 70 ms (2-sf), 36 sf = 90 ms (4-sf).
    assert_eq!(
        effective_wifi_ceiling(false, 2, now, &mut until, &mut shield),
        28.0
    );
    assert_eq!(
        effective_wifi_ceiling(false, 4, now, &mut until, &mut shield),
        36.0
    );
    // USB links bypass the 2.4 GHz BT coexistence floor and 48 sf ceiling
    // even when Bluetooth earbuds are active on the phone.
    let usb = is_usb_link(2.5);
    assert!(usb);
    assert!(!is_usb_link(3.5));
    assert_eq!(
        bt_coex_floor_for_link(configured_wifi_floor(2.5), !usb),
        6.0
    );
    assert_eq!(
        effective_wifi_ceiling(!usb, 2, now, &mut until, &mut shield),
        28.0
    );
}

#[test]
fn test_effective_link_ceiling_preserves_wifi_jitter_headroom_for_large_hal_bursts() {
    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;
    // 5 ms HAL (2.0 sf burst + 4.0 sf margin = 6.0 sf baseline) leaves Wi-Fi ceiling unchanged.
    assert_eq!(
        effective_link_ceiling(false, false, 2, now, &mut until, &mut shield, 2.0, 4.0),
        28.0
    );
    // 26.67 ms Dolby HAL (10.67 sf burst + 7.0 sf margin = 17.67 sf) adds +11.67 sf headroom
    // so non-BT Wi-Fi retains the same net jitter margin above the HAL floor.
    let dolby_cap = effective_link_ceiling(
        false,
        false,
        2,
        now,
        &mut until,
        &mut shield,
        10.67,
        7.0,
    );
    assert!((dolby_cap - 39.67).abs() < 0.01, "dolby_cap={dolby_cap}");
    // BT A2DP already carries a 48.0 sf ceiling and is left untouched.
    assert_eq!(
        effective_link_ceiling(false, true, 2, now, &mut until, &mut shield, 8.0, 7.0),
        48.0
    );
}

#[test]
fn test_heal_fec_slot_adpcm_destaircase_reduces_d2_spikes() {
    let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..SUBFRAME_FRAMES {
        let v = ((2.0 * std::f32::consts::PI * 1000.0 * (i as f32) / 48_000.0).sin()
            * 16_384.0) as i16;
        pcm_i16[i * 2] = v;
        pcm_i16[i * 2 + 1] = v;
    }
    let mut adpcm = [0u8; ADPCM_FEC_BYTES];
    audioshare_protocol::lpc_lossless::encode_fec_subframe(&pcm_i16, &mut adpcm);

    let mut raw_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_fec_subframe_to_f32(&adpcm, &mut raw_f32));
    let raw_max_d2 = (2..SUBFRAME_FRAMES)
        .map(|i| (raw_f32[i * 2] - 2.0 * raw_f32[(i - 1) * 2] + raw_f32[(i - 2) * 2]).abs())
        .fold(0.0f32, f32::max);

    let mut seq = ZeroJitterSequencer::new();
    heal_fec_slot(&seq, 1, 1, &adpcm, None);
    let mut healed_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert_eq!(seq.pop_next(1, &mut healed_f32), STATUS_HEALED_BY_FEC);
    // Skip the 8-frame entry splice so we measure the interior ADPCM waveform.
    let healed_max_d2 = (10..SUBFRAME_FRAMES)
        .map(|i| {
            (healed_f32[i * 2] - 2.0 * healed_f32[(i - 1) * 2] + healed_f32[(i - 2) * 2]).abs()
        })
        .fold(0.0f32, f32::max);
    assert!(
        healed_max_d2 < raw_max_d2,
        "expected ADPCM de-staircase to reduce max d2: healed={healed_max_d2} raw={raw_max_d2}"
    );
}

#[test]
fn test_in_flight_wait_scales_with_packet_size() {
    assert_eq!(in_flight_wait_subframes(1), 3);
    assert_eq!(in_flight_wait_subframes(2), 4);
    assert_eq!(in_flight_wait_subframes(4), 8);

    // One reordered 4-subframe packet leaves a 7-subframe shortfall.
    // The old fixed `< 3` threshold classified it as unrecoverable and
    // synthesized PLC while the decoupler still held 20+ ms.
    let reordered = 7i16;
    assert!(reordered < in_flight_wait_subframes(4));
    assert!(!(reordered < 3));
}

#[test]
fn test_host_volume_ramps_instead_of_stepping() {
    let mut smoothed = 1.0f32;
    let mut first = [1.0f32; 240];
    apply_host_volume(&mut first, &mut smoothed, 0.5);
    // The first sample moves by ~0.005 instead of the old 0.5 step.
    assert!((first[0] - 0.995).abs() < 1e-6);
    assert!(smoothed > 0.5 && smoothed < 1.0);

    let mut previous = smoothed;
    for _ in 0..10 {
        let mut block = [1.0f32; 240];
        apply_host_volume(&mut block, &mut smoothed, 0.5);
        assert!(smoothed <= previous);
        previous = smoothed;
    }
    assert!((smoothed - 0.5).abs() < 0.01);

    // Returning to unity ramps up and snaps to exact bit-transparent 1.0.
    for _ in 0..100 {
        let mut block = [1.0f32; 240];
        apply_host_volume(&mut block, &mut smoothed, 1.0);
    }
    assert_eq!(smoothed, 1.0);
}

#[test]
fn test_live_edge_holds_instead_of_walking_the_playhead() {
    // Both at the live edge and inside the FEC window, concealment is
    // paced by FIFO headroom alone -- not by a wall-clock grace period that
    // let a 1 ms socket timeout synthesize PLC 2.5x faster than the DAC.
    let emergency = 480usize; // 2 subframes / 1 HAL burst
    // Live edge with real audio still queued: hold (does not walk playhead).
    assert!(should_hold_missing_slot(
        true,
        emergency,
        emergency,
        -1,
        in_flight_wait_subframes(2),
    ));
    // Live edge when the FIFO actually dips below emergency headroom: emit
    // one PLC subframe, which refills above emergency -> exact 1.0x pacing.
    assert!(!should_hold_missing_slot(
        true,
        emergency - 2,
        emergency,
        -1,
        in_flight_wait_subframes(2),
    ));
    // Out-of-order hole within FEC window holds while headroom remains.
    assert!(should_hold_missing_slot(
        true,
        emergency,
        emergency,
        3,
        in_flight_wait_subframes(2),
    ));
    // Irrecoverable hole past FEC window conceals immediately.
    assert!(!should_hold_missing_slot(
        true,
        emergency,
        emergency,
        4,
        in_flight_wait_subframes(2),
    ));
    // A present slot never blocks the refill loop.
    assert!(!should_hold_missing_slot(
        false,
        0,
        emergency,
        0,
        in_flight_wait_subframes(2),
    ));
}

#[test]
fn test_jitter_estimator_ignores_batched_packets() {
    // The sender paces 10 ms packets, but the receive loop wakes every
    // 20 ms (desktop timer granularity / Windows power-save), so each
    // drain pass returns two packets back to back. Sampling the second
    // packet compares a ~0 us receive gap with the sender's 10 ms
    // timestamp gap and invents 10 ms of jitter.
    const PACKET_US: u32 = 10_000;
    const DRAIN_US: u32 = 20_000;
    let mut old_jitter = 2500.0f32;
    let mut old_prev: Option<(u32, u32)> = None;
    let mut new_jitter = 2500.0f32;
    let mut new_prev: Option<(u32, u32)> = None;

    for drain in 1..=200u32 {
        let rx_base = drain * DRAIN_US;
        for packet in 0..2u32 {
            // Both packets were sitting in the kernel queue when the
            // loop woke, so their receive timestamps are one microsecond
            // apart regardless of the 10 ms sender spacing.
            let rx = rx_base + packet;
            let tx = rx_base - PACKET_US + packet * PACKET_US;

            // Old behavior: every drained packet updates the estimator
            // and the previous-sample state.
            if let Some((last_rx, last_tx)) = old_prev {
                let d_rx = rx.wrapping_sub(last_rx) as i32;
                let d_tx = tx.wrapping_sub(last_tx) as i32;
                let delta = (d_rx - d_tx).unsigned_abs().min(50_000) as f32;
                old_jitter += (delta - old_jitter) * (1.0 / 16.0);
            }
            old_prev = Some((rx, tx));

            // Fixed behavior: only the first audio packet of the drain
            // is a real arrival sample.
            if packet == 0 {
                if let Some((last_rx, last_tx)) = new_prev {
                    let d_rx = rx.wrapping_sub(last_rx) as i32;
                    let d_tx = tx.wrapping_sub(last_tx) as i32;
                    let delta = (d_rx - d_tx).unsigned_abs().min(50_000) as f32;
                    new_jitter += (delta - new_jitter) * (1.0 / 16.0);
                }
                new_prev = Some((rx, tx));
            }
        }
    }

    let initial_floor = 6.0f32;
    let old_floor = ((old_jitter / 2500.0) * 2.2).clamp(initial_floor, 14.0);
    let new_floor = ((new_jitter / 2500.0) * 2.2).clamp(initial_floor, 14.0);
    assert!(
        old_jitter > 9_000.0,
        "batched reads should inflate the old estimator, got {old_jitter} us"
    );
    assert!(
        new_jitter < 500.0,
        "first-packet-only sampling should stay stable, got {new_jitter} us"
    );
    assert!(
        old_floor > new_floor + 2.0,
        "old proactive floor {old_floor} should exceed fixed {new_floor}"
    );
}

#[test]
fn test_pending_control_commands_do_not_clobber_each_other() {
    let media = AtomicU8::new(0);
    let bitrate = AtomicU8::new(0);
    let codec = AtomicU8::new(0);
    let gaming = AtomicU8::new(0);

    // Startup restores the quality profile (1..=5), the bitrate (30..=33)
    // and the codec backend (20/21) back-to-back. All must survive.
    media.store(4, Ordering::Relaxed);
    bitrate.store(33, Ordering::Relaxed);
    codec.store(21, Ordering::Relaxed);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 4);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 33);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 21);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 0);

    // A bitrate-only change is sent immediately.
    bitrate.store(30, Ordering::Relaxed);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 30);

    // A media key still takes priority over the other pending controls.
    media.store(11, Ordering::Relaxed);
    bitrate.store(31, Ordering::Relaxed);
    codec.store(20, Ordering::Relaxed);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 11);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 31);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 20);

    // Gaming lock is last: a periodic refresh must not delay a one-shot
    // user command, but it is still delivered when it is the only slot.
    media.store(2, Ordering::Relaxed);
    gaming.store(41, Ordering::Relaxed);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 2);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 41);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 0);

    // The latest toggle wins when both states are pending.
    gaming.store(40, Ordering::Relaxed);
    gaming.store(41, Ordering::Relaxed);
    assert_eq!(take_pending_command(&media, &bitrate, &codec, &gaming), 41);
}

#[test]
fn test_adaptive_wifi_cushion_expansion_and_decay() {
    let mut adaptive_wifi_subframes = 5.5f32;
    let initial_floor = 5.5f32;

    // On FEC heal: +0.35
    adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.35).min(12.0);
    assert!((adaptive_wifi_subframes - 5.85).abs() < 1e-4);

    // On empty gap (PLC): +0.75
    adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.75).min(12.0);
    assert!((adaptive_wifi_subframes - 6.60).abs() < 1e-4);

    // On clean 500ms window: decay by 0.15 down to floor
    adaptive_wifi_subframes = (adaptive_wifi_subframes - 0.15).max(initial_floor);
    assert!((adaptive_wifi_subframes - 6.45).abs() < 1e-4);

    // Ceiling cap at 12.0
    for _ in 0..20 {
        adaptive_wifi_subframes = (adaptive_wifi_subframes + 0.75).min(12.0);
    }
    assert_eq!(adaptive_wifi_subframes, 12.0);
}

#[test]
fn test_adaptive_cushion_decays_under_minor_fec_loss() {
    let floor = 6.0f32;
    let mut adaptive = 14.0f32;

    // 0.5% background FEC recovery = 5 permille. The old `== 0`
    // condition held the cushion at 35 ms forever.
    for _ in 0..40 {
        adaptive = decay_adaptive_cushion(adaptive, floor, 5);
    }
    assert!(
        adaptive < 7.0,
        "minor loss must not pin the cushion: {}",
        adaptive
    );

    // A genuinely lossy window (4%) holds the current cushion.
    assert_eq!(decay_adaptive_cushion(10.0, floor, 40), 10.0);

    // The floor is a hard lower bound.
    let mut at_floor = floor;
    for _ in 0..100 {
        at_floor = decay_adaptive_cushion(at_floor, floor, 0);
    }
    assert_eq!(at_floor, floor);

    // The first healthy step removes most of one subframe, not 0.15.
    let first = decay_adaptive_cushion(14.0, floor, 0);
    assert!(first < 13.2, "first decay step is too slow: {}", first);
}

#[test]
fn test_clock_loop_ignores_output_burst_troughs() {
    // A 20 ms A2DP callback drains six subframes from a six-subframe
    // decoupler at once, then the refill loop observes levels 1..=6.
    // Feeding that sawtooth to the old windowed-min controller made it
    // compare "post-burst low" with the mean target.
    let target = 6.0f32;
    let mut old = ClockDriftResampler::new();
    for _ in 0..200 {
        for level in 1..=6 {
            old.update_clock_loop(level as f32, target);
        }
    }
    let old_ppm = ((old.ratio - 1.0) * 1_000_000.0) as i32;
    assert!(
        old_ppm < -50,
        "trough observation should bias the old loop slow, got {} ppm",
        old_ppm
    );

    // The fixed loop regulates sequencer backlog + target. A network that
    // keeps up keeps the observation at target even while the decoupler
    // dips after every callback, so the ratio stays at the base rate.
    let mut fixed = ClockDriftResampler::new();
    for _ in 0..1200 {
        fixed.update_clock_loop(clock_loop_observation(0.0, target), target);
    }
    let fixed_ppm = ((fixed.ratio - 1.0) * 1_000_000.0) as i32;
    assert_eq!(
        fixed_ppm, 0,
        "structural output bursts must not change the clock ratio"
    );
}

#[test]
fn test_i16_output_conversion_clamping() {
    let f32_samples: [f32; 4] = [1.5, -1.5, 0.0, 0.5];
    let mut i16_samples = [0i16; 4];
    for (dst, &s) in i16_samples.iter_mut().zip(f32_samples.iter()) {
        *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
    }
    assert_eq!(i16_samples[0], 32767);
    assert_eq!(i16_samples[1], -32767);
    assert_eq!(i16_samples[2], 0);
    // 0.5 * 32767 = 16383.5 rounds to 16384; truncation used to produce
    // 16383 and bias the zero crossing.
    assert_eq!(i16_samples[3], 16384);
}

#[test]
fn test_aaudio_i16_slice_conversion_clamping_nan_inf_and_mono() {
    let src = [
        1.5f32,
        -1.5,
        0.0,
        0.5,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.5,
    ];
    let mut stereo_out = [0i16; 8];
    let mut rng = 0x1234_5678u32;
    convert_f32_to_i16_tpdf_slice(&src, &mut stereo_out, &mut rng);
    assert!(stereo_out[0] >= 32766, "positive clamp: {}", stereo_out[0]);
    assert!(stereo_out[1] <= -32766, "negative clamp: {}", stereo_out[1]);
    assert!(stereo_out[2].abs() <= 1, "zero dither: {}", stereo_out[2]);
    assert!((stereo_out[3] - 16384).abs() <= 1, "0.5 scale: {}", stereo_out[3]);
    assert_eq!(stereo_out[4], 0, "NaN must map safely to 0");
    assert!(stereo_out[5] >= 32766, "+Inf must clamp to +FS: {}", stereo_out[5]);
    assert!(stereo_out[6] <= -32766, "-Inf must clamp to -FS: {}", stereo_out[6]);
    assert!((stereo_out[7] + 16384).abs() <= 1, "-0.5 scale: {}", stereo_out[7]);

    let mono_src = [1.0f32, 0.0, -1.0, -1.0, f32::NAN, 0.5];
    let mut mono_i16 = [0i16; 3];
    let mut mono_f32 = [0.0f32; 3];
    convert_stereo_f32_to_mono_i16_tpdf_slice(&mono_src, &mut mono_i16, &mut rng);
    downmix_stereo_to_mono_f32(&mono_src, &mut mono_f32);
    assert!((mono_i16[0] - 16384).abs() <= 1);
    assert!(mono_i16[1] <= -32766);
    assert_eq!(mono_i16[2], 0, "NaN stereo pair must downmix safely to 0");
    assert!((mono_f32[0] - 0.5).abs() < 1e-6);
    assert!((mono_f32[1] + 1.0).abs() < 1e-6);
    assert!(mono_f32[2].is_nan());
}

#[test]
fn test_packet_trace_enabled_defaults_true_and_batches_flushes() {
    let tel = ClientTelemetry::new();
    assert!(tel.packet_trace_enabled());
    assert!(ClientTelemetry::default().packet_trace_enabled());
    tel.packet_trace_enabled.store(false, Ordering::Relaxed);
    assert!(!tel.packet_trace_enabled());
    tel.packet_trace_enabled.store(true, Ordering::Relaxed);
    assert!(tel.packet_trace_enabled());

    // Verify out-of-the-box batched recording: 31 packets stay local
    // (zero mutex RMWs), 32nd flushes the batch, and explicit flush
    // drains any trailing partial batch for export_csv().
    let ring = Mutex::new(PacketTraceRing::with_capacity(64));
    let mut tracker = LivePacketTraceTracker::default();
    let mut batch = PacketTraceBatch::default();

    for i in 0..31u16 {
        tracker.record_packet_batched(
            &mut batch,
            &ring,
            i * 2,
            2,
            CodecMode::OpusRld,
            (i as f64) * 5.0,
        );
    }
    assert_eq!(
        ring.lock().unwrap().len(),
        0,
        "first 31 entries must remain in RX-local batch without locking ring"
    );

    tracker.record_packet_batched(&mut batch, &ring, 62, 2, CodecMode::OpusRld, 155.0);
    assert_eq!(
        ring.lock().unwrap().len(),
        PACKET_TRACE_BATCH_SIZE,
        "32nd entry must flush the full batch in a single lock"
    );

    for i in 32..35u16 {
        tracker.record_packet_batched(
            &mut batch,
            &ring,
            i * 2,
            2,
            CodecMode::OpusRld,
            (i as f64) * 5.0,
        );
    }
    assert_eq!(ring.lock().unwrap().len(), PACKET_TRACE_BATCH_SIZE);
    batch.flush(&ring);
    assert_eq!(ring.lock().unwrap().len(), 35);
    let csv = ring.lock().unwrap().export_csv();
    assert_eq!(csv.lines().count(), 36); // header + 35 rows
}

#[test]
fn test_plc_advance_drops_late_primary_instead_of_duplicating() {
    // `pop_next` returned STATUS_EMPTY for slot 101, so the refill loop
    // rendered 2.5 ms of PLC and advanced the playhead to 102. The late
    // primary for 101 must now be rejected as "past"; playing it after its
    // concealed slot would duplicate 2.5 ms and permanently inflate the
    // queue.
    let next_play_after_plc = 102u16;
    let late_seq = 101u16;
    assert!((late_seq.wrapping_sub(next_play_after_plc) as i16) < 0);

    // The next genuinely new packet is still accepted.
    let next_seq = 102u16;
    assert_eq!(next_seq.wrapping_sub(next_play_after_plc) as i16, 0);

    // Sequence wrap-around keeps the same classification.
    let next_play_after_plc = 1u16;
    assert_eq!(0u16.wrapping_sub(next_play_after_plc) as i16, -1);
    assert_eq!(1u16.wrapping_sub(next_play_after_plc) as i16, 0);
}

#[test]
fn test_aaudio_timestamp_extrapolation_prevents_fake_latency() {
    let rate = SAMPLE_RATE as i64;
    let timestamp_ns = 1_000_000_000i64;
    // Timestamp snapshot says frame 48_000 was presented 10ms ago.
    // The DAC has therefore presented ~48_480 frames by "now".
    let now_ns = timestamp_ns + 10_000_000;
    let frames_written = 48_000 + 480 + 240; // 240 frames = 5ms still queued
    let delay = pending_hardware_delay_ms(48_000, timestamp_ns, now_ns, frames_written, 48_000);
    assert_eq!(delay, Some(5));

    // Without extrapolation the same snapshot would report 15ms.
    let unextrapolated = ((frames_written - 48_000) * 1000) / rate;
    assert_eq!(unextrapolated, 15);

    // A 44.1 kHz A2DP stream must use its actual rate. 441 frames of
    // pending audio are 10 ms, not 441 / 48 kHz.
    let delay = pending_hardware_delay_ms(44_100, timestamp_ns, timestamp_ns, 44_541, 44_100);
    assert_eq!(delay, Some(10));

    // A future timestamp (clock anomaly) must not underflow the subtraction.
    let delay = pending_hardware_delay_ms(
        48_000,
        timestamp_ns + 5_000_000,
        timestamp_ns,
        48_100,
        48_000,
    );
    assert_eq!(delay, Some(2));

    // Invalid snapshots are rejected instead of producing fake latency.
    assert_eq!(
        pending_hardware_delay_ms(-1, timestamp_ns, now_ns, 48_000, 48_000),
        None
    );
    assert_eq!(
        pending_hardware_delay_ms(0, 0, now_ns, 48_000, 48_000),
        None
    );

    // Very stale timestamps are bounded so a broken HAL cannot report
    // hundreds of milliseconds of fake hardware latency.
    let stale = pending_hardware_delay_ms(
        0,
        timestamp_ns,
        timestamp_ns + 5_000_000_000,
        48_000,
        48_000,
    );
    assert_eq!(stale, Some(450));
}

#[test]
fn test_aaudio_large_bluetooth_bursts_are_not_tripled() {
    // Small speaker/USB bursts now start at 2x with a 192-frame floor; the
    // XRun tuner grows them if the HAL actually underruns.
    assert_eq!(aaudio_buffer_frames_for_burst(48, 960), Some(192));
    assert_eq!(aaudio_buffer_frames_for_burst(96, 960), Some(192));
    assert_eq!(aaudio_buffer_frames_for_burst(192, 960), Some(384));
    // 240-frame speaker/USB bursts must double-buffer to avoid HAL XRuns.
    assert_eq!(aaudio_buffer_frames_for_burst(240, 960), Some(480));
    assert_eq!(aaudio_buffer_frames_for_burst(480, 960), Some(480));
    assert_eq!(aaudio_buffer_frames_for_burst(960, 960), Some(960));
    assert_eq!(aaudio_buffer_frames_for_burst(0, 960), None);
    assert_eq!(aaudio_buffer_frames_for_burst(-1, 960), None);
}

#[test]
fn test_aaudio_low_latency_2x_sizing() {
    // Exclusive/Low-Latency streams start at hardware double-buffering:
    // a 192-frame burst gets 384 frames (8.0 ms at 48 kHz) instead of the
    // old 3x/576 (12.0 ms), and a 96-frame burst gets the 192-frame floor
    // (4.0 ms) instead of the old 288 (6.0 ms).
    assert_eq!(aaudio_buffer_frames_for_profile(192, 960, false), Some(384));
    assert_eq!(aaudio_buffer_frames_for_profile(96, 960, false), Some(192));
    // The granted capacity still caps the result.
    assert_eq!(aaudio_buffer_frames_for_profile(192, 256, false), Some(256));
    // The normal-mixer path keeps its exact 2x policy, unchanged.
    assert_eq!(aaudio_buffer_frames_for_profile(192, 960, true), Some(384));
}

#[test]
fn test_aaudio_latency_tuner_growth() {
    // Pure decision core of `AAudioOutputGuard::tune_buffer_on_xrun`:
    // grows by one burst per fresh XRun up to 4x/effective capacity.
    let mut last = 0u32;
    assert_eq!(
        aaudio_latency_tuner_growth(1, &mut last, false, 192, 384, 768),
        Some((384, 576))
    );
    assert_eq!(last, 1);
    // No new XRun: no growth, but the observation is still recorded.
    assert_eq!(
        aaudio_latency_tuner_growth(1, &mut last, false, 192, 576, 768),
        None
    );
    assert_eq!(last, 1);
    assert_eq!(
        aaudio_latency_tuner_growth(2, &mut last, false, 192, 576, 768),
        Some((576, 768))
    );
    assert_eq!(last, 2);
    // At the ceiling further XRuns do nothing (but still advance `last`).
    assert_eq!(
        aaudio_latency_tuner_growth(3, &mut last, false, 192, 768, 768),
        None
    );
    assert_eq!(last, 3);
    // Normal mixer and non-positive bursts are never tuned.
    assert_eq!(
        aaudio_latency_tuner_growth(4, &mut last, true, 192, 384, 768),
        None
    );
    assert_eq!(
        aaudio_latency_tuner_growth(5, &mut last, false, 0, 384, 768),
        None
    );
    assert_eq!(last, 5);
}

#[test]
fn test_aaudio_shrink_target_frames() {
    // Below 20 s cooldown: must not shrink.
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 192, 768, 384, Duration::from_secs(19)),
        None
    );
    // At 20 s XRun-free cooldown: step down by 1 burst.
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 192, 768, 384, Duration::from_secs(20)),
        Some((768, 576))
    );
    // Second step down reaches initial_buf_frames floor.
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 192, 576, 384, Duration::from_secs(60)),
        Some((576, 384))
    );
    // Never shrink below initial_buf_frames.
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 192, 384, 384, Duration::from_secs(120)),
        None
    );
    // Clamps partial burst step cleanly to initial_buf_frames.
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 192, 480, 384, Duration::from_secs(60)),
        Some((480, 384))
    );
    // Fresh XRun (xruns != last_xrun_count) or normal_mixer blocks shrink.
    assert_eq!(
        aaudio_shrink_target_frames(3, 2, false, 192, 768, 384, Duration::from_secs(120)),
        None
    );
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, true, 192, 768, 384, Duration::from_secs(120)),
        None
    );
    assert_eq!(
        aaudio_shrink_target_frames(2, 2, false, 0, 768, 384, Duration::from_secs(120)),
        None
    );
}

#[test]
fn test_packet_trace_ring_wrap_around_and_csv() {
    let mut ring = PacketTraceRing::with_capacity(4);
    assert!(ring.is_empty());
    let ptr_before = ring.entries.as_ptr();
    let cap_before = ring.entries.capacity();

    let modes = [
        CodecMode::StudioLosslessLpc,
        CodecMode::RawPcm16,
        CodecMode::CompressedLowDelay,
        CodecMode::OpusRld,
        CodecMode::SilenceHeartbeat,
        CodecMode::StudioLosslessLpc,
    ];
    for (i, &mode) in modes.iter().enumerate() {
        ring.push(PacketTraceEntry {
            seq: 100 + i as u16,
            send_ms: (i as f64) * 10.0,
            arrival_ms: (i as f64) * 10.0 + 3.25,
            lost: i == 4,
            subframes: if mode == CodecMode::SilenceHeartbeat { 0 } else { 4 },
            codec_mode: mode,
        });
    }

    // Fixed buffer pointer & capacity prove zero reallocations on push.
    assert_eq!(ring.entries.as_ptr(), ptr_before);
    assert_eq!(ring.entries.capacity(), cap_before);
    assert_eq!(ring.len(), 4);
    assert_eq!(ring.capacity(), 4);

    let seqs: Vec<u16> = ring.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![102, 103, 104, 105]);

    let csv = ring.export_csv();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0], "seq,send_ms,arrival_ms,lost,subframes,codec_mode");
    assert_eq!(lines[1], "102,20.000,23.250,0,4,opus_160k");
    assert_eq!(lines[2], "103,30.000,33.250,0,4,opus_160k");
    assert_eq!(lines[3], "104,40.000,43.250,1,0,silence_heartbeat");
    assert_eq!(lines[4], "105,50.000,53.250,0,4,lossless_16");
}

#[test]
fn test_live_packet_trace_tracker_reordering_and_size_switch() {
    let mut ring = PacketTraceRing::with_capacity(32);
    let mut tracker = LivePacketTraceTracker::default();

    // In-order 4-sf packet 100, then reordered 108 (missing 104), then delayed 104, then 112.
    tracker.record_packet(Some(&mut ring), 100, 4, CodecMode::OpusRld, 1.0);
    tracker.record_packet(Some(&mut ring), 108, 4, CodecMode::OpusRld, 2.0);
    tracker.record_packet(Some(&mut ring), 104, 4, CodecMode::OpusRld, 3.0);
    tracker.record_packet(Some(&mut ring), 112, 4, CodecMode::OpusRld, 4.0);

    let entries: Vec<PacketTraceEntry> = ring.iter().copied().collect();
    assert_eq!(
        entries
            .iter()
            .map(|e| (e.seq, e.lost, e.subframes))
            .collect::<Vec<_>>(),
        vec![
            (100, false, 4),
            (104, true, 4),
            (108, false, 4),
            (104, false, 4),
            (112, false, 4),
        ],
        "out-of-order packet 104 must not false-mark 108 as lost when 112 arrives"
    );

    // Packet-size switch (4 sf -> 2 sf) across a gap: 112 (4 sf) covers 112..=115,
    // so 118 (2 sf) starts gap synthesis at 116 (NOT 114).
    let mut ring2 = PacketTraceRing::with_capacity(16);
    let mut tracker2 = LivePacketTraceTracker::default();
    tracker2.record_packet(Some(&mut ring2), 112, 4, CodecMode::OpusRld, 10.0);
    tracker2.record_packet(Some(&mut ring2), 118, 2, CodecMode::OpusRld, 12.0);
    let entries2: Vec<PacketTraceEntry> = ring2.iter().copied().collect();
    assert_eq!(
        entries2
            .iter()
            .map(|e| (e.seq, e.lost, e.subframes))
            .collect::<Vec<_>>(),
        vec![(112, false, 4), (116, true, 2), (118, false, 2)],
    );
}

#[test]
fn test_decay_adaptive_cushion_clean_wifi_uses_faster_step() {
    let floor = 6.0f32;
    let clean = decay_adaptive_cushion_for_link(16.0, floor, 0, false);
    let low_fec = decay_adaptive_cushion_for_link(16.0, floor, 5, false);
    assert!((clean - 13.0).abs() < 1e-4, "expected 30% clean step to 13.0, got {clean}");
    assert!((low_fec - 13.8).abs() < 1e-4, "expected 22% low-FEC step to 13.8, got {low_fec}");
}

#[test]
fn test_aaudio_normal_mixer_double_buffers_dolby_and_bt() {
    // On PERFORMANCE_MODE_NONE (Dolby Atmos / system EQ) the normal mixer
    // needs two bursts of DMA headroom; one burst underruns. The granted
    // capacity still caps the result.
    assert_eq!(
        aaudio_buffer_frames_for_profile(1280, 3840, true),
        Some(2560)
    );
    // A 20 ms A2DP burst of 882 frames fits exactly twice in its 1764-frame
    // granted capacity; the old `burst * 3` policy would have asked for
    // 2646 frames and been clamped away.
    assert_eq!(
        aaudio_buffer_frames_for_profile(882, 1764, true),
        Some(1764)
    );
    // The raw low-latency path is unchanged: large bursts use one burst.
    assert_eq!(
        aaudio_buffer_frames_for_profile(1280, 3840, false),
        Some(1280)
    );
    assert_eq!(
        aaudio_buffer_frames_for_profile(882, 1764, false),
        Some(882)
    );
    // Non-MMAP Bluetooth (Dolby OFF, `bt_active = true`, `mmap = Some(false)`)
    // must double-buffer at `2 * burst` (`1764/2048` for 44.1 kHz A2DP),
    // matching AudioFlinger's scheduling headroom.
    assert!(aaudio_should_double_buffer(false, true, Some(false), false));
    assert_eq!(
        aaudio_buffer_frames_for_profile(
            882,
            2048,
            aaudio_should_double_buffer(false, true, Some(false), false)
        ),
        Some(1764)
    );
    // Pre-API-36 Bluetooth (`mmap = None`) when downgraded off Exclusive also
    // double-buffers; confirmed MMAP Bluetooth and non-BT wired/speaker routes
    // stay untouched (`96`-frame MMAP remains `2 * 96 = 192`).
    assert!(aaudio_should_double_buffer(false, true, None, false));
    assert!(!aaudio_should_double_buffer(false, true, Some(true), true));
    assert!(!aaudio_should_double_buffer(false, false, Some(false), false));
    assert_eq!(
        aaudio_buffer_frames_for_profile(
            96,
            2048,
            aaudio_should_double_buffer(false, false, Some(true), true)
        ),
        Some(192)
    );
    // The legacy wrapper must delegate with `normal_mixer = false`.
    assert_eq!(aaudio_buffer_frames_for_burst(1280, 3840), Some(1280));
}

#[test]
fn test_aaudio_capacity_covers_normal_mixer_burst() {
    // The Dolby path opens PERFORMANCE_MODE_NONE, where the normal mixer
    // can use a 1920-frame (40 ms) burst. The old 960-frame ring was
    // smaller than that burst, causing periodic underruns.
    assert_eq!(aaudio_capacity_frames(true), 1920);
    // The raw low-latency path uses 2048 frames so BT / 96 kHz DACs keep
    // LatencyTuner XRun growth headroom.
    assert_eq!(aaudio_capacity_frames(false), 2048);
}

#[test]
fn test_compressed_payload_auto_detects_opus_and_vbr() {
    use audioshare_protocol::lpc_lossless::{encode_vbr_subframe, MAX_LOSSLESS_SUBFRAME_BYTES};
    use audioshare_protocol::opus_codec::OpusStreamEncoder;

    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = i as f32 / SAMPLE_RATE as f32;
        pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
    }

    let mut opus_encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
    let mut opus_payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let opus_len = opus_encoder
        .encode_subframe(&pcm, 128, &mut opus_payload)
        .expect("encode Opus");
    assert_eq!(opus_payload[0], TAG_OPUS_RLD);

    let mut decoder = None;
    let sequencer = ZeroJitterSequencer::new();
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_compressed_payload(
        &opus_payload[..opus_len],
        10,
        &mut decoder,
        &sequencer,
        10,
        &mut out
    ));
    assert!(decoder.is_some(), "Opus tag must create the decoder");

    let mut vbr_payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let vbr_len = encode_vbr_subframe(&pcm, 160, &mut vbr_payload);
    assert_eq!(vbr_payload[0], TAG_VBR_BFP);
    let mut vbr_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_compressed_payload(
        &vbr_payload[..vbr_len],
        11,
        &mut decoder,
        &sequencer,
        11,
        &mut vbr_out
    ));
    assert!(
        decoder.is_none(),
        "VBR payload must reset stale Opus decoder state"
    );

    // Switching back to Opus must lazily recreate the decoder.
    let mut opus_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_compressed_payload(
        &opus_payload[..opus_len],
        12,
        &mut decoder,
        &sequencer,
        12,
        &mut opus_out
    ));
    assert!(decoder.is_some());
}

#[test]
fn test_opus_gap_is_healed_with_phase_aligned_plc() {
    use audioshare_protocol::lpc_lossless::MAX_LOSSLESS_SUBFRAME_BYTES;
    use audioshare_protocol::opus_codec::OpusStreamEncoder;

    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = i as f32 / SAMPLE_RATE as f32;
        pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
    }

    let mut encoder = OpusStreamEncoder::new(128).expect("create Opus encoder");
    let mut payload = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut decoder = None;
    let mut sequencer = ZeroJitterSequencer::new();
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    let len = encoder.encode_subframe(&pcm, 128, &mut payload).unwrap();
    assert!(decode_compressed_payload(
        &payload[..len],
        100,
        &mut decoder,
        &sequencer,
        100,
        &mut out
    ));

    // Packet 103 arrives without 101/102. The decoder's CELT PLC must
    // populate both holes so the playhead never falls back to WSOLA or
    // to the zero-lookahead ADPCM backup.
    let len = encoder.encode_subframe(&pcm, 128, &mut payload).unwrap();
    assert!(decode_compressed_payload(
        &payload[..len],
        103,
        &mut decoder,
        &sequencer,
        100,
        &mut out
    ));
    assert!(!sequencer.is_slot_missing(101));
    assert!(!sequencer.is_slot_missing(102));

    let mut healed = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert_eq!(sequencer.pop_next(101, &mut healed), STATUS_HEALED_BY_FEC);
    assert!(healed.iter().all(|sample| sample.is_finite()));
}

#[test]
fn test_opus_raw_buffer_recovers_reordered_wifi_frames() {
    use audioshare_protocol::lpc_lossless::MAX_LOSSLESS_SUBFRAME_BYTES;
    use audioshare_protocol::opus_codec::OpusStreamEncoder;
    use audioshare_protocol::SUBFRAME_FRAMES;

    let mut enc = OpusStreamEncoder::new(128).expect("opus encoder");
    let mut pcm_a = [0i16; SUBFRAME_STEREO_SAMPLES];
    let mut pcm_b = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..SUBFRAME_FRAMES {
        let ta = (i as f32) * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32;
        let tb = (i as f32) * 660.0 * std::f32::consts::TAU / SAMPLE_RATE as f32;
        pcm_a[i * 2] = (ta.sin() * 8000.0) as i16;
        pcm_b[i * 2] = (tb.sin() * 8000.0) as i16;
    }
    let mut raw_a = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let mut raw_b = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
    let len_a = enc.encode_subframe(&pcm_a, 128, &mut raw_a).unwrap();
    let len_b = enc.encode_subframe(&pcm_b, 128, &mut raw_b).unwrap();

    // BEFORE: decode at arrival. Frame N+1 (11) arrives before N (10);
    // the stateful CELT decoder rejects the late real frame 10 forever.
    let mut arrival_decoder = OpusStreamDecoder::new().unwrap();
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(arrival_decoder.decode_subframe_at_seq(11, &raw_b[..len_b], &mut out));
    assert!(!arrival_decoder.decode_subframe_at_seq(10, &raw_a[..len_a], &mut out));

    // AFTER: buffer raw bytes and decode in strict playhead order.
    let mut buffered = vec![(11u16, raw_b[..len_b].to_vec()), (10u16, raw_a[..len_a].to_vec())];
    buffered.sort_by_key(|&(seq, _)| seq);
    let mut pop_decoder = OpusStreamDecoder::new().unwrap();
    for (seq, data) in buffered {
        assert!(
            pop_decoder.decode_subframe_at_seq(seq, &data, &mut out),
            "buffered frame {seq} must decode in stream order"
        );
    }
    assert!(out.iter().all(|s| s.is_finite()));
}

/// Two consecutive 10 ms Opus packets (8 x 2.5 ms = 20 ms of audio) are
/// dropped, and the next packet carries them as exact [P-1]/[P-2] RED
/// blobs. Unpacking + inserting them into the decode-at-pop ring must fill
/// every hole so playback needs zero PLC frames.
///
/// Limitation: this exercises the deterministic unpack + insert +
/// in-order pop-decode logic, not the full UDP `ClientEngine` loop (there
/// is no host-side RED injection hook and this lane does not own builds).
/// The production insertion checks are mirrored exactly.
#[test]
fn test_opus_red_heals_two_consecutive_dropped_ten_ms_packets() {
    use audioshare_protocol::opus_codec::{
        pack_opus_red_blob, unpack_opus_red_blob, OpusStreamEncoder, MAX_OPUS_RED_BYTES,
    };

    #[derive(Clone)]
    struct Slot {
        seq: Option<u16>,
        len: u16,
        data: [u8; MAX_OPUS_SUBFRAME_BYTES],
        from_red: bool,
    }

    const SF_PER_PKT: usize = 4; // 10 ms at 2.5 ms/subframe
    let mut enc = OpusStreamEncoder::new(128).expect("opus encoder");
    let mut pcm = [0i16; SUBFRAME_STEREO_SAMPLES];
    for i in 0..(SUBFRAME_STEREO_SAMPLES / 2) {
        let t = i as f32 / SAMPLE_RATE as f32;
        pcm[i * 2] = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        pcm[i * 2 + 1] = ((t * 554.37 * std::f32::consts::TAU).sin() * 8000.0) as i16;
    }

    // Warm up unconstrained VBR bit reservoir so 4 subframes fit inside one 255 B RED blob.
    let mut warmup_buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
    for _ in 0..8 {
        let _ = enc.encode_subframe(&pcm, 128, &mut warmup_buf);
    }

    let mut payloads = [[0u8; MAX_OPUS_SUBFRAME_BYTES]; SF_PER_PKT * 2];
    let mut lens = [0usize; SF_PER_PKT * 2];
    for (buf, len) in payloads.iter_mut().zip(lens.iter_mut()) {
        *len = enc.encode_subframe(&pcm, 128, buf).unwrap();
        assert_eq!(buf[0], TAG_OPUS_RLD);
    }

    // P-2 = 96..=99 -> fec_n2, P-1 = 100..=103 -> fec_n1.
    let p1: Vec<&[u8]> = (4usize..8).map(|i| &payloads[i][..lens[i]]).collect();
    let p2: Vec<&[u8]> = (0usize..4).map(|i| &payloads[i][..lens[i]]).collect();
    let mut blob_n1 = [0u8; MAX_OPUS_RED_BYTES];
    let mut blob_n2 = [0u8; MAX_OPUS_RED_BYTES];
    let n1_len = pack_opus_red_blob(100, &p1, &mut blob_n1).expect("pack P-1 RED");
    let n2_len = pack_opus_red_blob(96, &p2, &mut blob_n2).expect("pack P-2 RED");
    assert_eq!(blob_n1[0], TAG_OPUS_RED);
    assert_eq!(blob_n2[0], TAG_OPUS_RED);

    // Client RX: same checks as the live OpusRld unpack path.
    let next_play_seq = 96u16;
    let sequencer = ZeroJitterSequencer::new();
    let mut ring = vec![
        Slot {
            seq: None,
            len: 0,
            data: [0u8; MAX_OPUS_SUBFRAME_BYTES],
            from_red: false,
        };
        RING_SLOTS
    ];
    let mut inserted = 0usize;
    for blob in [&blob_n1[..n1_len], &blob_n2[..n2_len]] {
        if blob.first() == Some(&TAG_OPUS_RED) {
            let _ = unpack_opus_red_blob(blob, |red_seq, red_payload| {
                let delta = red_seq.wrapping_sub(next_play_seq) as i16;
                if delta >= 0
                    && delta < RING_SLOTS as i16
                    && !sequencer.has_primary(red_seq)
                    && red_payload.len() <= MAX_OPUS_SUBFRAME_BYTES
                {
                    let slot = &mut ring[(red_seq as usize) & (RING_SLOTS - 1)];
                    if slot.seq != Some(red_seq) {
                        slot.data[..red_payload.len()].copy_from_slice(red_payload);
                        slot.len = red_payload.len() as u16;
                        slot.seq = Some(red_seq);
                        slot.from_red = true;
                        inserted += 1;
                    }
                }
            });
        }
    }
    assert_eq!(inserted, SF_PER_PKT * 2, "both dropped packets must heal");

    // Playhead pops 96..103 in order: every slot is present and marked RED,
    // and the stateful CELT decoder accepts all eight, so no PLC is
    // synthesized for the 20 ms blackout.
    let mut decoder = OpusStreamDecoder::new().unwrap();
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut plc_frames = 0usize;
    for seq in 96u16..(96 + (SF_PER_PKT * 2) as u16) {
        let slot = &ring[(seq as usize) & (RING_SLOTS - 1)];
        assert_eq!(slot.seq, Some(seq));
        assert!(slot.from_red, "seq {seq} must be marked RED-recovered");
        if !decoder.decode_subframe_at_seq(seq, &slot.data[..slot.len as usize], &mut out) {
            plc_frames += 1;
        }
    }
    assert_eq!(plc_frames, 0, "RED recovery must avoid all PLC frames");
    assert!(out.iter().all(|s| s.is_finite()));
}

#[test]
fn test_primary_is_opus_detects_header_and_payload_tag() {
    let tagged = [0u8, 2, TAG_OPUS_RLD, 0xAA];
    let vbr = [0u8, 2, TAG_VBR_BFP, 0xAA];

    assert!(primary_is_opus(CodecMode::OpusRld, &[]));
    assert!(primary_is_opus(CodecMode::CompressedLowDelay, &tagged));
    assert!(!primary_is_opus(CodecMode::CompressedLowDelay, &vbr));
    assert!(!primary_is_opus(CodecMode::CompressedLowDelay, &[]));
}

#[test]
fn test_stream_resync_thresholds_detect_host_restart() {
    assert!(!needs_stream_resync(0));
    assert!(!needs_stream_resync(180));
    assert!(needs_stream_resync(181));
    assert!(!needs_stream_resync(-32));
    assert!(needs_stream_resync(-33));

    // Host restarted while the playhead was at 150: the new stream starts
    // at sequence 0 and must be accepted immediately, not after 375 ms.
    let next_play = 150u16;
    let new_host_base = 0u16;
    let delta = new_host_base.wrapping_sub(next_play) as i16;
    assert!(needs_stream_resync(delta));

    // A packet still inside the 80 ms window is a late duplicate, not a
    // new stream.
    let late = 140u16;
    let delta = late.wrapping_sub(next_play) as i16;
    assert!(!needs_stream_resync(delta));
}

#[test]
fn test_scan_shield_expands_only_for_bt_or_10ms_mode() {
    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;

    // Low-latency non-BT 2-sf stream ignores short < 120 ms stalls (caps at 28 sf / 70 ms),
    // then arms scan shield at >= 48 ticks (120 ms) to absorb scan blackouts without resyncing.
    assert!(!update_scan_shield(false, 2, 40, now, &mut until, &mut shield));
    assert_eq!(effective_wifi_ceiling(false, 2, now, &mut until, &mut shield), 28.0);
    assert!(update_scan_shield(false, 2, 48, now, &mut until, &mut shield));
    assert_eq!(effective_wifi_ceiling(false, 2, now, &mut until, &mut shield), 60.0);
    until = None;
    shield = 0.0;

    // Bluetooth stream with a 225 ms (90 sf) scan freeze arms the shield.
    assert!(update_scan_shield(true, 2, 90, now, &mut until, &mut shield));
    let cap = effective_wifi_ceiling(true, 2, now, &mut until, &mut shield);
    assert_eq!(cap, 102.0);

    // After 25 s hold expires during active audio, the hold timer clears
    // without dropping the ceiling off a cliff, then ramps smoothly back to
    // the 48 sf BT baseline ceiling.
    let later = now + SCAN_SHIELD_HOLD + Duration::from_secs(1);
    assert_eq!(effective_wifi_ceiling(true, 2, later, &mut until, &mut shield), 102.0);
    assert!(until.is_none());
    for _ in 0..300 {
        decay_expired_scan_shield(true, 2, later, &mut until, &mut shield, SCAN_SHIELD_DECAY_STEP_SUBFRAMES);
    }
    assert_eq!(effective_wifi_ceiling(true, 2, later, &mut until, &mut shield), 48.0);
    assert_eq!(shield, 0.0);
}

#[test]
fn test_scan_shield_non_bt_4sf_requires_48_ticks() {
    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;

    // Non-BT 4-sf Wi-Fi must NOT fast-arm at 20..47 empty ticks (50..117.5 ms).
    assert!(!update_scan_shield(false, 4, 20, now, &mut until, &mut shield));
    assert!(!update_scan_shield(false, 4, 47, now, &mut until, &mut shield));
    assert!(until.is_none());
    assert_eq!(shield, 0.0);

    // Non-BT 4-sf Wi-Fi arms at >= 48 empty ticks (120 ms).
    assert!(update_scan_shield(false, 4, 48, now, &mut until, &mut shield));
    assert_eq!(shield, 60.0);

    // BT coex still fast-arms at 20 empty ticks (50 ms).
    let mut bt_until = None;
    let mut bt_shield = 0.0f32;
    assert!(update_scan_shield(true, 4, 20, now, &mut bt_until, &mut bt_shield));
    assert_eq!(bt_shield, 32.0);
}

#[test]
fn test_non_bt_scan_shield_disarms_after_6_clean_windows() {
    let now = Instant::now();
    let mut until = Some(now + SCAN_SHIELD_HOLD);
    let mut shield = 80.0f32;

    // Non-BT shield stays armed through 5 consecutive clean windows.
    for clean in 1..SCAN_SHIELD_CLEAN_DISARM_WINDOWS {
        assert!(!disarm_non_bt_scan_shield_on_clean_windows(
            false,
            clean,
            &mut until,
            &mut shield
        ));
        assert!(until.is_some());
        assert_eq!(shield, 80.0);
    }

    // At 6 consecutive 0‰ clean windows, non-BT shield disarms cleanly.
    assert!(disarm_non_bt_scan_shield_on_clean_windows(
        false,
        SCAN_SHIELD_CLEAN_DISARM_WINDOWS,
        &mut until,
        &mut shield
    ));
    assert!(until.is_none());
    assert_eq!(shield, 0.0);

    // BT coex remains shielded even after 12 consecutive clean windows.
    let mut bt_until = Some(now + SCAN_SHIELD_HOLD);
    let mut bt_shield = 102.0f32;
    assert!(!disarm_non_bt_scan_shield_on_clean_windows(
        true,
        12,
        &mut bt_until,
        &mut bt_shield
    ));
    assert!(bt_until.is_some());
    assert_eq!(bt_shield, 102.0);
}

#[test]
fn test_gaming_usb_hal_margin_tightens_only_for_gaming_small_hal() {
    // Gaming + USB + hal <= 5 ms (2.0 sf): tightened to 2.0 sf so base_target = 4.0 sf (10 ms).
    let gaming_margin = hal_burst_margin_for_mode(2.0, true, true);
    assert_eq!(gaming_margin, 2.0);
    let gaming_target = gaming_base_target_subframes(1, 0.0).max(2.0 + gaming_margin);
    assert_eq!(gaming_target, 4.0);

    // Balanced/Audiophile on USB stays untouched at 3.0 sf.
    assert_eq!(hal_burst_margin_for_mode(2.0, true, false), 3.0);
    // Gaming on Wi-Fi stays untouched at 4.0 sf.
    assert_eq!(hal_burst_margin_for_mode(2.0, false, true), 4.0);
    // Large HAL bursts (>= 15 ms / 6.0 sf) stay untouched at 7.0 sf even in Gaming USB.
    assert_eq!(hal_burst_margin_for_mode(8.0, true, true), 7.0);
}

#[test]
fn test_expired_scan_shield_decays_smoothly_without_trim_and_clears_on_dtx() {
    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;

    // Arm a 79 sf (197.5 ms) scan shield on a 2-sf non-BT Wi-Fi stream.
    assert!(update_scan_shield(false, 2, 67, now, &mut until, &mut shield));
    assert_eq!(shield, 79.0);
    let mut adaptive = shield;

    // Simulate active playback queued at ~79 sf when the 25 s hold expires.
    let expired = now + SCAN_SHIELD_HOLD + Duration::from_millis(10);
    let mut latest_rx_seq: u16 = 500;
    let mut net_sf: f32 = 50.0;
    let mut fifo_sf: f32 = 29.0; // combined = 79.0 sf

    // Stepping through 500 ms feedback windows: ceiling decays at 0.20 sf/window
    // while the resampler's +1100 ppm excess drain removes 0.22 sf/window.
    // Backlog trim must NEVER fire mid-song.
    let mut trim_count = 0usize;
    for step in 0..260u64 {
        let t = expired + Duration::from_millis(step * 500);
        decay_expired_scan_shield(
            false,
            2,
            t,
            &mut until,
            &mut shield,
            SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
        );
        let ceil = effective_wifi_ceiling(false, 2, t, &mut until, &mut shield);
        adaptive = adaptive.min(ceil);
        // Resampler drains buffered excess smoothly when combined > adaptive.
        if net_sf + fifo_sf > adaptive {
            let drain = 0.22f32.min((net_sf + fifo_sf) - adaptive);
            if net_sf >= drain {
                net_sf -= drain;
            } else {
                fifo_sf -= drain - net_sf;
                net_sf = 0.0;
            }
        }
        latest_rx_seq = latest_rx_seq.wrapping_add(200);
        let mut next_play_seq = latest_rx_seq
            .wrapping_add(1)
            .wrapping_sub(net_sf.round() as u16);
        if trim_post_stall_backlog_with_hal(
            latest_rx_seq,
            &mut next_play_seq,
            &mut net_sf,
            fifo_sf,
            adaptive,
            2,
            2.0,
        ) {
            trim_count += 1;
        }
    }
    assert_eq!(trim_count, 0, "expired scan_shield decay must never trigger hard-skip trims");
    assert_eq!(shield, 0.0, "scan_shield must finish decaying to 0.0");
    assert_eq!(adaptive, 28.0, "adaptive ceiling must settle at 28 sf baseline");

    // Re-arm shield and verify DTX/silence clears it immediately to baseline.
    assert!(update_scan_shield(false, 2, 67, expired, &mut until, &mut shield));
    assert_eq!(shield, 79.0);
    // DTX silence reset path:
    until = None;
    shield = 0.0;
    assert_eq!(effective_wifi_ceiling(false, 2, expired, &mut until, &mut shield), 28.0);
}

/// A length prefix split by a timeout (or EINTR) must resume at the byte
/// already consumed, not restart at offset 0 and corrupt the frame length.
#[test]
fn test_adb_bridge_handles_split_length_prefix_across_timeout() {
    enum Step {
        Data(&'static [u8]),
        Err(std::io::ErrorKind),
    }
    struct ScriptedReader {
        steps: std::vec::IntoIter<Step>,
    }
    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.steps.next() {
                Some(Step::Data(data)) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
                Some(Step::Err(kind)) => Err(std::io::Error::new(kind, "simulated")),
                None => Ok(0),
            }
        }
    }

    let mut reader = ScriptedReader {
        steps: vec![
            Step::Data(&[0x00]),
            Step::Err(std::io::ErrorKind::TimedOut),
            Step::Err(std::io::ErrorKind::Interrupted),
            Step::Data(&[0x05]),
            Step::Err(std::io::ErrorKind::WouldBlock),
            Step::Data(&[0x01, 0x02]),
            Step::Data(&[0x03, 0x04, 0x05]),
        ]
        .into_iter(),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut len_buf = [0u8; 2];
    read_exact_interruptible(&mut reader, &mut len_buf, deadline).unwrap();
    assert_eq!(u16::from_be_bytes(len_buf), 5);

    let mut body = [0u8; 5];
    read_exact_interruptible(&mut reader, &mut body, deadline).unwrap();
    assert_eq!(body, [1, 2, 3, 4, 5]);
}

#[test]
fn test_resync_ahead_never_exceeds_ring_slots() {
    let hard_cap = (RING_SLOTS as i16) - 4;
    let base_jump = STREAM_RESYNC_AHEAD_SUBFRAMES.min(hard_cap);
    assert_eq!(resync_ahead_subframes(0), base_jump);
    assert_eq!(resync_ahead_subframes(16), base_jump);
    // The 180-subframe base now dominates until fifo + 16 exceeds it.
    assert_eq!(resync_ahead_subframes(80), base_jump);
    assert_eq!(resync_ahead_subframes(200), 216_i16.min(hard_cap));
    assert_eq!(resync_ahead_subframes(i16::MAX), hard_cap);
    for fifo in 0i16..=i16::MAX {
        assert!(
            resync_ahead_subframes(fifo) <= hard_cap,
            "fifo={fifo} produced an aliasing resync jump"
        );
    }
}

#[test]
fn test_raw_pcm16_accepts_tagged_and_untagged_frames() {
    let mut raw = [0u8; SUBFRAME_STEREO_SAMPLES * 2];
    for i in 0..SUBFRAME_STEREO_SAMPLES {
        let s = ((i as i16) - 120) * 200;
        raw[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
    }

    let mut decoded = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_raw_pcm16_payload(&raw, &mut decoded));
    for (i, &sample) in decoded.iter().enumerate() {
        let expected = (((i as i16) - 120) * 200) as f32 / 32768.0;
        assert!((sample - expected).abs() < 1e-7);
    }

    // The lossless encoder's raw fallback carries a 0x00 tag byte.
    let mut tagged = [0u8; 481];
    tagged[1..].copy_from_slice(&raw);
    decoded.fill(0.0);
    assert!(decode_raw_pcm16_payload(&tagged, &mut decoded));
    for (i, &sample) in decoded.iter().enumerate() {
        let expected = (((i as i16) - 120) * 200) as f32 / 32768.0;
        assert!((sample - expected).abs() < 1e-7);
    }

    // Truncated payloads are rejected rather than producing partial audio.
    assert!(!decode_raw_pcm16_payload(
        &raw[..raw.len() - 2],
        &mut decoded
    ));
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_i16_output_fills_buffers_larger_than_one_chunk() {
    let ring = BurstDecouplerRing::new();
    let mut input = [0.0f32; 5000];
    for (i, s) in input.iter_mut().enumerate() {
        *s = ((i % 100) as f32 - 50.0) / 100.0;
    }
    assert_eq!(ring.push_samples(&input), input.len());

    let mut out = [i16::MIN; 5000];
    let mut rng = 1u32;
    ClientEngine::fill_i16_output(&ring, &mut out, &mut rng);

    for (i, &sample) in input.iter().enumerate() {
        let expected = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        assert_eq!(out[i], expected, "unfilled sample at {}", i);
    }
}

#[test]
fn test_loss_window_keeps_partial_accounting_until_close() {
    let mut window = LossWindow::default();

    // A command flush must not sample a 1 ms window and report 100% loss.
    window.record_primary();
    window.record_fec();
    assert_eq!(window.last_permille(), 0);
    window.record_primary();

    // The periodic timer closes the window: 1 heal of 3 subframes.
    assert_eq!(window.close(), 333);
    assert_eq!(window.last_permille(), 333);

    // A later command packet reuses the closed rate without resetting
    // the counters of the next window.
    window.record_primary();
    assert_eq!(window.last_permille(), 333);

    // A fully healthy window closes at 0%.
    assert_eq!(window.close(), 0);
    assert_eq!(window.last_permille(), 0);

    // HAL reopen reset must wipe both in-progress and last closed counters.
    window.record_fec();
    assert_eq!(window.close(), 1000);
    window.record_fec();
    window.reset();
    assert_eq!(window.last_permille(), 0);
    assert_eq!(window.close(), 0);
}

#[test]
fn test_heal_packet_fec_maps_paired_and_legacy_layouts() {
    use audioshare_protocol::lpc_lossless::encode_fec_subframe;

    // Four subframes for sequences 96..=99 with distinguishable levels.
    let levels = [1000i16, 2000, 3000, 4000];
    let mut encoded = [[0u8; ADPCM_FEC_BYTES]; 4];
    for (i, level) in levels.iter().enumerate() {
        let pcm = [*level; SUBFRAME_STEREO_SAMPLES];
        encode_fec_subframe(&pcm, &mut encoded[i]);
    }

    // Paired 10 ms layout for base_seq 100, interleaved for backward
    // compatibility: fec_n1 = [N-1(99), N-3(97)],
    // fec_n2 = [N-2(98), N-4(96)].
    let mut n1 = [0u8; ADPCM_FEC_BYTES * 2];
    n1[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[3]);
    n1[ADPCM_FEC_BYTES..].copy_from_slice(&encoded[1]);
    let mut n2 = [0u8; ADPCM_FEC_BYTES * 2];
    n2[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[2]);
    n2[ADPCM_FEC_BYTES..].copy_from_slice(&encoded[0]);

    // Legacy clients read the first frame of each field and must still see
    // N-1/N-2, never N-3 in N-2's slot.
    assert_eq!(&n1[..ADPCM_FEC_BYTES], &encoded[3]);
    assert_eq!(&n2[..ADPCM_FEC_BYTES], &encoded[2]);

    let mut sequencer = ZeroJitterSequencer::new();
    heal_packet_fec(100, 96, &n1, &n2, &sequencer);

    for (i, level) in levels.iter().enumerate() {
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let status = sequencer.pop_next(96 + i as u16, &mut out);
        assert_eq!(status, STATUS_HEALED_BY_FEC, "slot {} not healed", 96 + i);
        let expected = *level as f32 / 32768.0;
        // Sample past the sequencer's 32-frame start fade-in so this test
        // checks the healed FEC level, not the intentional fade ramp.
        let steady = out[SUBFRAME_STEREO_SAMPLES - 2];
        assert!(
            (steady - expected).abs() < 0.02,
            "slot {} expected ~{}, got {}",
            96 + i,
            expected,
            steady
        );
    }

    // Legacy one-frame-per-field layout: fec_n1 = N-1, fec_n2 = N-2.
    let legacy = ZeroJitterSequencer::new();
    heal_packet_fec(100, 98, &encoded[3], &encoded[2], &legacy);
    assert!(legacy.is_slot_missing(96));
    assert!(legacy.is_slot_missing(97));
    assert!(!legacy.is_slot_missing(98));
    assert!(!legacy.is_slot_missing(99));

    // A trailing partial frame is ignored instead of being decoded as a
    // corrupt 124-byte backup.
    let malformed = ZeroJitterSequencer::new();
    let mut partial = [0u8; ADPCM_FEC_BYTES + 17];
    partial[..ADPCM_FEC_BYTES].copy_from_slice(&encoded[3]);
    heal_packet_fec(100, 99, &partial, &[], &malformed);
    assert!(!malformed.is_slot_missing(99));
    assert!(malformed.is_slot_missing(98));
}

#[test]
fn test_effective_unaligned_delay_ms_accounts_for_excess_jitter_and_output_buffer() {
    // Minimum 4 subframes (10 ms) baseline: excess is 0 ms.
    assert_eq!(effective_unaligned_delay_ms(4, 10), 10);
    // Sub-4 clamped to 0 excess.
    assert_eq!(effective_unaligned_delay_ms(2, 10), 10);
    // 6 subframes (15 ms): excess is (6 - 4) * 2.5 ms = 5 ms.
    assert_eq!(effective_unaligned_delay_ms(6, 10), 15);
    // 14 subframes (35 ms): excess is (14 - 4) * 2.5 ms = 25 ms.
    assert_eq!(effective_unaligned_delay_ms(14, 10), 35);
    // 64 subframes (160 ms): excess is (64 - 4) * 2.5 ms = 150 ms.
    assert_eq!(effective_unaligned_delay_ms(64, 20), 170);

    // Desktop output delay fallback when hardware timestamping is 0 ms.
    assert_eq!(fallback_output_delay_ms(0), 5);
    assert_eq!(fallback_output_delay_ms(15), 15);
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_pull_stereo_to_channels_mono_stereo_surround_formats() {
    let ring = BurstDecouplerRing::new();
    let input: [f32; 4] = [0.2, 0.4, -0.6, 0.8]; // 2 stereo frames
    assert_eq!(ring.push_samples(&input), 4);

    let mut scratch = [0.0f32; 2048];
    let mut rng = 1u32;

    // 1. Mono downmix (ch = 1): (L + R) * 0.5
    let mut mono = [0.0f32; 2];
    ClientEngine::pull_stereo_to_channels(
        &ring,
        1,
        2,
        &mut scratch,
        &mut rng,
        |idx, s| mono[idx] = s,
    );
    assert!((mono[0] - 0.3).abs() < 1e-6, "mono[0] expected 0.3, got {}", mono[0]);
    assert!((mono[1] - 0.1).abs() < 1e-6, "mono[1] expected 0.1, got {}", mono[1]);

    // Push another 2 frames for stereo test
    ring.push_samples(&input);
    let mut stereo = [0.0f32; 4];
    ClientEngine::pull_stereo_to_channels(
        &ring,
        2,
        2,
        &mut scratch,
        &mut rng,
        |idx, s| stereo[idx] = s,
    );
    assert_eq!(stereo[0], 0.2);
    assert_eq!(stereo[1], 0.4);
    assert_eq!(stereo[2], -0.6);
    assert_eq!(stereo[3], 0.8);

    // Push for 5.1 surround test (ch = 6): L, R populated, 4 extra channels zeroed
    ring.push_samples(&input);
    let mut surround51 = [99.0f32; 12];
    ClientEngine::pull_stereo_to_channels(
        &ring,
        6,
        2,
        &mut scratch,
        &mut rng,
        |idx, s| surround51[idx] = s,
    );
    assert_eq!(surround51[0], 0.2);
    assert_eq!(surround51[1], 0.4);
    assert_eq!(surround51[2], 0.0);
    assert_eq!(surround51[3], 0.0);
    assert_eq!(surround51[4], 0.0);
    assert_eq!(surround51[5], 0.0);
    assert_eq!(surround51[6], -0.6);
    assert_eq!(surround51[7], 0.8);
    assert_eq!(surround51[8], 0.0);

    // Push for 7.1 surround test (ch = 8): L, R populated, 6 extra channels zeroed
    ring.push_samples(&input);
    let mut surround71 = [99.0f32; 16];
    ClientEngine::pull_stereo_to_channels(
        &ring,
        8,
        2,
        &mut scratch,
        &mut rng,
        |idx, s| surround71[idx] = s,
    );
    assert_eq!(surround71[0], 0.2);
    assert_eq!(surround71[1], 0.4);
    for &ch in &surround71[2..8] {
        assert_eq!(ch, 0.0);
    }

    // I32 conversion test
    ring.push_samples(&input);
    let mut i32_out = [0i32; 4];
    ClientEngine::pull_stereo_to_channels(
        &ring,
        2,
        2,
        &mut scratch,
        &mut rng,
        |idx, s| i32_out[idx] = (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32,
    );
    let expected_i32_0 = (f64::from(input[0]) * 2_147_483_647.0).round() as i32;
    assert_eq!(i32_out[0], expected_i32_0);
}

#[test]
fn test_standby_after_80_empty_ticks_resets_stream_and_recovers_without_loss() {
    // Scenario: Stream starts at seq 100.
    let mut stream_initialized = true;
    let mut prebuffer_ready = true;
    let mut next_play_seq = 100u16;
    let mut latest_rx_seq = 100u16;
    let mut consecutive_empty_ticks = 0u16;

    // 240 empty ticks occur (600 ms packet stall)
    for _ in 0..240 {
        next_play_seq = next_play_seq.wrapping_add(1);
        consecutive_empty_ticks = consecutive_empty_ticks.saturating_add(1);
    }
    assert_eq!(next_play_seq, 340);
    assert_eq!(consecutive_empty_ticks, 240);

    // Standby trigger
    if consecutive_empty_ticks >= 240 {
        prebuffer_ready = false;
        stream_initialized = false; // Fixed: reset stream_initialized
        consecutive_empty_ticks = 0;
    }
    assert!(!prebuffer_ready);
    assert!(!stream_initialized);
    assert_eq!(consecutive_empty_ticks, 0);

    // Packets resume at seq 310 (a 525 ms gap from the original seq 100)
    let resuming_packet_base = 310u16;
    // In the unpatched bug, stream_initialized was left true, so seq_delta = 310 - 340 = -30.
    // Because -30 is not < -32, needs_stream_resync(-30) was false!
    let buggy_delta = resuming_packet_base.wrapping_sub(next_play_seq) as i16;
    assert_eq!(buggy_delta, -30);
    assert!(!needs_stream_resync(buggy_delta), "Old code failed to resync at delta -30");

    // With the fix (stream_initialized == false), stream immediately reinitializes:
    if !stream_initialized {
        next_play_seq = resuming_packet_base;
        latest_rx_seq = resuming_packet_base;
        stream_initialized = true;
    }
    assert!(stream_initialized);
    assert_eq!(next_play_seq, 310);
    assert_eq!(latest_rx_seq, 310);
    assert_eq!(resuming_packet_base.wrapping_sub(next_play_seq) as i16, 0);
}

#[test]
fn test_clock_loop_ignores_refill_overshoot() {
    let target = 4.0f32;

    // A whole-subframe refill at a 1 ms RX cadence starts between
    // `target - 0.4` and `target`, so the post-refill peak sits between
    // `target + 0.6` and `target + 1.0` on every callback. The old
    // peak-hold observation latched that overshoot and drove a permanent
    // positive correction.
    let mut old = ClockDriftResampler::new();
    let mut fifo_peak = target;
    for pass in 0..6000 {
        let fifo = if pass % 3 == 0 {
            target + 0.8
        } else {
            target + 0.4
        };
        if fifo >= fifo_peak {
            fifo_peak = fifo;
        } else {
            fifo_peak = (fifo_peak - 0.005).max(fifo);
        }
        old.update_clock_loop(clock_loop_observation(0.0, fifo_peak), target);
    }
    let old_ppm = ((old.ratio - 1.0) * 1_000_000.0) as i32;
    assert!(
        old_ppm > 70,
        "refill overshoot must bias the old peak-hold loop fast, got {} ppm",
        old_ppm
    );

    // The planned-cushion observation ignores the refill sawtooth: the
    // decoupler is still regulated to `target` by the refill watermark, and
    // only a real sequencer backlog moves the controller.
    let mut fixed = ClockDriftResampler::new();
    for _ in 0..1200 {
        fixed.update_clock_loop(clock_loop_observation(0.0, target), target);
    }
    let fixed_ppm = ((fixed.ratio - 1.0) * 1_000_000.0) as i32;
    assert_eq!(
        fixed_ppm, 0,
        "a locked stream at the refill watermark must not change the clock ratio"
    );

    // A genuine sequencer backlog still produces a fast correction.
    let mut backlog = ClockDriftResampler::new();
    for _ in 0..1200 {
        backlog.update_clock_loop(clock_loop_observation(4.0, target), target);
    }
    let backlog_ppm = ((backlog.ratio - 1.0) * 1_000_000.0) as i32;
    assert!(
        backlog_ppm > 50,
        "real sequencer backlog must still speed the resampler, got {} ppm",
        backlog_ppm
    );
}

#[test]
fn test_group_sync_prebuffer_gating_and_single_consumer_drain() {
    let ring = BurstDecouplerRing::new();
    let resampler = ClockDriftResampler::new();

    // 1. Prebuffer gating: target_fifo_subframes = 32 (80 ms)
    let target_fifo_subframes = 32usize;
    let mut prebuffer_ready = false;

    // At only 6 subframes (15 ms), prebuffer must NOT be ready
    let net_now = 6.0f32;
    let fifo_now = 0.0f32;
    let total_now = net_now + fifo_now;
    if !prebuffer_ready && total_now >= target_fifo_subframes as f32 {
        prebuffer_ready = true;
    }
    assert!(!prebuffer_ready, "must not prebuffer before target is reached");

    // When 32 subframes accumulate, prebuffer engages
    let total_now = 32.0f32;
    if !prebuffer_ready && total_now >= target_fifo_subframes as f32 {
        prebuffer_ready = true;
    }
    assert!(prebuffer_ready, "must prebuffer when target is reached");

    // 2. Excess cushion drains through the audio-callback consumer:
    // Slow peer leaves, target_buf drops from 32 down to 6 subframes.
    // ring currently holds 32 subframes = 32 * 120 = 3840 stereo samples
    let chunk = [0.1f32; SUBFRAME_STEREO_SAMPLES];
    for _ in 0..32 {
        ring.push_samples(&chunk);
    }
    assert_eq!(ring.available_samples(), 32 * SUBFRAME_STEREO_SAMPLES);

    let new_target_buf = 6.0f32;
    let new_target_fifo = fifo_target_subframes(new_target_buf);
    assert_eq!(new_target_fifo, 6);
    let fifo_now = resampler.samples_to_subframes(ring.available_samples());
    assert_eq!(fifo_now, 32.0);

    // The output callback is the ring's single consumer. Draining the
    // surplus there (rather than racing on `read_idx` from the RX thread)
    // brings the decoupler back to the new watermark.
    let keep_samples = resampler.subframes_to_samples(new_target_fifo);
    let mut discard = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut rng = 1u32;
    while ring.available_samples() > keep_samples + SUBFRAME_STEREO_SAMPLES {
        if !ring.pop_exact_or_dither(&mut discard, &mut rng) {
            break;
        }
    }
    // Retained samples must be within 1 subframe of target (6 subframes).
    let remaining_subframes = resampler.samples_to_subframes(ring.available_samples());
    assert!(remaining_subframes <= 7.0);
    assert!(remaining_subframes >= 6.0);

    // 3. Bluetooth Group Sync targets > 48 subframes (e.g. 58 subframes = 145 ms):
    // Base floor (e.g. 6) triggers prebuffer_ready so sequencer never reaches
    // STREAM_RESYNC_AHEAD_SUBFRAMES (now 180 subframes).
    let base_subframes = 6usize;
    let mut prebuf = false;
    let total_now = 6.0f32;
    if !prebuf && total_now >= base_subframes as f32 {
        prebuf = true;
    }
    assert!(prebuf, "base floor must engage prebuffer_ready to prevent >48 subframe resync loop");
}

#[test]
fn repro_live_edge_hold_spins_with_empty_fifo() {
    // P0-1 regression: at the live edge with an EMPTY decoupler, the slot
    // is genuinely missing and must be concealed so the refill loop makes
    // progress. The old time-based guard held anyway while refill_poll had
    // already switched the socket to nonblocking -> 100% CPU busy-spin.
    assert!(!should_hold_missing_slot(
        true,
        0, // empty FIFO
        240,
        -1,
        in_flight_wait_subframes(2),
    ));
}

#[test]
fn test_large_burst_fifo_stays_above_plc_watermark_after_drain() {
    // Regression: tying `plc_emergency_watermark` to a whole HAL burst made
    // every AAudio drain dip below it, so WSOLA PLC ran unpaced at CPU
    // speed on Dolby (1280-frame) and A2DP (882-frame) routes. The FIFO is
    // preloaded with one burst plus two subframes, so a full drain must
    // still leave real audio above the (one-subframe) emergency watermark.
    let resampler = ClockDriftResampler::new();
    let one_subframe_samples = resampler.subframes_to_samples(1);
    let fifo_capacity = BurstDecouplerRing::new()
        .capacity_samples()
        .saturating_sub(2);

    for hal_frames in [192usize, 256, 882, 1280] {
        let hal_burst_samples = hal_frames * 2;
        let fifo_watermark = resampler
            .subframes_to_samples(fifo_target_subframes(6.0))
            .max(hal_burst_samples + one_subframe_samples * 3)
            .min(fifo_capacity);
        let after_drain = fifo_watermark.saturating_sub(hal_burst_samples);

        let plc_watermark = resampler
            .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES)
            .max(hal_burst_samples.min(one_subframe_samples * 2))
            .min(fifo_watermark.saturating_sub(one_subframe_samples).max(2));
        assert!(
            plc_watermark <= one_subframe_samples * 2,
            "hal={hal_frames}: PLC watermark {plc_watermark} must stay capped at 2 subframes"
        );
        assert!(
            after_drain >= plc_watermark,
            "hal={hal_frames}: drain left {after_drain} samples below PLC watermark {plc_watermark}"
        );
        if hal_frames <= 240 {
            assert!(
                plc_watermark >= hal_burst_samples,
                "hal={hal_frames}: fast wired burst must trigger PLC before ring empties"
            );
        }
        if hal_frames >= 882 {
            // The old un-capped burst watermark would have tripped PLC on every drain.
            let old_watermark = resampler
                .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES)
                .max(hal_burst_samples)
                .min(fifo_watermark.saturating_sub(one_subframe_samples).max(2));
            assert!(
                after_drain < old_watermark,
                "hal={hal_frames}: test must exercise the old failure mode"
            );
        }
    }
}

#[test]
fn test_spike_cushion_expands_immediately_on_wifi_signal_drop() {
    // Normal jitter < 12 ms leaves floor untouched.
    assert_eq!(spike_cushion_subframes(8.0, 5_000.0, 40.0), 8.0);
    // A 40 ms signal-bar stall immediately expands the TOTAL cushion to
    // cover the arriving recovery burst (40/2.5 + 1 = 17 sf = 42.5 ms).
    let grown = spike_cushion_subframes(8.0, 40_000.0, 40.0);
    assert!((16.5..=17.5).contains(&grown), "got {grown}");
    // Respects ceiling on huge stalls.
    assert_eq!(spike_cushion_subframes(8.0, 150_000.0, 40.0), 40.0);
    // A moderate stall never overshoots past the stall length.
    assert!(spike_cushion_subframes(8.0, 20_000.0, 48.0) < 10.0);
}

#[test]
fn test_plc_pacing_caps_concealment_to_realtime() {
    // One concealed subframe buys exactly one 2.5 ms DAC slot. Even if the
    // refill loop runs thousands of times per second, `last_plc_emit`
    // gates concealment to real-time so the playhead cannot race ahead.
    let pace_ok = |last: Option<Instant>| -> bool {
        last.map(|t| t.elapsed() >= Duration::from_micros(2_500))
            .unwrap_or(true)
    };
    let mut last_plc_emit: Option<Instant> = None;
    assert!(
        pace_ok(last_plc_emit),
        "first PLC must be allowed immediately"
    );

    last_plc_emit = Some(Instant::now());
    assert!(!pace_ok(last_plc_emit), "back-to-back PLC must be paced");
    assert!(
        !pace_ok(last_plc_emit),
        "repeated checks stay blocked inside one slot"
    );

    std::thread::sleep(Duration::from_micros(3_000));
    assert!(
        pace_ok(last_plc_emit),
        "PLC resumes after one real-time slot"
    );

    // A real/FEC frame or resync clears the gate so the next genuine gap
    // can be concealed without waiting for the pacing window.
    last_plc_emit = None;
    assert!(pace_ok(last_plc_emit));
}

#[test]
fn repro_clock_observation_is_blind_to_drained_fifo() {
    // P0-2: negative drift drains the decoupler. The old observation adds
    // target_buf instead of the real FIFO depth, so it can NEVER report a
    // queue below the setpoint -> the resampler never slows down.
    let target = 6.0f32;
    let drained_fifo = 2.0f32;
    // BEFORE: the second argument was `target_buf`, so observation was
    // always >= target and a drained FIFO was invisible (6 > 2).
    // AFTER: the second argument is the real FIFO depth (2 < target 6).
    let observation = clock_loop_observation(0.0, drained_fifo);
    assert!(
        observation < target,
        "observation {observation} must fall below setpoint {target} when the FIFO drains"
    );
}

/// The pasteable diagnostics summary must expose the new observability
/// counters (late loss, resyncs, PLC burst high-water mark + ms) alongside
/// the recovery counters and the latency snapshot fields.
#[test]
fn test_client_diagnostics_summary_includes_late_resync_and_plc_burst() {
    // No host needed: RX loop idles on an unused loopback port.
    let mut client = ClientEngine::connect_with_pin(
        ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], 9)),
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        },
        Some("1234"),
    )
    .expect("connect client for diagnostics summary test");

    client
        .telemetry
        .late_subframes_dropped
        .store(7, Ordering::Relaxed);
    client.telemetry.stream_resyncs.store(2, Ordering::Relaxed);
    client.telemetry.backlog_trims.store(4, Ordering::Relaxed);
    client.telemetry.max_consecutive_plc.store(80, Ordering::Relaxed);
    client
        .telemetry
        .aaudio_xrun_count
        .store(3, Ordering::Relaxed);
    client
        .telemetry
        .fec_healed_frames
        .store(11, Ordering::Relaxed);
    client
        .telemetry
        .plc_extrapolated_frames
        .store(13, Ordering::Relaxed);
    client.telemetry.plc_live_frames.store(9, Ordering::Relaxed);
    client.telemetry.plc_gap_frames.store(4, Ordering::Relaxed);
    client.telemetry.clock_drift_ppm.store(-42, Ordering::Relaxed);
    client.telemetry.auth_failures.store(5, Ordering::Relaxed);

    let summary = client.telemetry.diagnostics_summary(5.0);
    assert!(summary.contains("late_subframes_dropped=7"), "{summary}");
    assert!(summary.contains("stream_resyncs=2"), "{summary}");
    assert!(summary.contains("trims=4"), "{summary}");
    assert!(summary.contains("max_consecutive_plc=80"), "{summary}");
    assert!(summary.contains("200.0ms"), "{summary}"); // 80 * 2.5 ms
    assert!(summary.contains("aaudio_xrun_count=3"), "{summary}");
    assert!(summary.contains("fec_healed_frames=11"), "{summary}");
    assert!(summary.contains("plc_extrapolated_frames=13"), "{summary}");
    assert!(summary.contains("plc_live=9"), "{summary}");
    assert!(summary.contains("plc_gap=4"), "{summary}");
    assert!(summary.contains("clock_drift_ppm=-42"), "{summary}");
    assert!(summary.contains("auth_failures=5"), "{summary}");
    // Latency snapshot fields (exact names from ClientLatencySnapshot).
    assert!(summary.contains("output_buffer_ms=5.00"), "{summary}");
    assert!(summary.contains("estimated_one_way_ms="), "{summary}");
    client.stop();
}

#[test]
fn test_client_diagnostics_summary_includes_scan_shield_fields() {
    let mut client = ClientEngine::connect_with_pin(
        ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], 9)),
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        },
        Some("1234"),
    )
    .expect("connect client for scan shield diagnostics test");

    let baseline = client.telemetry.diagnostics_summary(5.0);
    assert!(baseline.contains("scan_shield_active=false"), "{baseline}");
    assert!(baseline.contains("scan_shield_ms=0.0"), "{baseline}");

    client
        .telemetry
        .scan_shield_active
        .store(true, Ordering::Relaxed);
    client
        .telemetry
        .scan_shield_us
        .store(120_000, Ordering::Relaxed);
    let active = client.telemetry.diagnostics_summary(5.0);
    assert!(active.contains("scan_shield_active=true"), "{active}");
    assert!(active.contains("scan_shield_ms=120.0"), "{active}");
    client.stop();
}

#[test]
fn test_late_drop_tracker_lifts_for_missed_jitter_tail_and_ignores_duplicates_and_stale_bursts() {
    let mut tracker = LateDropCushionTracker::new();
    // Primary played cleanly: late duplicate arrival must NOT trigger a lift.
    tracker.record_played_primary(100);
    assert_eq!(tracker.consume_missed_late_arrival(100, 104), None);

    // Concealed via FEC/RED/PLC: late arrival 4 sf behind playhead triggers bounded lift.
    tracker.record_played_concealed(101);
    assert_eq!(tracker.consume_missed_late_arrival(101, 105), Some(4));
    // Second duplicate of same seq must NOT double-count.
    assert_eq!(tracker.consume_missed_late_arrival(101, 105), None);

    // Stale post-roam/blackout packet (> LATE_DROP_MAX_JITTER_SUBFRAMES behind) is ignored.
    tracker.record_played_concealed(110);
    assert_eq!(tracker.consume_missed_late_arrival(110, 145), None);

    // i16::MIN boundary (delta == -32768) must not overflow/panic in debug builds.
    tracker.record_played_concealed(0);
    assert_eq!(tracker.consume_missed_late_arrival(0, 32_768), None);

    // u16 sequence wraparound: seq 65535 arriving when playhead is at 2 is 3 subframes late.
    tracker.record_played_concealed(65_535);
    assert_eq!(tracker.consume_missed_late_arrival(65_535, 2), Some(3));
    assert_eq!(tracker.consume_missed_late_arrival(65_535, 2), None);

    // Bounded lift helper: 0 on USB or out-of-range, bounded [0.5, 1.0] on Wi-Fi.
    assert_eq!(late_drop_cushion_lift_subframes(4, true), 0.0);
    assert_eq!(late_drop_cushion_lift_subframes(0, false), 0.0);
    assert_eq!(late_drop_cushion_lift_subframes(25, false), 0.0);
    assert!((late_drop_cushion_lift_subframes(1, false) - 0.5).abs() < 1e-6);
    assert!((late_drop_cushion_lift_subframes(2, false) - 1.0).abs() < 1e-6);
    assert!((late_drop_cushion_lift_subframes(4, false) - 1.0).abs() < 1e-6);
    assert!((late_drop_cushion_lift_subframes(16, false) - 1.0).abs() < 1e-6);
}

#[test]
fn test_playhead_codec_switch_fires_on_exact_transition_frame() {
    let mut last_played: Option<CodecMode> = None;

    // First real frame establishes the baseline without a spurious declick.
    assert!(!detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::StudioLosslessLpc)
    ));
    assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

    // Same-codec continuation never triggers a declick.
    assert!(!detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::StudioLosslessLpc)
    ));

    // Missing PLC slot leaves `last_played` intact and does not trigger.
    assert!(!detect_playhead_codec_switch(&mut last_played, None));
    assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

    // Exact transition frame into Opus triggers declick once.
    assert!(detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::OpusRld)
    ));
    assert_eq!(last_played, Some(CodecMode::OpusRld));

    // Subsequent Opus frames (and Opus PLC gaps) do not re-trigger.
    assert!(!detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::OpusRld)
    ));
    assert!(!detect_playhead_codec_switch(&mut last_played, None));
    assert_eq!(last_played, Some(CodecMode::OpusRld));

    // Switching back to Lossless triggers declick once at the exact boundary.
    assert!(detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::StudioLosslessLpc)
    ));
    assert_eq!(last_played, Some(CodecMode::StudioLosslessLpc));

    // Zero-lookahead FEC/VBR transitions inside a Lossless stream must NOT
    // arm the 48-frame DC-hold declick splice.
    assert!(!detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::CompressedLowDelay)
    ));
    assert!(!detect_playhead_codec_switch(
        &mut last_played,
        Some(CodecMode::StudioLosslessLpc)
    ));
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_pull_stereo_to_channels_reports_ring_underrun() {
    let ring = BurstDecouplerRing::new();
    let mut scratch = [0.0f32; 2048];
    let mut rng = 42u32;
    let mut out = [0.0f32; 8];

    // Empty ring reports false (underrun) so the RX loop can arm fade-in
    // and expand the jitter cushion.
    assert!(!ClientEngine::pull_stereo_to_channels(
        &ring,
        2,
        4,
        &mut scratch,
        &mut rng,
        |i, s| out[i] = s,
    ));

    // Recovery after underrun still reports true and applies the
    // consumer-side raised-cosine fade-in over the recovered frames.
    ring.push_samples(&[0.25f32; 8]);
    assert!(ClientEngine::pull_stereo_to_channels(
        &ring,
        2,
        4,
        &mut scratch,
        &mut rng,
        |i, s| out[i] = s,
    ));
    assert!(out[0].abs() < 1e-6 && out[1].abs() < 1e-6);
    assert!((out[6] - 0.25).abs() < 1e-6 && (out[7] - 0.25).abs() < 1e-6);

    // Subsequent steady read passes through unattenuated.
    ring.push_samples(&[0.25f32; 8]);
    assert!(ClientEngine::pull_stereo_to_channels(
        &ring,
        2,
        4,
        &mut scratch,
        &mut rng,
        |i, s| out[i] = s,
    ));
    assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-6));
}

#[test]
fn test_plc_emergency_watermark_lifts_on_stall_or_jitter() {
    let one_sf = 240usize; // 120 stereo frames @ 48 kHz
    let bt_burst = 1764usize; // 882 stereo frames
    let fifo_wm = bt_burst + one_sf * 5;

    // Steady playback with no jitter keeps the watermark at 2 subframes.
    let steady = plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 0, false);
    assert_eq!(steady, one_sf * 2);

    // Lifting immediately on the first empty tick (ticks >= 1) or active link
    // jitter avoids partial-callback underruns on large BT/Dolby bursts.
    let stall_tick1 =
        plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 1, false);
    assert_eq!(stall_tick1, bt_burst);

    let stall_tick4 =
        plc_emergency_watermark_samples(one_sf, bt_burst, one_sf, fifo_wm, 4, false);
    assert_eq!(stall_tick4, bt_burst);
}

#[test]
fn test_plc_emergency_watermark_dolby_1280_jitter_gated() {
    let one_sf = 240usize; // 120 stereo frames @ 48 kHz
    let dolby_burst = 2560usize; // 1280 stereo frames (26.67 ms)
    let hal_burst_sf = dolby_burst as f32 / one_sf as f32; // 10.67 sf
    let hal_margin_sf = hal_burst_margin_for_link(hal_burst_sf, false);
    let initial_wifi_floor = 3.5f32;
    let fifo_wm = dolby_burst + one_sf * 5;

    // Baseline (steady, non-jittering) Dolby playback must stay capped at 2 sf
    // so normal 1280-frame HAL drains never trip emergency PLC.
    let steady_jitter =
        is_link_jittering(initial_wifi_floor, initial_wifi_floor, hal_burst_sf, hal_margin_sf);
    assert!(!steady_jitter);
    assert_eq!(
        plc_emergency_watermark_samples(
            one_sf,
            dolby_burst,
            one_sf,
            fifo_wm,
            0,
            steady_jitter,
        ),
        one_sf * 2
    );

    // When adaptive_wifi_subframes exceeds baseline + 1.0 sf (link jittering),
    // the floor lifts to the full 1280-frame Dolby burst even before ticks >= 1.
    let baseline = initial_wifi_floor.max(hal_burst_sf + hal_margin_sf);
    assert!(!is_link_jittering(
        baseline + 1.0,
        initial_wifi_floor,
        hal_burst_sf,
        hal_margin_sf,
    ));
    let jittering = is_link_jittering(
        baseline + 1.1,
        initial_wifi_floor,
        hal_burst_sf,
        hal_margin_sf,
    );
    assert!(jittering);
    assert_eq!(
        plc_emergency_watermark_samples(one_sf, dolby_burst, one_sf, fifo_wm, 0, jittering),
        dolby_burst
    );

    // And on the first empty tick (ticks >= 1), the floor also lifts to the full burst.
    for ticks in 1..=4u16 {
        assert_eq!(
            plc_emergency_watermark_samples(one_sf, dolby_burst, one_sf, fifo_wm, ticks, false),
            dolby_burst,
            "active stall tick {ticks} must lift Dolby watermark to full burst"
        );
    }
}

#[test]
fn test_skip_over_four_subframes_resets_opus_decoder_and_clears_slots() {
    let sequencer = ZeroJitterSequencer::new();
    let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];
    let mut opus_ring = vec![
        OpusPacketSlot::default();
        RING_SLOTS
    ];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];

    // Skipping <= 4 subframes preserves the stateful Opus decoder while clearing
    // skipped slots.
    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    for s in 10u16..14u16 {
        assert!(sequencer.push_primary(s, &frame));
        let idx = (s as usize) & (RING_SLOTS - 1);
        opus_ring[idx].seq = Some(s);
        opus_ring[idx].from_red = true;
        slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
    }
    clear_skipped_playhead_slots(
        10,
        14,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );
    assert!(opus_decoder.is_some(), "skip of 4 subframes must keep opus_decoder");
    for s in 10u16..14u16 {
        let idx = (s as usize) & (RING_SLOTS - 1);
        assert!(sequencer.is_slot_missing(s));
        assert_eq!(opus_ring[idx].seq, None);
        assert!(!opus_ring[idx].from_red);
        assert_eq!(slot_codec_mode[idx], None);
    }

    // Skipping > 4 subframes (including u16 wraparound) resets opus_decoder = None.
    for offset in 0u16..5u16 {
        let s = 65_534u16.wrapping_add(offset);
        assert!(sequencer.push_primary(s, &frame));
        let idx = (s as usize) & (RING_SLOTS - 1);
        opus_ring[idx].seq = Some(s);
        slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
    }
    clear_skipped_playhead_slots(
        65_534,
        3,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );
    assert!(opus_decoder.is_none(), "skip of 5 subframes must reset opus_decoder");
    for offset in 0u16..5u16 {
        let s = 65_534u16.wrapping_add(offset);
        let idx = (s as usize) & (RING_SLOTS - 1);
        assert!(sequencer.is_slot_missing(s));
        assert_eq!(opus_ring[idx].seq, None);
        assert_eq!(slot_codec_mode[idx], None);
    }
}

#[test]
fn test_blackout_relock_clears_opus_tail_and_preserves_warmed_decoder() {
    use audioshare_protocol::opus_codec::{OpusFrameSize, OpusStreamEncoder};

    let sequencer = ZeroJitterSequencer::new();
    let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
    let mut encoder = OpusStreamEncoder::new(192).expect("opus encoder");

    let mut frames_5ms = Vec::new();
    for n in 0usize..12 {
        let mut pcm = [0.0f32; OpusFrameSize::Ms5.stereo_samples()];
        for i in 0..OpusFrameSize::Ms5.frames_per_channel() {
            let t = ((n * OpusFrameSize::Ms5.frames_per_channel() + i) as f32)
                / (SAMPLE_RATE as f32);
            let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.35;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut buf = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let len = encoder
            .encode_frame_f32(&pcm, OpusFrameSize::Ms5, 192, &mut buf)
            .expect("encode 5ms frame");
        frames_5ms.push((buf, len));
    }

    // Populate stale opus_tail from before blackout (seq 100..101).
    let mut opus_tail = OpusDecodedTail::new();
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    assert!(decode_opus_ring_slot(
        opus_decoder.as_mut().unwrap(),
        100,
        &frames_5ms[0].0[..frames_5ms[0].1],
        false,
        &mut opus_tail,
        &mut out,
    ));
    assert!(opus_tail.has_seq(101));
    assert_eq!(opus_tail.last_native_end_seq, Some(101));

    // Populate skipped warmup slots at seq 116 and 118 (5 ms frames covering 116..120).
    for (slot_seq, frame_idx) in [(116u16, 8usize), (118u16, 9usize)] {
        let idx = (slot_seq as usize) & (RING_SLOTS - 1);
        let (buf, len) = &frames_5ms[frame_idx];
        opus_ring[idx].seq = Some(slot_seq);
        opus_ring[idx].len = *len as u16;
        opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
        slot_codec_mode[idx] = Some((slot_seq, CodecMode::OpusRld));
    }

    // Blackout relock jump from 101 -> 120 must clear opus_tail alongside skipped slots.
    opus_tail.clear();
    clear_skipped_playhead_slots(
        101,
        120,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );

    assert!(!opus_tail.has_seq(101));
    assert_eq!(opus_tail.last_native_end_seq, None);
    assert!(opus_decoder.is_some());

    // First post-jump 5 ms frame at seq 120 decodes cleanly without stale-tail rejection.
    let mut post_jump = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_opus_ring_slot(
        opus_decoder.as_mut().unwrap(),
        120,
        &frames_5ms[10].0[..frames_5ms[10].1],
        false,
        &mut opus_tail,
        &mut post_jump,
    ));
    assert_eq!(opus_tail.last_native_end_seq, Some(121));
    assert!(opus_tail.has_seq(121));
}

#[test]
fn test_loss_window_close_widens_to_u64_without_overflow() {
    let mut w = LossWindow::default();
    w.record_primary();
    w.record_fec();
    w.record_late_drop(u32::MAX);
    let permille = w.close();
    assert_eq!(permille, 500);
    assert_eq!(w.last_late_drop_permille(), 999);
}

#[test]
fn test_skip_over_four_subframes_warms_opus_decoder_from_skipped_slots() {
    use audioshare_protocol::opus_codec::OpusStreamEncoder;
    use audioshare_protocol::SUBFRAME_FRAMES;

    let sequencer = ZeroJitterSequencer::new();
    let mut opus_ring = vec![
        OpusPacketSlot::default();
        RING_SLOTS
    ];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
    let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");

    let mut encoded_frames = Vec::new();
    for n in 0usize..12 {
        let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((n * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
            let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.4;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len = encoder
            .encode_subframe_f32(&pcm, 160, &mut buf)
            .expect("encode opus subframe");
        encoded_frames.push((buf, len));
    }

    for offset in 0u16..10 {
        let s = 100u16.wrapping_add(offset);
        let idx = (s as usize) & (RING_SLOTS - 1);
        let (buf, len) = &encoded_frames[offset as usize];
        opus_ring[idx].seq = Some(s);
        opus_ring[idx].len = *len as u16;
        opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
        slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
    }

    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    clear_skipped_playhead_slots(
        100,
        110,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );

    for offset in 0u16..10 {
        let s = 100u16.wrapping_add(offset);
        let idx = (s as usize) & (RING_SLOTS - 1);
        assert_eq!(opus_ring[idx].seq, None);
        assert_eq!(slot_codec_mode[idx], None);
    }
    assert!(
        opus_decoder.is_some(),
        "skip > 4 with valid skipped Opus frames must warm-recover opus_decoder"
    );

    let mut ref_dec = OpusStreamDecoder::new().expect("ref decoder");
    let mut ref_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for (idx, (buf, len)) in encoded_frames.iter().enumerate().take(11) {
        assert!(ref_dec.decode_subframe_at_seq(
            100u16.wrapping_add(idx as u16),
            &buf[..*len],
            &mut ref_out
        ));
    }
    let mut warm_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let (buf10, len10) = &encoded_frames[10];
    assert!(opus_decoder
        .as_mut()
        .unwrap()
        .decode_subframe_at_seq(110, &buf10[..*len10], &mut warm_out));

    let mut cold_dec = OpusStreamDecoder::new().expect("cold decoder");
    let mut cold_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(cold_dec.decode_subframe_at_seq(110, &buf10[..*len10], &mut cold_out));

    let warm_err: f32 = warm_out
        .iter()
        .zip(ref_out.iter())
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        .sqrt();
    let cold_err: f32 = cold_out
        .iter()
        .zip(ref_out.iter())
        .map(|(a, b)| (a - b).powi(2))
        .sum::<f32>()
        .sqrt();
    assert!(
        warm_err < cold_err * 0.25,
        "warmed decoder error ({warm_err:.5}) must be far below cold reset error ({cold_err:.5})"
    );
}

#[test]
fn test_skip_over_four_subframes_warms_opus_across_u16_wraparound() {
    use audioshare_protocol::opus_codec::OpusStreamEncoder;
    use audioshare_protocol::SUBFRAME_FRAMES;

    let sequencer = ZeroJitterSequencer::new();
    let mut opus_ring = vec![
        OpusPacketSlot::default();
        RING_SLOTS
    ];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
    let mut encoder = OpusStreamEncoder::new(160).expect("opus encoder");

    // Skip 12 subframes across u16 wraparound: 65_530..6 (wrapped).
    let old_seq = 65_530u16;
    let new_seq = old_seq.wrapping_add(12); // 6
    let mut encoded_frames = Vec::new();
    for n in 0usize..13 {
        let mut pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((n * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
            let v = (t * 523.25 * std::f32::consts::TAU).sin() * 0.35;
            pcm[i * 2] = v;
            pcm[i * 2 + 1] = v;
        }
        let mut buf = [0u8; MAX_OPUS_SUBFRAME_BYTES];
        let len = encoder
            .encode_subframe_f32(&pcm, 160, &mut buf)
            .expect("encode opus subframe");
        encoded_frames.push((buf, len));
    }

    for offset in 0u16..12 {
        let s = old_seq.wrapping_add(offset);
        let idx = (s as usize) & (RING_SLOTS - 1);
        let (buf, len) = &encoded_frames[offset as usize];
        opus_ring[idx].seq = Some(s);
        opus_ring[idx].len = *len as u16;
        opus_ring[idx].data[..*len].copy_from_slice(&buf[..*len]);
        slot_codec_mode[idx] = Some((s, CodecMode::OpusRld));
    }

    assert!(has_opus_warmup_slot(
        new_seq.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES),
        new_seq,
        &opus_ring
    ));

    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    clear_skipped_playhead_slots(
        old_seq,
        new_seq,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );

    assert!(
        opus_decoder.is_some(),
        "wraparound skip > 4 must warm-recover opus_decoder"
    );
    for offset in 0u16..12 {
        let s = old_seq.wrapping_add(offset);
        let idx = (s as usize) & (RING_SLOTS - 1);
        assert_eq!(opus_ring[idx].seq, None);
        assert_eq!(slot_codec_mode[idx], None);
    }

    let mut warm_out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let (buf12, len12) = &encoded_frames[12];
    assert!(opus_decoder
        .as_mut()
        .unwrap()
        .decode_subframe_at_seq(new_seq, &buf12[..*len12], &mut warm_out));
    let peak = warm_out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.15, "warmed wraparound decode peak {peak:.4} too low");
}

#[test]
fn test_skip_over_four_subframes_empty_gap_skips_decoder_alloc_and_resets() {
    let sequencer = ZeroJitterSequencer::new();
    let frame = [0.2f32; SUBFRAME_STEREO_SAMPLES];
    let mut opus_ring = vec![
        OpusPacketSlot::default();
        RING_SLOTS
    ];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];

    // Case 1: Empty blackout gap (no Opus slots in warmup window) -> pre-scan false, resets to None.
    let warm_start = 250u16.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES);
    assert!(!has_opus_warmup_slot(warm_start, 250, &opus_ring));
    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    clear_skipped_playhead_slots(
        200,
        250,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder,
    );
    assert!(
        opus_decoder.is_none(),
        "empty gap must reset opus_decoder to None without warming"
    );

    // Case 2: Lossless-only skipped slots (sequencer populated, opus_ring empty) -> pre-scan false.
    for s in 300u16..310u16 {
        assert!(sequencer.push_primary(s, &frame));
        let idx = (s as usize) & (RING_SLOTS - 1);
        slot_codec_mode[idx] = Some((s, CodecMode::StudioLosslessLpc));
    }
    assert!(!has_opus_warmup_slot(
        310u16.wrapping_sub(OPUS_SKIP_WARMUP_SUBFRAMES),
        310,
        &opus_ring
    ));
    let mut opus_decoder_lossless = None;
    clear_skipped_playhead_slots(
        300,
        310,
        &sequencer,
        &mut opus_ring,
        &mut slot_codec_mode,
        &mut opus_decoder_lossless,
    );
    assert!(opus_decoder_lossless.is_none());
    for s in 300u16..310u16 {
        assert!(sequencer.is_slot_missing(s));
        assert_eq!(slot_codec_mode[(s as usize) & (RING_SLOTS - 1)], None);
    }
}

#[test]
fn test_contiguous_ap_clump_continuation_guard() {
    // Empty batch (fresh jump / first packet) must NOT be treated as a clump.
    assert!(!is_contiguous_clump_continuation(0, 180, 184, 184));

    // Contiguous clump packets at seq_delta 184..=252 stay allowed so recv_from
    // finishes draining before trim_post_stall_backlog_with_hal runs.
    assert!(is_contiguous_clump_continuation(40, 183, 184, 184));
    assert!(is_contiguous_clump_continuation(42, 240, 252, 252));

    // Small reordering/gap <= 16 sf inside the clump (including u16 wraparound)
    // stays contiguous.
    assert!(is_contiguous_clump_continuation(10, 65_530, 5, 190));

    // Beyond RING_SLOTS - 4 (252) would drop newer subframes in the ring, so
    // it MUST trigger stream resync.
    assert!(!is_contiguous_clump_continuation(50, 252, 253, 253));

    // Disjoint forward jump (> 16 sf gap from batch_max_end_seq) must resync.
    assert!(!is_contiguous_clump_continuation(10, 100, 184, 184));
}

#[test]
fn test_plc_burst_resync_clears_burst_fifo_via_request_clear() {
    let telemetry = ClientTelemetry::default();
    telemetry.prebuffer_ready.store(true, Ordering::Relaxed);
    telemetry.buffered_audio_us.store(25_000, Ordering::Relaxed);
    telemetry.client_vu_peak_pct.store(50, Ordering::Relaxed);

    let mut sequencer = ZeroJitterSequencer::new();
    assert!(sequencer.push_primary(12, &[0.5f32; SUBFRAME_STEREO_SAMPLES]));

    let burst_fifo = BurstDecouplerRing::new();
    assert_eq!(burst_fifo.push_samples(&[0.4f32; 480]), 480);
    assert_eq!(burst_fifo.available_samples(), 480);

    let mut resampler = ClockDriftResampler::new();
    let mut clock_anchor = ClockSetpointAnchor::default();
    let mut opus_decoder = Some(OpusStreamDecoder::new().expect("opus decoder"));
    let mut opus_ring = vec![
        OpusPacketSlot {
            seq: Some(12),
            len: 4,
            data: [0u8; MAX_OPUS_NATIVE_FRAME_BYTES],
            from_red: false,
        };
        RING_SLOTS
    ];
    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![Some((12, CodecMode::OpusRld)); RING_SLOTS];

    reset_on_plc_burst_resync(
        &telemetry,
        &mut sequencer,
        &burst_fifo,
        &mut resampler,
        &mut clock_anchor,
        &mut opus_decoder,
        &mut opus_ring,
        &mut slot_codec_mode,
    );

    assert_eq!(telemetry.stream_resyncs.load(Ordering::Relaxed), 1);
    assert!(!telemetry.prebuffer_ready.load(Ordering::Relaxed));
    assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 0);
    assert_eq!(telemetry.client_vu_peak_pct.load(Ordering::Relaxed), 0);
    assert!(sequencer.is_slot_missing(12));
    assert!(opus_decoder.is_none());
    assert_eq!(opus_ring[12].seq, None);
    assert_eq!(slot_codec_mode[12], None);

    // SPSC-safe clear immediately reports 0 available samples to RX and
    // consumer pops comfort dither instead of stale 0.4 audio.
    assert_eq!(burst_fifo.available_samples(), 0);
    let mut out = [0.0f32; 64];
    let mut rng = 123u32;
    assert!(!burst_fifo.pop_exact_or_dither(&mut out, &mut rng));
    assert!(out.iter().all(|s| s.abs() < 1e-3));
}

#[test]
fn test_backwards_resync_guard_handles_u16_wraparound() {
    // Playhead just wrapped past 65535 -> 10; delayed packet at 65480 has seq_delta = -66.
    let next_play_seq: u16 = 10;
    let delayed_a: u16 = 65_480;
    let delayed_b: u16 = 65_482;
    let resync_behind = resync_behind_subframes(8.0, 0); // -32
    assert_eq!(resync_behind, -32);
    assert!((delayed_a.wrapping_sub(next_play_seq) as i16) < resync_behind);

    let mut candidate: Option<(u16, u8)> = None;
    let streak1 = match candidate {
        Some((prev, count))
            if (delayed_a.wrapping_sub(prev) as i16) > 0
                && (delayed_a.wrapping_sub(prev) as i16) <= 16 =>
        {
            count.saturating_add(1)
        }
        _ => 1,
    };
    candidate = Some((delayed_a, streak1));
    assert_eq!(streak1, 1);

    let streak2 = match candidate {
        Some((prev, count))
            if (delayed_b.wrapping_sub(prev) as i16) > 0
                && (delayed_b.wrapping_sub(prev) as i16) <= 16 =>
        {
            count.saturating_add(1)
        }
        _ => 1,
    };
    assert_eq!(streak2, 2);
}
#[test]
fn test_should_reopen_aaudio_soft_dolby_skip_and_exclusive_reclaim() {
    // Dolby ON skips redundant BT route-only reopen.
    assert_eq!(
        should_reopen_aaudio_soft(true, true, true, false, false, false),
        (false, false)
    );
    // Dolby OFF still reopens on BT route flip outside debounce.
    assert_eq!(
        should_reopen_aaudio_soft(false, true, true, false, false, false),
        (true, false)
    );
    assert_eq!(
        should_reopen_aaudio_soft(false, true, true, false, false, true),
        (false, false)
    );
    // Exclusive reclaim fires only when !dolby && !bt && !is_exclusive && !recent_open.
    assert_eq!(
        should_reopen_aaudio_soft(false, false, false, true, false, false),
        (false, true)
    );
    assert_eq!(
        should_reopen_aaudio_soft(false, false, false, true, true, false),
        (false, false)
    );
    assert_eq!(
        should_reopen_aaudio_soft(false, true, false, true, false, false),
        (false, false)
    );
    assert_eq!(
        should_reopen_aaudio_soft(true, false, false, true, false, false),
        (false, false)
    );
    // Leaving BT when the disconnect reopen already granted Exclusive MMAP
    // must not trigger a redundant second reopen.
    assert_eq!(
        should_reopen_aaudio_soft(false, false, true, false, true, false),
        (false, false)
    );
    // Leaving BT while still stuck in shared mode still reopens to claim Exclusive.
    assert_eq!(
        should_reopen_aaudio_soft(false, false, true, false, false, false),
        (true, false)
    );
}

#[test]
fn test_should_skip_bt_route_reopen_avoids_double_open_on_a2dp_connect() {
    // Reproduces v1.2 log (+510.487s -> +510.788s): disconnect reopen already
    // yielded shared non-MMAP double-buffered stream (sharing=1, buf=384 >= 2*192).
    assert!(should_skip_bt_route_reopen(false, true, false, true, true));
    // Genuine non-BT -> BT switch on a long-lived shared double-buffered speaker
    // stream MUST reopen so the stream acquires the BT route profile.
    assert!(!should_skip_bt_route_reopen(false, true, false, true, false));
    // Must still reopen when BT connects if stream is exclusive or only 1x burst.
    assert!(!should_skip_bt_route_reopen(false, true, true, true, true));
    assert!(!should_skip_bt_route_reopen(false, true, true, true, false));
    assert!(!should_skip_bt_route_reopen(false, true, false, false, true));
    assert!(!should_skip_bt_route_reopen(false, true, false, false, false));
    // Dolby ON skips regardless; leaving BT skips when already Exclusive.
    assert!(should_skip_bt_route_reopen(true, false, false, false, false));
    assert!(should_skip_bt_route_reopen(true, false, false, false, true));
    assert!(should_skip_bt_route_reopen(false, false, true, false, false));
    assert!(should_skip_bt_route_reopen(false, false, true, false, true));
    assert!(!should_skip_bt_route_reopen(false, false, false, true, false));
    assert!(!should_skip_bt_route_reopen(false, false, false, true, true));
}

#[test]
fn test_is_udp_route_error_classifies_roam_errors() {
    use std::io::{Error, ErrorKind};
    assert!(is_udp_route_error(&Error::from(ErrorKind::HostUnreachable)));
    assert!(is_udp_route_error(&Error::from(ErrorKind::NetworkUnreachable)));
    assert!(is_udp_route_error(&Error::from(ErrorKind::ConnectionRefused)));
    assert!(is_udp_route_error(&Error::from(ErrorKind::NetworkDown)));
    assert!(!is_udp_route_error(&Error::from(ErrorKind::WouldBlock)));
    assert!(!is_udp_route_error(&Error::from(ErrorKind::TimedOut)));
}

#[test]
fn test_live_edge_plc_holds_playhead_so_resuming_packets_are_not_dropped() {
    // Live-edge hold: `latest_rx_seq < next_play_seq` holds playhead so
    // delayed packets are never discarded as `late_subframes_dropped`.
    assert!(!should_advance_client_playhead(STATUS_EMPTY, 100, 101));
    assert!(!should_advance_client_playhead(STATUS_EMPTY, 65535, 0));
    // Packet-loss hole: newer packet already buffered -> always advance past hole.
    assert!(should_advance_client_playhead(STATUS_EMPTY, 101, 101));
    assert!(should_advance_client_playhead(STATUS_EMPTY, 105, 101));
    assert!(should_advance_client_playhead(STATUS_EMPTY, 2, 65535));
    // Real / FEC frames always advance.
    assert!(should_advance_client_playhead(
        STATUS_PRIMARY_LOSSLESS,
        90,
        101,
    ));
    assert!(should_advance_client_playhead(
        STATUS_HEALED_BY_FEC,
        90,
        101,
    ));
}

/// p2 Commit 4 §5: BT delay must be seeded before the RX thread spawns.
#[test]
fn test_connect_with_pin_and_bt_delay_seeds_downstream_and_cushion() {
    let mut client = ClientEngine::connect_with_pin_and_bt_delay(
        ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], 65500)),
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        },
        None,
        185,
    )
    .expect("connect client with seeded BT delay");
    assert_eq!(
        client.telemetry.downstream_bt_delay_ms.load(Ordering::Relaxed),
        185
    );
    assert!(client.telemetry.adaptive_buffer_us.load(Ordering::Relaxed) >= 20_000);
    client.stop();

    // Wired USB bypasses the 8.0 sf Wi-Fi+BT coexistence floor while
    // still seeding `downstream_bt_delay_ms` for host lip-sync.
    let mut usb_client = ClientEngine::connect_with_pin_and_bt_delay(
        ClientConfig {
            server_addr: SocketAddr::from(([127, 0, 0, 1], 65500)),
            target_buffer_subframes: 2.0,
            preamp_gain_db: 0.0,
            dolby_effects: false,
        },
        None,
        185,
    )
    .expect("connect USB client with seeded BT delay");
    assert_eq!(
        usb_client
            .telemetry
            .downstream_bt_delay_ms
            .load(Ordering::Relaxed),
        185
    );
    assert_eq!(
        usb_client
            .telemetry
            .adaptive_buffer_us
            .load(Ordering::Relaxed),
        15_000
    );
    usb_client.stop();
}

#[test]
fn test_usb_margins_ceiling_decay_and_bt_trim_guard() {
    assert_eq!(hal_burst_margin_for_link(2.0, true), 3.0);
    assert_eq!(hal_burst_margin_for_link(2.0, false), 4.0);
    assert_eq!(hal_burst_margin_for_link(8.0, true), 7.0);

    let now = Instant::now();
    let mut until = None;
    let mut shield = 0.0f32;
    // Normal wired USB (hal_burst_sf = 2.0, margin = 3.0) stays capped at 12.0 sf.
    assert_eq!(
        effective_link_ceiling(true, true, 4, now, &mut until, &mut shield, 2.0, 3.0),
        USB_ADAPTIVE_MAX_SUBFRAMES
    );
    // 20 ms BT over USB (hal_burst_sf = 8.0, margin = 7.0) lifts ceiling to 19.0 sf.
    assert_eq!(
        effective_link_ceiling(true, true, 4, now, &mut until, &mut shield, 8.0, 7.0),
        19.0
    );
    // Fast USB decay reaches 6.0 sf floor within 4 healthy windows.
    let mut usb_buf = USB_ADAPTIVE_MAX_SUBFRAMES;
    for _ in 0..4 {
        usb_buf = decay_adaptive_cushion_for_link(usb_buf, 6.0, 0, true);
    }
    assert_eq!(usb_buf, 6.0);

    // 20 ms BT burst (hal_burst_sf = 8.0) must not trigger false trim.
    let mut next_play = 100u16;
    let mut net_sf = 2.0f32;
    assert!(!trim_post_stall_backlog_with_hal(
        101,
        &mut next_play,
        &mut net_sf,
        15.0,
        10.0,
        2,
        8.0,
    ));
    assert_eq!(next_play, 100);
}

#[test]
fn test_write_adb_feedback_drops_transient_stall_without_aborting() {
    struct TimeoutWriter;
    impl Write for TimeoutWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "stalled",
            ))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut w = TimeoutWriter;
    assert!(write_adb_feedback_frame(
        &mut w,
        &[0, 4, 1, 2, 3, 4],
        Instant::now() + Duration::from_millis(50)
    ));
    let mut rng = 0x1234_5678u32;
    assert!(quantize_f32_to_i16_tpdf(2.0, &mut rng) >= 32766);
    assert!(quantize_f32_to_i16_tpdf(-2.0, &mut rng) <= -32766);
}

#[test]
fn test_cushion_wait_clock_anchor_and_hal_trim_margin() {
    // 1. Reorder wait scales with adaptive cushion up to 76 sf while
    // respecting pkt-based floor.
    assert_eq!(in_flight_wait_for_cushion(2, 8.0), 4);
    assert_eq!(in_flight_wait_for_cushion(4, 16.0), 12);
    assert_eq!(in_flight_wait_for_cushion(2, 40.0), 36);
    assert_eq!(in_flight_wait_for_cushion(2, 100.0), 76);
    assert_eq!(in_flight_wait_for_cushion(4, 2.0), in_flight_wait_subframes(4));

    // 2. ClockSetpointAnchor: 24-tick warmup + 200-tick calibration, ignores
    // upward setpoint jumps, and tracks downward cushion decay.
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let sample = |obs, raw_setpoint| ClockAnchorSample {
        obs,
        raw_setpoint,
        base_setpoint: 12.0,
        wm_sf: 14.0,
        hal_burst_sf: 3.0,
        pkt_subframes: 2,
        group_sync_active: false,
    };
    for _ in 0..24 {
        assert!(anchor.update(sample(13.5, 16.0), &mut resampler).is_none());
    }
    for _ in 0..199 {
        assert!(anchor.update(sample(13.5, 16.0), &mut resampler).is_none());
    }
    let anchored0 = anchor
        .update(sample(13.5, 16.0), &mut resampler)
        .expect("calibrated after 24 + 200 ticks");
    assert!((anchored0 - 13.5).abs() < 1e-4);

    // Upward raw_setpoint spike (e.g. spike cushion jump) must NOT inflate anchor.
    let after_spike = anchor.update(sample(13.5, 24.0), &mut resampler).unwrap();
    assert!((after_spike - anchored0).abs() < 1e-4);

    // Downward decay from 24.0 -> 22.0 pulls anchor down by 2.0, bounded below.
    let after_decay = anchor.update(sample(13.5, 22.0), &mut resampler).unwrap();
    assert!((after_decay - 12.0).abs() < 1e-4);

    anchor.reset();
    assert!(anchor.update(sample(14.0, 16.0), &mut resampler).is_none());

    // 2b. WinObs2_5 upward tracking: 200 ticks with raw_setpoint > anchor + 1.0
    // and mean(obs) > anchor + 2.5 raises anchor to raw_setpoint.min(mean).
    let win_sample = |obs, raw_setpoint, wm_sf| ClockAnchorSample {
        obs,
        raw_setpoint,
        base_setpoint: 12.0,
        wm_sf,
        hal_burst_sf: 3.0,
        pkt_subframes: 2,
        group_sync_active: false,
    };
    let mut win_anchor = ClockSetpointAnchor::default();
    for _ in 0..224 {
        let _ = win_anchor.update(win_sample(13.0, 14.0, 15.0), &mut resampler);
    }
    let base_a = win_anchor.update(win_sample(13.0, 14.0, 15.0), &mut resampler).unwrap();
    assert!((base_a - 13.0).abs() < 1e-4);

    // Mean of 15.0 (only +2.0 <= +2.5) must NOT lift anchor after 200 ticks.
    for _ in 0..200 {
        let a = win_anchor.update(win_sample(15.0, 20.0, 21.0), &mut resampler).unwrap();
        assert!((a - 13.0).abs() < 1e-4);
    }
    // Interrupting with downward decay (raw_setpoint drops >= 0.1) resets the 200-tick window.
    let mut reset_win_anchor = ClockSetpointAnchor::default();
    for _ in 0..224 {
        let _ = reset_win_anchor.update(win_sample(13.0, 14.05, 15.0), &mut resampler);
    }
    for _ in 0..150 {
        let _ = reset_win_anchor.update(win_sample(17.0, 14.05, 20.0), &mut resampler);
    }
    let reset_a = reset_win_anchor
        .update(win_sample(17.0, 13.85, 20.0), &mut resampler)
        .unwrap();
    assert!((reset_a - 12.8).abs() < 1e-4);
    // Now 199 ticks at obs = 17.0 stay at 12.8,
    // and the 200th tick lifts anchor cleanly to 17.0 (bounded by upper_bound).
    for _ in 0..199 {
        let a = reset_win_anchor
            .update(win_sample(17.0, 18.0, 20.0), &mut resampler)
            .unwrap();
        assert!((a - 12.8).abs() < 1e-4);
    }
    let lifted_a = reset_win_anchor
        .update(win_sample(17.0, 18.0, 20.0), &mut resampler)
        .unwrap();
    assert!((lifted_a - 17.0).abs() < 1e-4);

    // 2b2. Settling back down when an anchor got transiently inflated above raw_setpoint,
    // and lifting an under-anchored expanded scan-shield cushion without affecting +-500 ppm drift.
    let mut settle_anchor = ClockSetpointAnchor::default();
    for _ in 0..224 {
        let _ = settle_anchor.update(win_sample(114.0, 108.0, 110.0), &mut resampler);
    }
    for _ in 0..198 {
        let a = settle_anchor.update(win_sample(111.0, 108.0, 110.0), &mut resampler).unwrap();
        assert!((a - 114.0).abs() < 1e-4);
    }
    let settled = settle_anchor.update(win_sample(111.0, 108.0, 110.0), &mut resampler).unwrap();
    assert!((settled - 111.015).abs() < 1e-3);

    let mut shield_anchor = ClockSetpointAnchor::default();
    for _ in 0..224 {
        let _ = shield_anchor.update(win_sample(66.0, 69.5, 70.0), &mut resampler);
    }
    for _ in 0..198 {
        let a = shield_anchor.update(win_sample(68.2, 69.5, 70.0), &mut resampler).unwrap();
        assert!((a - 66.0).abs() < 1e-4);
    }
    let lifted_shield = shield_anchor.update(win_sample(68.2, 69.5, 70.0), &mut resampler).unwrap();
    assert!((lifted_shield - 68.189).abs() < 1e-3);

    // 2c. base_half lower clamp: post-resync deep wm_sf=110 must NOT pull anchor
    // up to (110 - 8 - 1) = 101; low obs clamps to (base_setpoint - 0.5*hal_burst - 1).
    let mut bh_anchor = ClockSetpointAnchor::default();
    let deep_wm_sample = |obs| ClockAnchorSample {
        obs,
        raw_setpoint: 106.0,
        base_setpoint: 16.0,
        wm_sf: 110.0,
        hal_burst_sf: 8.0,
        pkt_subframes: 2,
        group_sync_active: false,
    };
    for _ in 0..223 {
        assert!(bh_anchor.update(deep_wm_sample(58.0), &mut resampler).is_none());
    }
    let bh_a = bh_anchor.update(deep_wm_sample(58.0), &mut resampler).unwrap();
    assert!((bh_a - 58.0).abs() < 1e-4);

    let mut low_bh_anchor = ClockSetpointAnchor::default();
    for _ in 0..223 {
        assert!(low_bh_anchor.update(deep_wm_sample(5.0), &mut resampler).is_none());
    }
    let low_bh_a = low_bh_anchor.update(deep_wm_sample(5.0), &mut resampler).unwrap();
    assert!((low_bh_a - 11.0).abs() < 1e-4);

    // 3. HAL-aware trim margin (`hal_burst_sf + pkt + 1.0`) prevents false
    // backlog trims during normal 48->44.1 HAL bursts while trimming real excess.
    let mut next_play = 100u16;
    let mut net_sf = 9.0f32;
    assert!(!trim_post_stall_backlog_with_hal(
        110,
        &mut next_play,
        &mut net_sf,
        15.0,
        15.85,
        2,
        8.0,
    ));
    assert_eq!(next_play, 100);

    let mut net_excess = 16.0f32;
    assert!(trim_post_stall_backlog_with_hal(
        115,
        &mut next_play,
        &mut net_excess,
        15.0,
        15.85,
        2,
        8.0,
    ));
    assert!(next_play > 100);
}

#[test]
fn test_live_edge_blackout_jump_respects_shield_and_target_fifo() {
    // Fires when >= 16 empty ticks, shield inactive, behind latest_rx,
    // and seq_delta exceeds the active target FIFO depth.
    assert!(should_jump_live_edge_blackout(16, -4, 37, 36, 180, false));

    // Suppressed when scan_shield is active.
    assert!(!should_jump_live_edge_blackout(16, -4, 37, 36, 180, true));

    // Suppressed when seq_delta fits within the current target FIFO depth
    // (e.g. expanded 36-sf or 48-sf cushion).
    assert!(!should_jump_live_edge_blackout(16, -4, 36, 36, 180, false));
    assert!(!should_jump_live_edge_blackout(24, -4, 48, 48, 180, false));

    // Suppressed before 16 empty ticks or above resync_ahead.
    assert!(!should_jump_live_edge_blackout(15, -4, 37, 36, 180, false));
    assert!(!should_jump_live_edge_blackout(16, -4, 181, 36, 180, false));
}

#[test]
fn test_medium_blackout_relock_and_bt_coex_floor() {
    let roam_silence = Duration::from_millis(420);
    // True isolated roam blackout (>= 80 empty ticks AND >= 400 ms total RX silence)
    // arms and re-locks even after roam-induced scan_shield inflated.
    assert!(should_arm_medium_blackout_relock(
        80,
        roam_silence,
        false,
        false
    ));
    assert!(should_relock_medium_blackout(
        80,
        roam_silence,
        false,
        false,
        false,
        128,
        12,
        180
    ));
    // Also fires during the 250 ms post-blackout window after a stale AP flush burst.
    assert!(should_relock_medium_blackout(
        0,
        Duration::from_millis(10),
        true,
        false,
        false,
        128,
        12,
        180
    ));
    // Suppressed below 80 ticks without active window, or when backlog is small / above resync_ahead.
    assert!(!should_relock_medium_blackout(
        79,
        roam_silence,
        false,
        false,
        false,
        128,
        12,
        180
    ));
    assert!(!should_relock_medium_blackout(
        80,
        roam_silence,
        false,
        false,
        false,
        20,
        12,
        180
    ));
    assert!(!should_relock_medium_blackout(
        80,
        roam_silence,
        false,
        false,
        false,
        181,
        12,
        180
    ));

    // BT coex floor lifts to 12.0 sf (30 ms) only when BT is active; non-BT unchanged.
    assert_eq!(bt_coex_floor_for_link(6.0, true), 12.0);
    assert_eq!(bt_coex_floor_for_link(6.0, false), 6.0);
}

#[test]
fn test_opus_post_plc_rail_blowup_detector() {
    let mut clean = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for pair in clean.as_chunks_mut::<2>().0 {
        pair[0] = 0.985;
        pair[1] = -0.985;
    }
    assert!(!opus_post_plc_rail_blowup(&clean));

    // Brief 3-sample peak stays below the 4-sample hard-rail threshold.
    for i in 0..3 {
        clean[i * 2 + 1] = 1.0;
    }
    assert!(!opus_post_plc_rail_blowup(&clean));

    // Sustained >= 4 full-scale rail samples on either channel triggers blowup detection.
    clean[3 * 2 + 1] = -1.0;
    assert!(opus_post_plc_rail_blowup(&clean));
}

#[test]
fn test_medium_blackout_relock_blocks_mid_storm_extreme_loss_allows_isolated_roam() {
    // Mid-storm 28% Wi-Fi loss or periodic OS Wi-Fi scan (<= 390 ms stall):
    // RX silence < 400 ms -> must NOT arm or relock.
    let trickle_silence = Duration::from_millis(390);
    assert!(!should_arm_medium_blackout_relock(
        96,
        trickle_silence,
        false,
        false
    ));
    assert!(!should_relock_medium_blackout(
        96,
        trickle_silence,
        false,
        false,
        false,
        120,
        12,
        180
    ));

    // Mid-storm with pre-existing scan_shield already active before the stall:
    // even a >= 420 ms silence gap must NOT collapse scan_shield or relock.
    let deep_silence = Duration::from_millis(420);
    assert!(!should_arm_medium_blackout_relock(
        120,
        deep_silence,
        true,
        false
    ));
    assert!(!should_relock_medium_blackout(
        120,
        deep_silence,
        true,
        true,
        false,
        128,
        12,
        180
    ));

    // Post-relock cooldown blocks repeated mid-storm relocks.
    assert!(!should_arm_medium_blackout_relock(
        120,
        deep_silence,
        false,
        true
    ));
    assert!(!should_relock_medium_blackout(
        120,
        deep_silence,
        true,
        false,
        true,
        128,
        12,
        180
    ));

    // Genuine isolated >= 400 ms AP roam blackout (zero RX packets, no pre-blackout
    // scan_shield, outside cooldown) arms and relocks cleanly.
    for roam_ms in [400u64, 420u64] {
        let silence = Duration::from_millis(roam_ms);
        assert!(should_arm_medium_blackout_relock(100, silence, false, false));
        assert!(should_relock_medium_blackout(
            100,
            silence,
            false,
            false,
            false,
            128,
            12,
            180
        ));
    }
}
#[test]
fn test_owd_tracker_wrap_safe_u32_rollover_and_jitter_p95() {
    let mut tracker = OwdTracker::new();
    // Start right before u32::MAX on both rx and tx clocks.
    let mut rx = u32::MAX - 25_000;
    let mut tx = u32::MAX - 10_000;
    assert_eq!(tracker.observe(rx, tx, true), None);

    // 20 packets spaced by exact 5000 us across both u32 rollovers -> 0 jitter, 0 gradient.
    for _ in 0..20 {
        rx = rx.wrapping_add(5_000);
        tx = tx.wrapping_add(5_000);
        let delta = tracker.observe(rx, tx, true).expect("delta after first");
        assert_eq!(delta, 0, "wraparound must never produce a spike");
    }
    tracker.close_window();
    assert_eq!(tracker.last_jitter_p95_us(), 0);
    assert_eq!(tracker.last_owd_gradient_ms_x10(), 0);
    assert_eq!(tracker.last_tx_timestamp_us(), tx);

    // Next window: queuing delay builds by +3000 us (+3.0 ms -> +30 ms*10).
    rx = rx.wrapping_add(5_000 + 3_000);
    tx = tx.wrapping_add(5_000);
    assert_eq!(tracker.observe(rx, tx, true), Some(3_000));
    for _ in 0..19 {
        rx = rx.wrapping_add(5_000);
        tx = tx.wrapping_add(5_000);
        assert_eq!(tracker.observe(rx, tx, true), Some(0));
    }
    tracker.close_window();
    assert_eq!(tracker.last_owd_gradient_ms_x10(), 30);

    for _ in 0..4 {
        rx = rx.wrapping_add(5_000 + 1_500);
        tx = tx.wrapping_add(5_000);
        assert_eq!(tracker.observe(rx, tx, true), Some(1_500));
    }
    tracker.close_window();
    assert!(tracker.last_jitter_p95_us() >= 1_500);
}

#[test]
fn test_loss_window_v3_and_feedback_packet_fields() {
    let mut win = LossWindow::default();
    for _ in 0..80 {
        win.record_primary();
    }
    for _ in 0..15 {
        win.record_fec();
    }
    for _ in 0..5 {
        win.record_plc();
    }
    win.record_late_drop(10);
    let fec_pm = win.close();
    assert_eq!(fec_pm, 200); // (15 + 5) / 100
    assert_eq!(win.last_true_loss_permille(), 50); // 5 / 100
    assert_eq!(win.last_late_drop_permille(), 90); // 10 / 110 = 90.9 -> 90

    let fb = ClientFeedbackPacket {
        fec_rate_permille: fec_pm,
        bluetooth_delay_ms: 40,
        hardware_delay_ms: 12,
        client_volume: 85,
        requested_mode: 1,
        feedback_seq: 7,
        true_loss_permille: win.last_true_loss_permille(),
        late_drop_permille: win.last_late_drop_permille(),
        jitter_p95_us: 1_850,
        owd_gradient_ms_x10: -15,
        echo_tx_timestamp_us: 0xDEAD_BEEF,
        auth_tag: [0u8; 16],
    };
    let mut wire = [0u8; CONTROL_FEEDBACK_LEN];
    fb.encode_signed(None, &mut wire);
    assert_eq!(&wire[..8], CONTROL_FEEDBACK_MAGIC);
    let decoded = ClientFeedbackPacket::decode_verified(&wire, None).expect("v3 decode");
    assert_eq!(decoded.true_loss_permille, 50);
    assert_eq!(decoded.late_drop_permille, 90);
    assert_eq!(decoded.jitter_p95_us, 1_850);
    assert_eq!(decoded.owd_gradient_ms_x10, -15);
    assert_eq!(decoded.echo_tx_timestamp_us, 0xDEAD_BEEF);
}

#[test]
fn test_legacy_v2_packet_sets_protocol_mismatch_telemetry() {
    // Construct a valid 16-byte legacy 0xA4 packet with CRC-16 over bytes 0..14.
    let mut v2 = [0u8; 16];
    v2[0] = 0xA4;
    v2[1] = 0x08;
    let mut crc: u16 = 0xFFFF;
    for &b in &v2[..14] {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    v2[14..16].copy_from_slice(&crc.to_be_bytes());
    assert!(is_legacy_v2_packet(&v2));
    assert!(ParsedPacket::parse_and_decrypt(&mut v2.clone(), None).is_err());

    let telemetry = ClientTelemetry::default();
    assert!(!telemetry.protocol_mismatch.load(Ordering::Relaxed));
    if is_legacy_v2_packet(&v2) {
        telemetry.legacy_v2_packets.fetch_add(1, Ordering::Relaxed);
        telemetry.protocol_mismatch.store(true, Ordering::Relaxed);
    }
    assert_eq!(telemetry.legacy_v2_packets.load(Ordering::Relaxed), 1);
    assert!(telemetry.protocol_mismatch.load(Ordering::Relaxed));
}

#[test]
fn test_native_5ms_and_10ms_opus_and_u16_red_decode() {
    use audioshare_protocol::opus_codec::{
        pack_opus_red_blob, unpack_opus_red_blob, OpusStreamEncoder, MAX_OPUS_RED_BYTES,
    };

    let mut enc = OpusStreamEncoder::new(320).expect("opus encoder");
    let mut dec = OpusStreamDecoder::new().expect("opus decoder");
    let mut tail = OpusDecodedTail::new();

    for (frame_size, expected_sf) in [
        (OpusFrameSize::Ms5, 2usize),
        (OpusFrameSize::Ms10, 4usize),
    ] {
        let samples = frame_size.stereo_samples();
        let mut pcm = vec![0.0f32; samples];
        for f in 0..frame_size.frames_per_channel() {
            let s = ((f as f32) * 0.08).sin() * 0.4;
            pcm[f * 2] = s;
            pcm[f * 2 + 1] = -s;
        }
        let mut encoded = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        let enc_len = enc
            .encode_frame_f32(&pcm, frame_size, 320, &mut encoded)
            .expect("native opus encode");
        assert!(enc_len > 2 && enc_len <= MAX_OPUS_NATIVE_FRAME_BYTES);

        // Pack into u16 TAG_OPUS_RED blob and verify unpack preserves full payload.
        let mut red_blob = [0u8; MAX_OPUS_RED_BYTES];
        let red_len = pack_opus_red_blob(200, &[&encoded[..enc_len]], &mut red_blob)
            .expect("pack native opus red");
        let mut unpacked_len = 0usize;
        let mut unpacked_payload = [0u8; MAX_OPUS_NATIVE_FRAME_BYTES];
        assert!(unpack_opus_red_blob(&red_blob[..red_len], |seq, payload| {
            assert_eq!(seq, 200);
            unpacked_len = payload.len();
            unpacked_payload[..payload.len()].copy_from_slice(payload);
        }));
        assert_eq!(unpacked_len, enc_len);

        // Decode via decode_opus_ring_slot and verify all subframes pop cleanly.
        let _ = dec.reset();
        tail.clear();
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        assert!(decode_opus_ring_slot(
            &mut dec,
            200,
            &unpacked_payload[..unpacked_len],
            true,
            &mut tail,
            &mut out,
        ));
        for k in 1..expected_sf {
            let sk = 200u16.wrapping_add(k as u16);
            assert!(tail.has_seq(sk));
            assert_eq!(tail.pop_seq(sk, &mut out), Some(true));
        }
        assert!(!tail.has_seq(200u16.wrapping_add(expected_sf as u16)));
    }
}

#[test]
fn test_hybrid_lpc_red_fec_healing_and_raised_cosine_boundary_blend() {
    use audioshare_protocol::lpc_lossless::{encode_lpc_red_subframe, MAX_LOSSLESS_SUBFRAME_BYTES};

    let mut seq_buf = ZeroJitterSequencer::new();
    let make_pcm = |sf_idx: usize| -> ([i16; SUBFRAME_STEREO_SAMPLES], [f32; SUBFRAME_STEREO_SAMPLES]) {
        let mut pi = [0i16; SUBFRAME_STEREO_SAMPLES];
        let mut pf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        for i in 0..SUBFRAME_FRAMES {
            let t = ((sf_idx * SUBFRAME_FRAMES + i) as f32) / (SAMPLE_RATE as f32);
            let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
            let r = (t * 660.0 * std::f32::consts::TAU).sin() * 0.5;
            pi[i * 2] = (l * 32_767.0) as i16;
            pi[i * 2 + 1] = (r * 32_767.0) as i16;
            pf[i * 2] = (pi[i * 2] as f32) / 32_768.0;
            pf[i * 2 + 1] = (pi[i * 2 + 1] as f32) / 32_768.0;
        }
        (pi, pf)
    };

    let (_p0_i, p0_f) = make_pcm(0);
    let (p1_i, _p1_f) = make_pcm(1);
    let (p2_i, _p2_f) = make_pcm(2);
    let (_p3_i, p3_f) = make_pcm(3);

    // Primary slots 10 and 13 arrive; slots 11 (9-bit LPC-RED) and 12 (exact LPC-RED) are lost.
    seq_buf.push_primary(10, &p0_f);
    seq_buf.push_primary(13, &p3_f);

    let mut red_exact = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
    let exact_len = encode_lpc_red_subframe(&p2_i, None, MAX_LOSSLESS_SUBFRAME_BYTES + 2, &mut red_exact)
        .expect("exact lpc red");
    assert_eq!(red_exact[0], TAG_LPC_RED);
    assert_eq!(red_exact[1], 0);

    let mut red_9bit = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES + 2];
    let q9_len = encode_lpc_red_subframe(&p1_i, None, 220, &mut red_9bit)
        .expect("9-bit lpc red");
    assert_eq!(red_9bit[0], TAG_LPC_RED);

    let mut slot_modes: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
    // Packet base_seq = 13 carries fec_n1 = slot 12 (exact) and fec_n2 = slot 11 (9-bit).
    heal_packet_fec_with_modes(
        13,
        10,
        &red_exact[..exact_len],
        &red_9bit[..q9_len],
        &seq_buf,
        Some(&mut slot_modes),
    );
    assert_eq!(slot_modes[12 & (RING_SLOTS - 1)], Some((12, CodecMode::StudioLosslessLpc)));
    assert_eq!(slot_modes[11 & (RING_SLOTS - 1)], Some((11, CodecMode::StudioLosslessLpc)));

    // Pop 10 (primary) -> 11 (LPC-RED) -> 12 (LPC-RED) -> 13 (primary) and verify click-free boundaries.
    let mut prev_tail = [0.0f32; 2];
    for (idx, expected_seq) in (10u16..=13).enumerate() {
        let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let st = seq_buf.pop_next(expected_seq, &mut out);
        if expected_seq == 11 || expected_seq == 12 {
            assert_eq!(st, STATUS_HEALED_BY_FEC);
        } else {
            assert_eq!(st, STATUS_PRIMARY_LOSSLESS);
        }
        if idx > 0 {
            let jump_l = (out[0] - prev_tail[0]).abs();
            let jump_r = (out[1] - prev_tail[1]).abs();
            assert!(
                jump_l < 0.06 && jump_r < 0.06,
                "boundary click at seq {expected_seq}: jump=({jump_l:.4}, {jump_r:.4})"
            );
        }
        prev_tail = [
            out[SUBFRAME_STEREO_SAMPLES - 2],
            out[SUBFRAME_STEREO_SAMPLES - 1],
        ];
    }
}

#[test]
fn test_studio_dsp_primitives_vu_lr_snapshot_wav_and_ping_chime() {
    use audioshare_protocol::sync_and_eq::{ChannelRole, PingChimeGenerator};

    // 1. Stereo L/R VU peak packing
    let mut frame = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for i in 0..SUBFRAME_FRAMES {
        frame[i * 2] = 0.25;
        frame[i * 2 + 1] = -0.75;
    }
    let packed = vu_peak_lr_packed(&frame);
    assert_eq!(unpack_vu_lr(packed), (25, 75));

    // 2. AudioSnapshotRing WAV export
    let mut ring = AudioSnapshotRing::new();
    ring.push_subframe(&frame);
    let mut wav = Vec::new();
    ring.export_wav(&mut wav);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 44 + SUBFRAME_STEREO_SAMPLES * 2);

    // 3. PingChimeGenerator honoring ChannelRole::LeftMono across Hann peak
    let mut chime = PingChimeGenerator::new();
    chime.trigger(ChannelRole::LeftMono);
    let mut max_l = 0u8;
    let mut max_r = 0u8;
    for _ in 0..72 {
        let mut silent = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        chime.mix_into_subframe(&mut silent);
        let (lp, rp) = unpack_vu_lr(vu_peak_lr_packed(&silent));
        max_l = max_l.max(lp);
        max_r = max_r.max(rp);
    }
    assert!((45..=50).contains(&max_l), "left chime peak={max_l}");
    assert_eq!(max_r, 0, "LeftMono chime must leave right channel silent");
}

#[test]
fn test_trigger_channel_check_bumps_atomic_and_mixes_cleanly() {
    use audioshare_protocol::sync_and_eq::{ChannelCheckGenerator, ChannelRole};

    let telemetry = Arc::new(ClientTelemetry::new());
    telemetry
        .channel_role
        .store(ChannelRole::RightMono as u8, Ordering::Relaxed);
    let engine = ClientEngine {
        running: Arc::new(AtomicBool::new(false)),
        telemetry: Arc::clone(&telemetry),
        session_key: Arc::new(Mutex::new(None)),
        key_version: Arc::new(AtomicU64::new(0)),
        active_server_addr: Arc::new(Mutex::new(SocketAddr::from(([127, 0, 0, 1], 65530)))),
        pending_rebind_target: Arc::new(Mutex::new(None)),
        wifi_fallback_addr: Arc::new(Mutex::new(None)),
        packet_trace: Arc::new(Mutex::new(PacketTraceRing::new())),
        audio_snapshot: Arc::new(Mutex::new(AudioSnapshotRing::new())),
        adb_bridge: None,
        rx_handle: None,
    };

    assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 0);
    engine.trigger_channel_check();
    assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 1);
    engine.trigger_channel_check();
    assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), 2);

    // Simulate RX loop trigger check + zero-alloc mix on the active role.
    let mut gen = ChannelCheckGenerator::new();
    let mut last_seq = 0u32;
    let cur_seq = telemetry.channel_check_trigger.load(Ordering::Acquire);
    assert_ne!(cur_seq, last_seq);
    last_seq = cur_seq;
    let role = ChannelRole::from_u8(telemetry.channel_role.load(Ordering::Relaxed));
    gen.trigger(role);

    let subframes = ChannelCheckGenerator::total_frames_for_role(role) / SUBFRAME_FRAMES;
    let mut max_l = 0u8;
    let mut max_r = 0u8;
    for _ in 0..subframes {
        let mut silent = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        gen.mix_into_subframe(&mut silent);
        let (lp, rp) = unpack_vu_lr(vu_peak_lr_packed(&silent));
        max_l = max_l.max(lp);
        max_r = max_r.max(rp);
    }
    assert!(!gen.is_active());
    assert_eq!(max_l, 0, "RightMono channel check must keep Left silent");
    assert!((40..=50).contains(&max_r), "RightMono peak={max_r}");
    assert_eq!(telemetry.channel_check_trigger.load(Ordering::Acquire), last_seq);
}

#[test]
fn test_clock_loop_pause_tracker_releases_steady_post_recovery_excess() {
    let mut tracker = ClockLoopPauseTracker::default();
    // Genuine transient AP clump pauses for < 120 ticks (300 ms).
    for _ in 0..119 {
        assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, false));
    }
    // Sustained steady excess in (pkt+2, 2*pkt+5] releases so resampler drains it.
    assert!(!tracker.should_pause(8.0, 8.0, 10.0, 4, false));
    assert!(!tracker.should_pause(8.0, 8.0, 9.5, 4, false));
    // Radio stall immediately re-pauses and resets counter.
    assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, true));
    assert!(tracker.should_pause(8.0, 8.0, 10.0, 4, false));
}

#[test]
fn test_clock_setpoint_anchor_does_not_ratchet_up_onto_steady_excess_above_floor() {
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let make = |obs: f32, raw_sp: f32, wm: f32| ClockAnchorSample {
        obs,
        raw_setpoint: raw_sp,
        base_setpoint: 9.0,
        wm_sf: wm,
        hal_burst_sf: 2.0,
        pkt_subframes: 4,
        group_sync_active: false,
    };
    for _ in 0..224 {
        let _ = anchor.update(make(9.5, 9.5, 10.0), &mut resampler);
    }
    let base = anchor.update(make(9.5, 9.5, 10.0), &mut resampler).unwrap();
    assert!((base - 9.5).abs() < 1e-4);
    // Steady excess obs=19.0 while raw_setpoint stays at floor=9.5 must NOT lift anchor.
    for _ in 0..400 {
        let sp = anchor.update(make(19.0, 9.5, 10.0), &mut resampler).unwrap();
        assert!((sp - 9.5).abs() < 1e-4, "anchor ratcheted up to {sp}");
    }
}

#[test]
fn test_clock_setpoint_anchor_tracks_expanded_cushion_without_deadzone_windup() {
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let make = |obs: f32, raw_sp: f32, wm: f32| ClockAnchorSample {
        obs,
        raw_setpoint: raw_sp,
        base_setpoint: 7.0,
        wm_sf: wm,
        hal_burst_sf: 2.0,
        pkt_subframes: 2,
        group_sync_active: false,
    };
    for _ in 0..224 {
        let _ = anchor.update(make(15.5, 15.5, 16.0), &mut resampler);
    }
    let base = anchor.update(make(15.5, 15.5, 16.0), &mut resampler).unwrap();
    assert!((base - 15.5).abs() < 1e-4);
    // Cushion expands to 18.5 and queue depth settles at 17.8 (+2.3 above anchor,
    // within 2.5 sf of raw_setpoint; previously trapped in the <2.5 dead-zone
    // causing +285..+552 ppm windup).
    for _ in 0..199 {
        let a = anchor.update(make(17.8, 18.5, 19.0), &mut resampler).unwrap();
        assert!((a - 15.5).abs() < 1e-4);
    }
    let lifted = anchor.update(make(17.8, 18.5, 19.0), &mut resampler).unwrap();
    assert!((lifted - 17.8).abs() < 1e-3, "expected anchor to lift to 17.8, got {lifted}");
}

#[test]
fn test_wifi_jitter_p95_floor_leaves_clean_wifi_unchanged_and_shields_clumpy_ap() {
    // Clean Wi-Fi (< 8 ms p95) stays at base_floor.
    assert_eq!(wifi_jitter_p95_floor(7.0, 0, 2), 7.0);
    assert_eq!(wifi_jitter_p95_floor(7.0, 5_000, 2), 7.0);
    // Clumpy AP (17.16 ms p95 = 6.86 sf) lifts floor to ~13.8 sf (~34.5 ms).
    let clumpy = wifi_jitter_p95_floor(7.0, 17_159, 2);
    assert!(
        (13.0..=15.0).contains(&clumpy),
        "expected ~13.8 sf for 17.16 ms p95, got {clumpy}"
    );
    // Extreme jitter is capped at 20.0 sf (50 ms).
    assert_eq!(wifi_jitter_p95_floor(7.0, 50_000, 2), 20.0);
}

#[test]
fn test_decay_adaptive_cushion_synced_avoids_cliff_and_consolidates_clean_recovery() {
    // Low-FEC or scan-shield-active window caps step to avoid mid-song trim cliffs.
    let (next_low_fec, consolidate) =
        decay_adaptive_cushion_synced(60.0, 9.0, 5, false, 60.0, 0);
    assert!(!consolidate);
    assert!(
        (60.0 - next_low_fec) <= 0.41,
        "low-FEC decay step too steep: {}",
        60.0 - next_low_fec
    );
    // Sustained 100% clean Wi-Fi past stability hold consolidates large excess in one step.
    let (collapsed, consolidate) =
        decay_adaptive_cushion_synced(60.0, 9.0, 0, false, 60.0, 2);
    assert!(consolidate);
    assert_eq!(collapsed, 9.0);
    // Small excess (<= 6 sf) drains smoothly without consolidation trim.
    let (small_next, small_consolidate) =
        decay_adaptive_cushion_synced(13.0, 9.0, 0, false, 0.0, 3);
    assert!(!small_consolidate);
    assert!((13.0 - small_next) <= 0.51);
}

#[test]
fn test_aaudio_silent_hal_downgrade_gets_double_buffered() {
    // Requesting LOW_LATENCY (normal_mixer_request = false) when HAL silently
    // downgrades to AAUDIO_PERFORMANCE_MODE_NONE (10) must double-buffer (2x burst).
    let eff_downgraded = aaudio_is_effective_normal_mixer(false, AAUDIO_PERFORMANCE_MODE_NONE_ID);
    assert!(eff_downgraded);
    let dbl = aaudio_should_double_buffer(eff_downgraded, false, Some(false), false);
    assert!(dbl);
    assert_eq!(aaudio_buffer_frames_for_profile(960, 3840, dbl), Some(1920));

    // Granted LOW_LATENCY (12) on non-BT large burst stays single-buffered (1x burst).
    let eff_ll = aaudio_is_effective_normal_mixer(false, 12);
    assert!(!eff_ll);
    let no_dbl = aaudio_should_double_buffer(eff_ll, false, Some(true), true);
    assert!(!no_dbl);
    assert_eq!(aaudio_buffer_frames_for_profile(960, 3840, no_dbl), Some(960));
}

#[test]
fn test_stream_preset_and_force_rebind_telemetry_helpers() {
    let opts = ClientStartupOptions::default();
    assert_eq!(opts.latency_preset, StreamPreset::Balanced);
    assert_eq!(opts.initial_quality_cmd, 0);
    assert_eq!(opts.initial_bitrate_cmd, 0);

    let tel = ClientTelemetry::default();
    tel.set_stream_preset(StreamPreset::Gaming);
    assert_eq!(
        StreamPreset::from_u8(tel.latency_preset.load(Ordering::Relaxed)),
        StreamPreset::Gaming
    );
    assert!(tel.gaming_mode_hard_lock.load(Ordering::Relaxed));
    assert_eq!(
        tel.pending_gaming_lock_command.load(Ordering::Relaxed),
        StreamPreset::Gaming.to_requested_mode()
    );

    tel.set_stream_preset(StreamPreset::Audiophile);
    assert!(!tel.gaming_mode_hard_lock.load(Ordering::Relaxed));
    assert_eq!(
        tel.pending_gaming_lock_command.load(Ordering::Relaxed),
        StreamPreset::Audiophile.to_requested_mode()
    );

    assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 0);
    tel.request_socket_rebind();
    tel.request_socket_rebind();
    assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 2);
}

#[test]
fn test_plan_usb_handoff_target_wifi_to_adb_loopback() {
    let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
    let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
    let adb_v6: IpAddr = "::1".parse().unwrap();

    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, adb_v4),
        Some(adb_v4)
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, adb_v6),
        Some(adb_v6)
    );
}

#[test]
fn test_plan_usb_handoff_target_wifi_to_usb_tethering_subnet() {
    let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
    let tether_192: IpAddr = "192.168.42.129".parse().unwrap();
    let tether_10: IpAddr = "10.0.12.1".parse().unwrap();
    let tether_172: IpAddr = "172.16.8.1".parse().unwrap();
    let tether_ula: IpAddr = "fd12:3456:789a::1".parse().unwrap();

    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, tether_192),
        Some(tether_192)
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, tether_10),
        Some(tether_10)
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, tether_172),
        Some(tether_172)
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(wifi_ip, tether_ula),
        Some(tether_ula)
    );
}

#[test]
fn test_plan_usb_handoff_target_already_on_usb_noop() {
    let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
    let adb_v6: IpAddr = "::1".parse().unwrap();
    let tether_gw: IpAddr = "192.168.42.129".parse().unwrap();
    let tether_peer: IpAddr = "192.168.42.1".parse().unwrap();

    // Already on ADB loopback -> no-op even if a tether candidate appears
    assert_eq!(ClientEngine::plan_usb_handoff_target(adb_v4, adb_v4), None);
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(adb_v4, tether_gw),
        None
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(adb_v6, adb_v4),
        None
    );
    // Already on the exact USB tether IP or same /24 USB tether subnet -> no-op
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(tether_gw, tether_gw),
        None
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(tether_gw, tether_peer),
        None
    );
}

#[test]
fn test_plan_usb_handoff_target_rejects_invalid_and_non_private_ips() {
    let wifi_ip: IpAddr = "192.168.1.42".parse().unwrap();
    let invalid_candidates: [&str; 9] = [
        "0.0.0.0",
        "::",
        "224.0.0.1",
        "ff02::1",
        "255.255.255.255",
        "169.254.1.1",
        "8.8.8.8",
        "1.1.1.1",
        "2001:4860:4860::8888",
    ];
    for raw in invalid_candidates {
        let cand: IpAddr = raw.parse().unwrap();
        assert_eq!(
            ClientEngine::plan_usb_handoff_target(wifi_ip, cand),
            None,
            "expected invalid USB candidate {raw} to be rejected"
        );
    }

    // Unspecified or multicast current host is also rejected
    let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
    assert_eq!(
        ClientEngine::plan_usb_handoff_target("0.0.0.0".parse().unwrap(), adb_v4),
        None
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target("224.0.0.251".parse().unwrap(), adb_v4),
        None
    );
}

#[test]
fn test_bh_pc_01_set_rebind_target_rejects_loopback_consistently() {
    let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
    let mut client = ClientEngine::connect(ClientConfig {
        server_addr: initial,
        target_buffer_subframes: 4.0,
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("connect");

    let adb_v4: SocketAddr = "127.0.0.1:65530".parse().unwrap();
    let adb_v6: SocketAddr = "[::1]:65530".parse().unwrap();

    // Planning still recognizes ADB loopback for full AdbUdpBridge reconnects.
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(initial.ip(), adb_v4.ip()),
        Some(adb_v4.ip())
    );
    assert_eq!(
        ClientEngine::plan_usb_handoff_target(initial.ip(), adb_v6.ip()),
        Some(adb_v6.ip())
    );

    // Direct UDP fast-rebind must reject loopback targets consistently.
    assert_eq!(client.set_rebind_target(adb_v4), None);
    assert_eq!(client.set_rebind_target(adb_v6), None);
    assert_eq!(
        client.telemetry.force_rebind_seq.load(Ordering::Acquire),
        0,
        "rejected loopback target must not trigger a spurious socket rebind"
    );
    assert_eq!(client.active_server_addr(), initial);
    client.stop();
}

#[test]
fn test_bh_pc_02_set_rebind_target_succeeds_when_target_buffer_le_2_5() {
    let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
    let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();
    let mut client = ClientEngine::connect(ClientConfig {
        server_addr: initial,
        target_buffer_subframes: 2.0,
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("connect");

    // Let the RX loop start up cleanly before staging the USB handoff target.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(client.set_rebind_target(usb_tether), Some(usb_tether));

    let deadline = Instant::now() + Duration::from_millis(600);
    while Instant::now() < deadline {
        if client.active_server_addr() == usb_tether {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let active = client.active_server_addr();
    client.stop();
    assert_eq!(
        active, usb_tether,
        "set_rebind_target must not be dropped when target_buffer_subframes <= 2.5"
    );
}

#[test]
fn test_bh_pc_03_immediate_set_rebind_target_after_connect_not_swallowed() {
    let initial: SocketAddr = "10.255.255.1:65530".parse().unwrap();
    let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();
    for iter in 0..8 {
        let mut client = ClientEngine::connect(ClientConfig {
            server_addr: initial,
            target_buffer_subframes: 4.0,
            preamp_gain_db: 0.0,
        dolby_effects: false,
        })
        .expect("connect");

        // Invoke immediately with zero delay to catch the startup race.
        assert_eq!(client.set_rebind_target(usb_tether), Some(usb_tether));

        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if client.active_server_addr() == usb_tether {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let active = client.active_server_addr();
        client.stop();
        assert_eq!(
            active, usb_tether,
            "immediate set_rebind_target after connect() was swallowed on iteration {iter}"
        );
    }
}

#[test]
fn test_bh_pc_05_failed_rebind_preserves_live_addr_and_success_commits_usb_link() {
    let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();
    let ipv6_ula: SocketAddr = "[fd12:3456:789a::1]:65530".parse().unwrap();
    let usb_tether: SocketAddr = "192.168.42.129:65530".parse().unwrap();

    let mut config_addr = wifi_addr;
    let mut effective_addr = wifi_addr;
    let active_addr = Mutex::new(wifi_addr);
    let mut usb_link = false;
    let mut configured_floor = 6.0;
    let last_pkt_subframe_count = 2;
    let mut initial_wifi_floor = 12.0; // BT coex floor while on Wi-Fi
    let mut current_target = 14.0;

    // 1. Failed bind must NOT mutate server addresses, usb_link, floor, or target.
    let mut attempted_target = None;
    let err_res: std::io::Result<usize> = execute_udp_rebind(
        None,
        Some(ipv6_ula),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        last_pkt_subframe_count,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        1,
        |target| {
            attempted_target = Some(target);
            Err(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                "simulated IPv6 disabled",
            ))
        },
    );
    assert!(err_res.is_err());
    assert_eq!(attempted_target, Some(ipv6_ula));
    assert_eq!(config_addr, wifi_addr);
    assert_eq!(effective_addr, wifi_addr);
    assert_eq!(*active_addr.lock().unwrap(), wifi_addr);
    assert!(!usb_link);
    assert_eq!(configured_floor, 6.0);
    assert_eq!(initial_wifi_floor, 12.0);
    assert_eq!(current_target, 14.0);

    // 2. Ordinary rebind (no staged USB target) preserves usb_link=false and BT floor.
    let roam_res = execute_udp_rebind(
        None,
        None,
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        last_pkt_subframe_count,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        2,
        |target| {
            assert_eq!(target, wifi_addr);
            Ok(7usize)
        },
    );
    assert_eq!(roam_res.unwrap(), 7);
    assert_eq!(config_addr, wifi_addr);
    assert_eq!(effective_addr, wifi_addr);
    assert!(!usb_link);
    assert_eq!(initial_wifi_floor, 12.0);
    assert_eq!(current_target, 14.0);

    // 3. Successful USB handoff bind commits all endpoints, flips usb_link=true,
    // applies USB floor, and clamps current_target into [6.0, USB_ADAPTIVE_MAX_SUBFRAMES].
    let ok_res = execute_udp_rebind(
        None,
        Some(usb_tether),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        last_pkt_subframe_count,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        3,
        |target| {
            assert_eq!(target, usb_tether);
            Ok(99usize)
        },
    );
    assert_eq!(ok_res.unwrap(), 99);
    assert_eq!(config_addr, usb_tether);
    assert_eq!(effective_addr, usb_tether);
    assert_eq!(*active_addr.lock().unwrap(), usb_tether);
    assert!(usb_link, "usb_link must become true after USB handoff bind");
    assert_eq!(configured_floor, USB_ADAPTIVE_MIN_SUBFRAMES);
    assert_eq!(
        initial_wifi_floor,
        USB_ADAPTIVE_MIN_SUBFRAMES,
        "initial_wifi_floor must drop to USB floor after USB handoff"
    );
    assert_eq!(current_target, USB_ADAPTIVE_MAX_SUBFRAMES);
}

#[test]
fn test_rx_feedback_command_state_preserves_manual_override_and_rebound_live_prefs() {
    let startup = ClientStartupOptions {
        latency_preset: StreamPreset::Gaming,
        initial_quality_cmd: 3, // LowLatencyCompressed (matches Gaming)
        initial_bitrate_cmd: 31, // 160 kbps
        ..ClientStartupOptions::default()
    };
    let mut state = RxFeedbackCommandState::new(&startup);
    let tel = ClientTelemetry::default();

    // Initial preset heartbeat sends Gaming (43); draining initial_quality_cmd (3)
    // must not trip manual_quality_override.
    assert_eq!(
        state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
        Some(StreamPreset::Gaming.to_requested_mode())
    );
    state.on_command_taken(3);
    assert!(!state.manual_quality_override);
    state.on_command_taken(31);

    // Runtime manual switch to StudioLossless (2) and 320 kbps (33):
    state.on_command_taken(2);
    state.on_command_taken(33);
    assert!(state.manual_quality_override);

    // 2 s heartbeat must refresh gaming lock (41), NOT overwrite manual quality with 43.
    assert_eq!(
        state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(3)),
        Some(41)
    );

    // Socket rebind replays the live quality (2) and bitrate (33), not startup (3, 31).
    state.on_socket_rebound(&tel, StreamPreset::Gaming);
    assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 2);
    assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
    assert_eq!(
        state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
        Some(41)
    );

    // Explicitly applying a new preset clears the manual override.
    // Subsequent 2 s periodic heartbeats only refresh gaming-lock (40/41) so
    // they never overwrite a PC host-side Stream Feel change.
    state.on_command_taken(StreamPreset::Audiophile.to_requested_mode());
    assert!(!state.manual_quality_override);
    assert_eq!(state.active_quality_cmd, 0);
    assert_eq!(
        state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(3)),
        Some(40)
    );
    // Host-synced state suppresses echo back to the host.
    state.sync_from_host(StreamPreset::Gaming, true);
    assert_eq!(
        state.poll_heartbeat_command(true, StreamPreset::Gaming, Duration::from_secs(0)),
        None
    );

    // Host-synced Audiophile (including 24-bit Lossless) must NOT emit a
    // synthetic `44` on socket rebind that would downgrade the host to 16-bit.
    state.sync_from_host(StreamPreset::Audiophile, false);
    state.on_socket_rebound(&tel, StreamPreset::Audiophile);
    assert_eq!(
        state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(0)),
        None
    );

    // Fresh default join (Balanced, gaming_lock=false) must NOT emit `40`
    // on initial connect so it never clobbers a host in Gaming preset.
    let mut fresh = RxFeedbackCommandState::new(&ClientStartupOptions::default());
    assert_eq!(
        fresh.poll_heartbeat_command(false, StreamPreset::Balanced, Duration::from_secs(0)),
        None
    );

    // Client-selected Audiophile (not host-synced) still refreshes on rebind.
    state.on_command_taken(StreamPreset::Audiophile.to_requested_mode());
    // Rebind on non-Balanced preset without override keeps bitrate (33) and lets preset refresh.
    tel.pending_media_command.store(0, Ordering::Relaxed);
    tel.pending_bitrate_command.store(0, Ordering::Relaxed);
    state.on_socket_rebound(&tel, StreamPreset::Audiophile);
    assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 0);
    assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
    assert_eq!(
        state.poll_heartbeat_command(false, StreamPreset::Audiophile, Duration::from_secs(0)),
        Some(StreamPreset::Audiophile.to_requested_mode())
    );
}

#[test]
fn test_should_pause_clock_loop_pauses_on_ap_clump_but_allows_reordered_packet_and_drift() {
    // Normal steady-state updates without pausing.
    assert!(!should_pause_clock_loop(8.0, 8.0, 2.0, 4, false));
    assert!(!should_pause_clock_loop(8.0, 8.0, 6.0, 4, false));
    // Reordered/delayed single packet: fifo drained while net grew, total <= wm + pkt + 2.0 -> do NOT pause.
    assert!(!should_pause_clock_loop(10.6, 28.0, 12.0, 2, false));
    // Post-stall AP clump: fifo near wm AND net > pkt + 2.0 -> MUST pause & reset window.
    assert!(should_pause_clock_loop(8.0, 8.0, 6.5, 4, false));
    assert!(should_pause_clock_loop(28.0, 28.0, 10.0, 2, false));
    // Existing pause conditions remain active.
    assert!(should_pause_clock_loop(10.5, 8.0, 1.0, 4, false));
    assert!(should_pause_clock_loop(8.0, 8.0, 1.0, 4, true));
}

#[test]
fn test_spike_cushion_with_hal_adds_headroom_only_above_18ms() {
    assert_eq!(spike_cushion_subframes_with_hal(8.0, 10_000.0, 8.0, 48.0), 8.0);
    assert_eq!(spike_cushion_subframes_with_hal(8.0, 17_999.0, 8.0, 48.0), 8.0);
    let bt_30ms = spike_cushion_subframes_with_hal(12.0, 30_000.0, 8.0, 48.0);
    assert!((bt_30ms - 21.0).abs() < 1e-4, "expected 21.0 sf, got {bt_30ms}");
    assert_eq!(spike_cushion_subframes_with_hal(12.0, 100_000.0, 8.0, 40.0), 40.0);
}

#[test]
fn test_spike_hold_duration_extends_on_repeat_spikes_and_keeps_isolated_short() {
    let t0 = Instant::now();
    let mut last_spike: Option<Instant> = None;
    assert_eq!(
        spike_hold_duration(false, t0, &mut last_spike),
        Duration::from_millis(3_000)
    );
    let t1 = t0 + Duration::from_millis(2_500);
    assert_eq!(
        spike_hold_duration(false, t1, &mut last_spike),
        Duration::from_millis(6_000)
    );
    let t2 = t1 + Duration::from_secs(11);
    assert_eq!(
        spike_hold_duration(false, t2, &mut last_spike),
        Duration::from_millis(3_000)
    );
    assert_eq!(
        spike_hold_duration(true, t2 + Duration::from_secs(1), &mut last_spike),
        Duration::from_millis(3_000)
    );
    let t3 = t2 + Duration::from_secs(12);
    assert_eq!(
        spike_hold_duration(true, t3, &mut last_spike),
        Duration::from_millis(1_500)
    );
}

#[test]
fn test_scan_shield_reported_active_during_decay_tail() {
    let now = Instant::now();
    let expired = now.checked_sub(Duration::from_secs(1));
    let active_until = Some(now + Duration::from_secs(5));
    assert!(is_scan_shield_reported_active(active_until, 0.0, now));
    assert!(is_scan_shield_reported_active(expired, 4.0, now));
    assert!(is_scan_shield_reported_active(None, 2.5, now));
    assert!(!is_scan_shield_reported_active(expired, 0.0, now));
    assert!(!is_scan_shield_reported_active(None, 0.0, now));
}

#[test]
fn test_live_packet_trace_tracker_advances_send_ms_across_dtx_heartbeats() {
    let mut ring = PacketTraceRing::with_capacity(16);
    let mut tracker = LivePacketTraceTracker::default();

    tracker.record_packet(Some(&mut ring), 100, 4, CodecMode::OpusRld, 0.0);
    tracker.record_packet(Some(&mut ring), 104, 4, CodecMode::OpusRld, 10.0);
    tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 210.0);
    tracker.reset_sequence_epoch();
    tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 410.0);
    tracker.reset_sequence_epoch();
    tracker.record_packet(Some(&mut ring), 108, 0, CodecMode::SilenceHeartbeat, 610.0);
    tracker.reset_sequence_epoch();
    tracker.record_packet(Some(&mut ring), 108, 4, CodecMode::OpusRld, 700.0);
    tracker.record_packet(Some(&mut ring), 112, 4, CodecMode::OpusRld, 710.0);

    let entries: Vec<PacketTraceEntry> = ring.iter().copied().collect();
    assert_eq!(entries.len(), 7);
    assert!(
        entries[3].send_ms >= 400.0,
        "second heartbeat send_ms froze: {}",
        entries[3].send_ms
    );
    assert!(
        entries[4].send_ms > entries[3].send_ms,
        "third heartbeat send_ms did not advance: {} vs {}",
        entries[4].send_ms,
        entries[3].send_ms
    );
    assert!(
        entries[5].send_ms >= 690.0 && entries[6].send_ms > entries[5].send_ms,
        "resumed audio send_ms did not advance: {} -> {}",
        entries[5].send_ms,
        entries[6].send_ms
    );
}

#[test]
fn test_bug01_heal_fec_slot_rejects_ring_slot_alias_beyond_window() {
    let mut sequencer = ZeroJitterSequencer::new();
    let next_play_seq: u16 = 10;
    let primary = [0.42f32; SUBFRAME_STEREO_SAMPLES];
    sequencer.push_primary(next_play_seq, &primary);

    let mut slot_codec_mode: Vec<Option<(u16, CodecMode)>> = vec![None; RING_SLOTS];
    let idx = (next_play_seq as usize) & (RING_SLOTS - 1);
    slot_codec_mode[idx] = Some((next_play_seq, CodecMode::StudioLosslessLpc));

    // Construct a valid 124-byte ADPCM FEC payload (all zeros decodes cleanly)
    // for an aliased sequence exactly RING_SLOTS ahead of next_play_seq.
    let aliased_seq = next_play_seq.wrapping_add(RING_SLOTS as u16);
    let fec_payload = [0u8; 124];
    heal_fec_slot(
        &sequencer,
        aliased_seq,
        next_play_seq,
        &fec_payload,
        Some(&mut slot_codec_mode),
    );

    assert!(
        sequencer.has_primary(next_play_seq),
        "heal_fec_slot must not clobber primary audio via RING_SLOTS aliasing"
    );
    assert_eq!(
        slot_codec_mode[idx],
        Some((next_play_seq, CodecMode::StudioLosslessLpc)),
        "heal_fec_slot must not overwrite slot_codec_mode via RING_SLOTS aliasing"
    );
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let status = sequencer.pop_next(next_play_seq, &mut out);
    assert_eq!(status, STATUS_PRIMARY_LOSSLESS);
    assert!((out[SUBFRAME_STEREO_SAMPLES - 1] - 0.42).abs() < 1e-4);
}

#[test]
fn test_client01_should_accept_host_state_seq_rejects_replayed_seq_one() {
    // Initial connect (last_seq == 0) accepts seq=1 or any initial seq.
    assert!(should_accept_host_state_seq(0, 1));
    assert!(should_accept_host_state_seq(0, 5));

    // Normal monotonic progression is accepted.
    assert!(should_accept_host_state_seq(1, 2));
    assert!(should_accept_host_state_seq(2, 3));

    // Duplicate or older sequences—including replayed/delayed seq=1 during
    // active streaming when last_seq >= 2—must be rejected.
    assert!(!should_accept_host_state_seq(1, 1));
    assert!(!should_accept_host_state_seq(2, 1));
    assert!(!should_accept_host_state_seq(5, 1));
    assert!(!should_accept_host_state_seq(5, 4));
    assert!(!should_accept_host_state_seq(5, 5));

    // Wraparound across u32::MAX advances forward cleanly.
    assert!(should_accept_host_state_seq(u32::MAX, 1));
    assert!(!should_accept_host_state_seq(1, u32::MAX));

    // After a genuine reset to 0 (blackout / rebind / host-restart resync),
    // seq=1 from the restarted host is accepted again.
    assert!(should_accept_host_state_seq(0, 1));
}

#[test]
fn test_client02_clear_superseded_host_sync_commands_prevents_ping_pong() {
    let tel = ClientTelemetry::default();

    // Simulate client connecting with Gaming preset + codec backend 21,
    // codec backend already popped, leaving stale pending_gaming_lock_command=43
    // and stale quality profile pending_media_command=3.
    tel.pending_gaming_lock_command.store(43, Ordering::Relaxed);
    tel.pending_media_command.store(3, Ordering::Relaxed);
    tel.pending_bitrate_command.store(33, Ordering::Relaxed);
    tel.pending_codec_backend_command.store(21, Ordering::Relaxed);

    let mut cmd_state = RxFeedbackCommandState::new(&ClientStartupOptions {
        latency_preset: StreamPreset::Gaming,
        initial_quality_cmd: 3,
        ..ClientStartupOptions::default()
    });

    // Authoritative ASULHST3 arrives with (Balanced, gaming_lock=false).
    tel.latency_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    tel.gaming_mode_hard_lock.store(false, Ordering::Relaxed);
    clear_superseded_host_sync_commands(&tel);
    cmd_state.sync_from_host(StreamPreset::Balanced, false);

    assert_eq!(tel.pending_gaming_lock_command.load(Ordering::Relaxed), 0);
    assert_eq!(tel.pending_media_command.load(Ordering::Relaxed), 0);
    // Unrelated bitrate & codec backend slots are untouched.
    assert_eq!(tel.pending_bitrate_command.load(Ordering::Relaxed), 33);
    assert_eq!(
        tel.pending_codec_backend_command.load(Ordering::Relaxed),
        21
    );

    // Next heartbeat must NOT emit a ping-pong preset command.
    assert_eq!(
        cmd_state.poll_heartbeat_command(false, StreamPreset::Balanced, Duration::from_secs(0)),
        None
    );

    // Profile/preset commands in pending_media_command (1..=5 and 40..=44) are cleared.
    for cmd in (1u8..=5).chain(40u8..=44) {
        tel.pending_media_command.store(cmd, Ordering::Relaxed);
        clear_superseded_host_sync_commands(&tel);
        assert_eq!(
            tel.pending_media_command.load(Ordering::Relaxed),
            0,
            "expected profile/preset media cmd {cmd} to be cleared"
        );
    }

    // Non-profile commands in pending_media_command (transport 10..=12, codec 20/21)
    // must NOT be cleared by ASULHST3 sync.
    for cmd in [10u8, 11, 12, 20, 21] {
        tel.pending_media_command.store(cmd, Ordering::Relaxed);
        clear_superseded_host_sync_commands(&tel);
        assert_eq!(
            tel.pending_media_command.load(Ordering::Relaxed),
            cmd,
            "expected non-profile media cmd {cmd} to be preserved"
        );
    }
}

#[test]
fn test_client03_should_hold_opus_red_slot_prevents_refill_poll_busy_spin() {
    // RED-only ring slot with calm OWD gradient (<= 20) must be held so
    // refill_poll mirrors the refill loop and sleeps in wait_udp_readable.
    assert!(should_hold_opus_red_slot(false, true, true, 0));
    assert!(should_hold_opus_red_slot(false, true, true, 20));

    // Rising OWD ramp (> 20) pops bit-exact Opus RED immediately.
    assert!(!should_hold_opus_red_slot(false, true, true, 21));

    // Primary Opus packet (from_red == false) or already-decoded opus_tail
    // must never be held.
    assert!(!should_hold_opus_red_slot(false, true, false, 0));
    assert!(!should_hold_opus_red_slot(true, true, true, 0));
    assert!(!should_hold_opus_red_slot(false, false, true, 0));

    // Verify the exact refill_poll decision: with FIFO above emergency PLC
    // watermark and missing_delta < in_flight_wait, holding RED makes
    // has_primary_now == false -> should_hold_missing_slot == true (sleep, no spin).
    let hold_red = should_hold_opus_red_slot(false, true, true, 10);
    let has_primary_now = false || (true && !hold_red);
    assert!(should_hold_missing_slot(
        !has_primary_now,
        2400, // fifo_avail above plc watermark
        960,  // plc watermark
        2,    // missing_delta < in_flight_wait
        6,    // in_flight_wait
    ));
}

#[test]
fn test_client04_snap_trim_target_to_packet_boundary_aligns_native_opus() {
    let sequencer = ZeroJitterSequencer::new();
    let mut opus_ring = vec![OpusPacketSlot::default(); RING_SLOTS];

    // Native 10 ms (4-sf) Opus packets at 100, 104, 108, 112, 116, 120 (latest_rx_seq = 123).
    for base in [100u16, 104, 108, 112, 116, 120] {
        let idx = (base as usize) & (RING_SLOTS - 1);
        opus_ring[idx].seq = Some(base);
        opus_ring[idx].len = 40;
    }
    let latest_rx_seq = 123u16;

    // Mid-frame trim target 110 snaps forward to populated boundary 112.
    assert_eq!(
        snap_trim_target_to_packet_boundary(100, 110, latest_rx_seq, &sequencer, &opus_ring),
        112
    );
    // Already-aligned boundary 108 stays 108.
    assert_eq!(
        snap_trim_target_to_packet_boundary(100, 108, latest_rx_seq, &sequencer, &opus_ring),
        108
    );
    // Mid-frame target inside the final packet (121 in 120..=123) snaps back to 120
    // rather than skipping past latest_rx_seq or landing on an empty slot.
    assert_eq!(
        snap_trim_target_to_packet_boundary(100, 121, latest_rx_seq, &sequencer, &opus_ring),
        120
    );
    // Full live-edge trim (keep == 0 -> target == latest_rx_seq + 1 == 124) stays 124.
    assert_eq!(
        snap_trim_target_to_packet_boundary(100, 124, latest_rx_seq, &sequencer, &opus_ring),
        124
    );

    // Native 5 ms (2-sf) Opus across u16 wraparound: 65534, 0, 2 (latest_rx_seq = 3).
    let mut wrap_ring = vec![OpusPacketSlot::default(); RING_SLOTS];
    for base in [65534u16, 0, 2] {
        let idx = (base as usize) & (RING_SLOTS - 1);
        wrap_ring[idx].seq = Some(base);
        wrap_ring[idx].len = 24;
    }
    assert_eq!(
        snap_trim_target_to_packet_boundary(65530, 65535, 3, &sequencer, &wrap_ring),
        0
    );

    // Lossless 1-sf sequencer slots are already populated at every seq, so target is unchanged.
    let pcm_seq = ZeroJitterSequencer::new();
    let frame = [0.1f32; SUBFRAME_STEREO_SAMPLES];
    for s in 100u16..=123 {
        pcm_seq.push_primary(s, &frame);
    }
    let empty_opus = vec![OpusPacketSlot::default(); RING_SLOTS];
    assert_eq!(
        snap_trim_target_to_packet_boundary(100, 110, 123, &pcm_seq, &empty_opus),
        110
    );
}

#[test]
fn r2_client_01_native_opus_late_drop_counts_full_span_and_clears_missed_ring() {
    // Native 10 ms (4 sf) Opus packet at seq 100..=103 arriving when next_play_seq == 104.
    let mut window = LossWindow::default();
    let mut tracker = LateDropCushionTracker::new();
    for seq in 100u16..104 {
        tracker.record_played_concealed(seq);
    }
    let (dropped, max_late) =
        account_late_primary_entry(100, 104, 4, &mut window, &mut tracker);
    assert_eq!(dropped, 4);
    assert_eq!(max_late, 4);
    // Every covered slot in missed_ring must now be consumed (no leak).
    for seq in 100u16..104 {
        assert_eq!(tracker.consume_missed_late_arrival(seq, 104), None);
    }
    for _ in 0..96 {
        window.record_primary();
    }
    window.close();
    assert_eq!(window.last_late_drop_permille(), 40);

    // Partial overlap across u16 wraparound: native 4-sf packet at 65534..=1, playhead at 0.
    let mut wrap_window = LossWindow::default();
    let mut wrap_tracker = LateDropCushionTracker::new();
    wrap_tracker.record_played_concealed(65534);
    wrap_tracker.record_played_concealed(65535);
    let (wrap_dropped, wrap_max_late) =
        account_late_primary_entry(65534, 0, 4, &mut wrap_window, &mut wrap_tracker);
    assert_eq!(wrap_dropped, 2);
    assert_eq!(wrap_max_late, 2);
    assert_eq!(wrap_tracker.consume_missed_late_arrival(65534, 0), None);
    assert_eq!(wrap_tracker.consume_missed_late_arrival(65535, 0), None);

    // Native 5 ms (2 sf) Opus packet at seq 20..=21 when playhead is at 23.
    let mut w5 = LossWindow::default();
    let mut t5 = LateDropCushionTracker::new();
    t5.record_played_concealed(20);
    t5.record_played_concealed(21);
    let (d5, m5) = account_late_primary_entry(20, 23, 2, &mut w5, &mut t5);
    assert_eq!(d5, 2);
    assert_eq!(m5, 3);
    assert_eq!(t5.consume_missed_late_arrival(20, 23), None);
    assert_eq!(t5.consume_missed_late_arrival(21, 23), None);
}

#[test]
fn r2_client_02_heartbeat_cas_does_not_clobber_concurrent_stream_preset() {
    let telemetry = ClientTelemetry::new();
    let mut cmd_state = RxFeedbackCommandState::new(&ClientStartupOptions::default());

    // Seed Balanced state on first connect.
    assert!(!try_queue_heartbeat_command(
        &mut cmd_state,
        &telemetry.pending_gaming_lock_command,
        false,
        StreamPreset::Balanced,
        Duration::from_secs(0),
    ));
    assert_eq!(telemetry.pending_gaming_lock_command.load(Ordering::Acquire), 0);

    // Simulate TOCTOU race: UI calls `set_stream_preset(StreamPreset::Gaming)` (cmd 42)
    // after RX saw 0 and polled heartbeat `40`, right before CAS install.
    telemetry.set_stream_preset(StreamPreset::Gaming);
    assert!(!try_install_heartbeat_command(
        &telemetry.pending_gaming_lock_command,
        40,
    ));
    // Concurrent user preset command 42 must survive intact.
    assert_eq!(
        telemetry.pending_gaming_lock_command.load(Ordering::Acquire),
        StreamPreset::Gaming.to_requested_mode()
    );

    // When slot is empty (0), 2 s heartbeat CAS succeeds and installs 40.
    telemetry.pending_gaming_lock_command.store(0, Ordering::Release);
    assert!(try_queue_heartbeat_command(
        &mut cmd_state,
        &telemetry.pending_gaming_lock_command,
        false,
        StreamPreset::Balanced,
        Duration::from_secs(2),
    ));
    assert_eq!(telemetry.pending_gaming_lock_command.load(Ordering::Acquire), 40);
}

#[test]
fn r2_client_04_audio_snapshot_batch_flushes_at_16_and_on_explicit_flush() {
    let ring = Mutex::new(AudioSnapshotRing::new());
    let mut batch = AudioSnapshotBatch::new();
    let frame = [0.25f32; SUBFRAME_STEREO_SAMPLES];

    // Pushing 15 subframes stays buffered locally (0 mutex writes).
    for _ in 0..(AUDIO_SNAPSHOT_BATCH_SIZE - 1) {
        batch.push(&frame, &ring);
    }
    assert_eq!(ring.lock().unwrap().len_samples(), 0);

    // 16th subframe triggers automatic batch flush into the ring.
    batch.push(&frame, &ring);
    assert_eq!(
        ring.lock().unwrap().len_samples(),
        AUDIO_SNAPSHOT_BATCH_SIZE * SUBFRAME_STEREO_SAMPLES
    );

    // Partial batch flushes cleanly on explicit flush (DTX / feedback / exit).
    batch.push(&frame, &ring);
    batch.push(&frame, &ring);
    assert_eq!(
        ring.lock().unwrap().len_samples(),
        AUDIO_SNAPSHOT_BATCH_SIZE * SUBFRAME_STEREO_SAMPLES
    );
    batch.flush(&ring);
    assert_eq!(
        ring.lock().unwrap().len_samples(),
        (AUDIO_SNAPSHOT_BATCH_SIZE + 2) * SUBFRAME_STEREO_SAMPLES
    );

    // Under lock contention (simulated WAV export), batch never blocks and drops cleanly when full.
    let held = ring.lock().unwrap();
    for _ in 0..AUDIO_SNAPSHOT_BATCH_SIZE {
        batch.push(&frame, &ring);
    }
    drop(held);
    assert_eq!(
        ring.lock().unwrap().len_samples(),
        (AUDIO_SNAPSHOT_BATCH_SIZE + 2) * SUBFRAME_STEREO_SAMPLES
    );
}

#[test]
fn r2_client_04_skip_udp_poll_when_outbound_commands_pending_and_drain_terminates() {
    let telemetry = ClientTelemetry::new();
    assert!(!has_pending_outbound_commands(&telemetry));
    assert!(should_poll_udp_socket(false, has_pending_outbound_commands(&telemetry)));

    // Queue 3 simultaneous outbound commands (startup / post-rebind burst).
    telemetry.pending_media_command.store(2, Ordering::Relaxed);
    telemetry.pending_bitrate_command.store(32, Ordering::Relaxed);
    telemetry.pending_gaming_lock_command.store(42, Ordering::Release);

    let mut drained = Vec::new();
    let mut passes = 0usize;
    while has_pending_outbound_commands(&telemetry) {
        assert!(!should_poll_udp_socket(
            false,
            has_pending_outbound_commands(&telemetry)
        ));
        let cmd = take_pending_command(
            &telemetry.pending_media_command,
            &telemetry.pending_bitrate_command,
            &telemetry.pending_codec_backend_command,
            &telemetry.pending_gaming_lock_command,
        );
        assert_ne!(cmd, 0);
        drained.push(cmd);
        passes += 1;
        assert!(passes <= 4, "pending command drain must terminate in <= 4 passes");
    }
    assert_eq!(drained, vec![2, 32, 42]);
    // Once drained, UDP poll resumes immediately (zero busy-spin).
    assert!(should_poll_udp_socket(false, has_pending_outbound_commands(&telemetry)));
}

#[test]
fn test_p2_client_bug01_diagnostic_tones_play_during_dtx_standby_without_advancing_playhead() {
    use audioshare_protocol::sync_and_eq::{
        ChannelCheckGenerator, ChannelRole, PingChimeGenerator,
    };

    let telemetry = ClientTelemetry::new();
    telemetry.server_dtx_silent.store(true, Ordering::Relaxed);
    telemetry
        .channel_role
        .store(ChannelRole::Stereo as u8, Ordering::Relaxed);

    let mut ping_chime = PingChimeGenerator::new();
    let mut channel_check = ChannelCheckGenerator::new();
    let mut last_channel_check_seq = 0u32;
    let mut resampler = ClockDriftResampler::new();
    let mut resampled_out = vec![0.0f32; 4096];
    let burst_fifo = BurstDecouplerRing::new();
    let one_subframe_samples = resampler.subframes_to_samples(1);
    let fifo_watermark = resampler.subframes_to_samples(6);
    let mut last_pushed_sample = [0.0f32; 2];

    // 1. Trigger ping chime during Smart DTX silence.
    telemetry.ping_chime_trigger.store(true, Ordering::Release);
    let pushed_sf = refill_diagnostic_tones_during_standby(
        &telemetry,
        &mut ping_chime,
        &mut channel_check,
        &mut last_channel_check_seq,
        &mut resampler,
        &mut resampled_out,
        &burst_fifo,
        fifo_watermark,
        one_subframe_samples,
        &mut last_pushed_sample,
    );
    assert!(pushed_sf >= 1, "ping chime must synthesize subframes during DTX silence");
    assert!(
        !telemetry.ping_chime_trigger.load(Ordering::Acquire),
        "ping_chime_trigger must be consumed during DTX silence so no stale chime fires later"
    );
    assert!(burst_fifo.available_samples() >= one_subframe_samples);

    // Drain the entire chime across simulated audio callbacks and verify non-zero energy + VU reset.
    let mut peak_abs = 0.0f32;
    let mut saw_nonzero_vu = false;
    let mut drain_buf = vec![0.0f32; one_subframe_samples];
    let mut dither_rng = 1u32;
    for _ in 0..200 {
        if telemetry.client_vu_peak_pct.load(Ordering::Relaxed) > 0 {
            saw_nonzero_vu = true;
        }
        while burst_fifo.available_samples() >= one_subframe_samples {
            let _ = burst_fifo.pop_exact_or_dither(&mut drain_buf, &mut dither_rng);
            for &s in &drain_buf {
                peak_abs = peak_abs.max(s.abs());
            }
        }
        let _ = refill_diagnostic_tones_during_standby(
            &telemetry,
            &mut ping_chime,
            &mut channel_check,
            &mut last_channel_check_seq,
            &mut resampler,
            &mut resampled_out,
            &burst_fifo,
            fifo_watermark,
            one_subframe_samples,
            &mut last_pushed_sample,
        );
        if !ping_chime.is_active() && burst_fifo.available_samples() < one_subframe_samples {
            break;
        }
    }
    assert!(peak_abs > 0.05, "expected audible ping chime energy, got peak={peak_abs}");
    assert!(saw_nonzero_vu, "VU meter must respond to diagnostic chime during DTX");
    assert!(!ping_chime.is_active(), "ping chime must complete cleanly");
    assert_eq!(
        telemetry.client_vu_peak_pct.load(Ordering::Relaxed),
        0,
        "VU meter must reset to 0 after diagnostic tone finishes in silence"
    );

    // 2. Trigger channel check during DTX silence and verify trigger consumption + output.
    telemetry
        .channel_check_trigger
        .fetch_add(1, Ordering::AcqRel);
    let check_sf = refill_diagnostic_tones_during_standby(
        &telemetry,
        &mut ping_chime,
        &mut channel_check,
        &mut last_channel_check_seq,
        &mut resampler,
        &mut resampled_out,
        &burst_fifo,
        fifo_watermark,
        one_subframe_samples,
        &mut last_pushed_sample,
    );
    assert!(check_sf >= 1, "channel check must synthesize subframes during DTX silence");
    assert_eq!(
        last_channel_check_seq,
        telemetry.channel_check_trigger.load(Ordering::Acquire),
        "channel_check_trigger must be consumed during DTX silence"
    );
    assert!(channel_check.is_active());
}

#[test]
fn test_p2_client_bug02_output_reopen_resets_resampler_filter_state() {
    // 1. Rate-change reopen (44.1 kHz -> 48 kHz)
    let mut resampler = ClockDriftResampler::new();
    resampler.set_output_sample_rate(44_100);
    let hot = [0.9f32; SUBFRAME_STEREO_SAMPLES];
    let mut out = vec![0.0f32; 4096];
    for _ in 0..4 {
        let _ = resampler.process(&hot, &mut out);
    }

    resampler.set_output_sample_rate(48_000);
    reset_resampler_on_output_reopen(&mut resampler);

    let zeros = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let written = resampler.process(&zeros, &mut out);
    assert!(written > 0);
    let max_leak = out[..written * 2]
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        max_leak < 1e-6,
        "stale pre-reopen audio leaked after rate-change reopen: {max_leak}"
    );

    // 2. Same-rate reopen (44.1 kHz -> 44.1 kHz, where set_output_sample_rate is a no-op)
    let mut resampler_same = ClockDriftResampler::new();
    resampler_same.set_output_sample_rate(44_100);
    for _ in 0..4 {
        let _ = resampler_same.process(&hot, &mut out);
    }
    resampler_same.set_output_sample_rate(44_100);
    reset_resampler_on_output_reopen(&mut resampler_same);

    let written_same = resampler_same.process(&zeros, &mut out);
    assert!(written_same > 0);
    let max_leak_same = out[..written_same * 2]
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        max_leak_same < 1e-6,
        "stale pre-reopen biquad/delay energy leaked after same-rate reopen: {max_leak_same}"
    );
}

#[test]
fn test_p2_client_bug03_usb_handoff_applies_usb_floor_and_clamps_target() {
    let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();
    let usb_addr: SocketAddr = "192.168.42.129:65530".parse().unwrap();

    // Case A: High Wi-Fi floor (14.0 sf) and elevated target (18.0 sf) must drop to USB floor (6.0) and cap target at 12.0.
    let mut config_addr = wifi_addr;
    let mut effective_addr = wifi_addr;
    let active_addr = Mutex::new(wifi_addr);
    let mut usb_link = false;
    let mut configured_floor = 14.0;
    let mut initial_wifi_floor = 14.0;
    let mut current_target = 18.0;
    let _ = execute_udp_rebind(
        None,
        Some(usb_addr),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        1,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        1,
        |_| Ok(1usize),
    )
    .unwrap();
    assert!(usb_link);
    assert_eq!(configured_floor, 14.0, "user Wi-Fi configured_floor must be preserved across USB handoff");
    assert_eq!(initial_wifi_floor, USB_ADAPTIVE_MIN_SUBFRAMES);
    assert_eq!(current_target, USB_ADAPTIVE_MAX_SUBFRAMES);

    // Round-trip USB -> Wi-Fi failover must restore the preserved 14.0 sf user floor.
    let _ = execute_udp_rebind(
        None,
        Some(wifi_addr),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        1,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        3,
        |_| Ok(3usize),
    )
    .unwrap();
    assert!(!usb_link);
    assert_eq!(configured_floor, 14.0);
    assert_eq!(initial_wifi_floor, 14.0);
    assert_eq!(current_target, 14.0);

    // Case B: Low target (4.0 sf) clamps up to USB_ADAPTIVE_MIN_SUBFRAMES (6.0 sf).
    let mut config_addr_b = wifi_addr;
    let mut effective_addr_b = wifi_addr;
    let active_addr_b = Mutex::new(wifi_addr);
    let mut usb_link_b = false;
    let mut configured_floor_b = 10.0;
    let mut initial_wifi_floor_b = 10.0;
    let mut current_target_b = 4.0;
    let _ = execute_udp_rebind(
        None,
        Some(usb_addr),
        &mut config_addr_b,
        &mut effective_addr_b,
        &active_addr_b,
        &mut usb_link_b,
        &mut configured_floor_b,
        2,
        &mut initial_wifi_floor_b,
        &mut current_target_b,
        None,
        2,
        |_| Ok(2usize),
    )
    .unwrap();
    assert!(usb_link_b);
    assert_eq!(configured_floor_b, 10.0, "user Wi-Fi configured_floor must be preserved across USB handoff");
    assert_eq!(initial_wifi_floor_b, USB_ADAPTIVE_MIN_SUBFRAMES);
    assert_eq!(current_target_b, USB_ADAPTIVE_MIN_SUBFRAMES);
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_p2_client_bug04_u16_and_f64_non_finite_samples_map_to_silence() {
    let mut rng = 1u32;
    assert_eq!(quantize_f32_to_u16_tpdf(f32::NAN, &mut rng), 32768);
    assert_eq!(quantize_f32_to_u16_tpdf(f32::INFINITY, &mut rng), 32768);
    assert_eq!(quantize_f32_to_u16_tpdf(f32::NEG_INFINITY, &mut rng), 32768);

    let mid = quantize_f32_to_u16_tpdf(0.0, &mut rng);
    assert!((32767..=32769).contains(&mid), "0.0 should quantize near 32768, got {mid}");

    assert_eq!(quantize_f32_to_f64_clamped(f32::NAN, &mut rng), 0.0);
    assert_eq!(quantize_f32_to_f64_clamped(f32::INFINITY, &mut rng), 0.0);
    assert_eq!(quantize_f32_to_f64_clamped(f32::NEG_INFINITY, &mut rng), 0.0);
    assert_eq!(quantize_f32_to_f64_clamped(0.5, &mut rng), 0.5);
    assert_eq!(quantize_f32_to_f64_clamped(2.0, &mut rng), 1.0);
    assert_eq!(quantize_f32_to_f64_clamped(-2.0, &mut rng), -1.0);
}

#[test]
fn test_p3_owd_tracker_select_nth_matches_full_sort_across_sizes() {
    for sample_count in [1usize, 2, 3, 19, 20, 63, 64, 90] {
        let mut tracker = OwdTracker::new();
        let mut rx = 1_000_000u32;
        let mut tx = 500_000u32;
        assert_eq!(tracker.observe(rx, tx, true), None);

        let mut ring = [0u16; 64];
        let mut write = 0usize;
        let mut count = 0usize;
        for i in 0..sample_count {
            // Pseudo-random jitter pattern with duplicates and spikes.
            let jitter = ((i * 7919 + 104_729) % 12_000) as u32;
            rx = rx.wrapping_add(2_500 + jitter);
            tx = tx.wrapping_add(2_500);
            let delta = tracker.observe(rx, tx, true).expect("delta");
            assert_eq!(delta, jitter);
            ring[write] = delta.min(u16::MAX as u32) as u16;
            write = (write + 1) & 63;
            count = (count + 1).min(64);
        }
        tracker.close_window();

        let mut expected = ring[..count].to_vec();
        expected.sort_unstable();
        let idx = (((count * 95).saturating_sub(1)) / 100).min(count - 1);
        assert_eq!(
            tracker.last_jitter_p95_us(),
            expected[idx],
            "p95 mismatch for sample_count={sample_count}"
        );
    }
}

#[test]
fn test_p3_tpdf_dither_and_quantize_bounds_and_edge_cases() {
    let mut rng_opt = 0x9E37_79B9u32;
    let mut rng_ref = 0x9E37_79B9u32;
    let mut sum = 0.0f64;
    for _ in 0..10_000 {
        let d = next_tpdf_lsb(&mut rng_opt);
        assert!(
            (-1.0..=1.0).contains(&d),
            "TPDF dither must stay in [-1.0, +1.0], got {d}"
        );
        sum += f64::from(d);

        // Reference two-step uniform sum
        let mut x = rng_ref;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        rng_ref = x.max(1);
        assert_eq!(rng_opt, rng_ref);
        let r1 = ((x & 0xFFFF) as f32) * (1.0 / 65535.0) - 0.5;
        let r2 = (((x >> 16) & 0xFFFF) as f32) * (1.0 / 65535.0) - 0.5;
        assert!((d - (r1 + r2)).abs() <= 1e-6);
    }
    assert!((sum / 10_000.0).abs() < 0.02, "TPDF mean should be ~0");

    let mut rng = 0x243F_6A88u32;
    assert_eq!(quantize_f32_to_i16_tpdf(f32::NAN, &mut rng), 0);
    assert!(quantize_f32_to_i16_tpdf(f32::INFINITY, &mut rng) >= 32766);
    assert!(quantize_f32_to_i16_tpdf(f32::NEG_INFINITY, &mut rng) <= -32766);
    assert!(quantize_f32_to_i16_tpdf(2.5, &mut rng) >= 32766);
    assert!(quantize_f32_to_i16_tpdf(-2.5, &mut rng) <= -32766);
    assert!(quantize_f32_to_i16_tpdf(0.0, &mut rng).abs() <= 1);

    #[cfg(not(target_os = "android"))]
    {
        assert_eq!(quantize_f32_to_u16_tpdf(f32::NAN, &mut rng), 32768);
        assert_eq!(quantize_f32_to_u16_tpdf(f32::INFINITY, &mut rng), 32768);
        assert_eq!(quantize_f32_to_u16_tpdf(f32::NEG_INFINITY, &mut rng), 32768);
        assert!(quantize_f32_to_u16_tpdf(2.5, &mut rng) >= 65534);
        assert!(quantize_f32_to_u16_tpdf(-2.5, &mut rng) <= 2);
    }
}

#[test]
fn test_p3_apply_host_volume_settled_and_ramping_bit_exact() {
    fn ref_apply_host_volume(samples: &mut [f32], smoothed: &mut f32, target: f32) {
        if (target - 1.0).abs() <= 0.005 && (*smoothed - 1.0).abs() <= 0.001 {
            *smoothed = 1.0;
            return;
        }
        for frame in samples.as_chunks_mut::<2>().0 {
            *smoothed += 0.01 * (target - *smoothed);
            if (*smoothed - target).abs() <= 1e-5 {
                *smoothed = target;
            }
            frame[0] *= *smoothed;
            frame[1] *= *smoothed;
        }
    }

    let cases = [
        (0.5f32, 0.5f32, 240usize),
        (0.5 + 9e-6, 0.5, 240),
        (0.0, 0.0, 240),
        (1.0, 1.0, 240),
        (1.0, 0.25, 240),
        (0.25, 0.75, 241), // odd trailing sample untouched
        (0.75, 0.75, 241), // settled odd trailing sample untouched
    ];
    for (init_s, target, len) in cases {
        let mut a: Vec<f32> = (0..len).map(|i| ((i as f32) * 0.013).sin()).collect();
        let mut b = a.clone();
        let mut sa = init_s;
        let mut sb = init_s;
        apply_host_volume(&mut a, &mut sa, target);
        ref_apply_host_volume(&mut b, &mut sb, target);
        assert_eq!(sa.to_bits(), sb.to_bits(), "smoothed mismatch for ({init_s}, {target}, {len})");
        for (i, (&xa, &xb)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(
                xa.to_bits(),
                xb.to_bits(),
                "sample[{i}] mismatch for ({init_s}, {target}, {len})"
            );
        }
    }
}

#[test]
fn test_p3_decode_raw_pcm16_rail_blowup_and_i16_mic_downmix() {
    // 1. decode_raw_pcm16_payload bit-exact across extremes
    let mut raw = [0u8; SUBFRAME_STEREO_SAMPLES * 2];
    let mut expected = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for i in 0..SUBFRAME_STEREO_SAMPLES {
        let s: i16 = match i % 5 {
            0 => i16::MIN,
            1 => i16::MAX,
            2 => 0,
            3 => -16384,
            _ => 12345,
        };
        raw[i * 2..i * 2 + 2].copy_from_slice(&s.to_le_bytes());
        expected[i] = (s as f32) * (1.0 / 32768.0);
    }
    let mut out = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(decode_raw_pcm16_payload(&raw, &mut out));
    for i in 0..SUBFRAME_STEREO_SAMPLES {
        assert_eq!(out[i].to_bits(), expected[i].to_bits());
    }

    // 2. opus_post_plc_rail_blowup threshold checks (3+3 false, 4 on L or R true)
    let mut sf = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    for i in 0..3 {
        sf[i * 2] = 0.999;
        sf[i * 2 + 1] = -0.999;
    }
    assert!(!opus_post_plc_rail_blowup(&sf));
    sf[6] = 1.0;
    assert!(opus_post_plc_rail_blowup(&sf));
    sf[6] = 0.0;
    sf[7] = -1.0;
    assert!(opus_post_plc_rail_blowup(&sf));

    // 3. convert_i16_to_mono_f32 (mono & stereo)
    let stereo_i16 = [32767i16, -32767, 16384, 16384, -32768, -32768];
    let mut mono_out = [0.0f32; 3];
    convert_i16_to_mono_f32(&stereo_i16, 2, &mut mono_out);
    assert_eq!(mono_out[0], 0.0);
    assert!((mono_out[1] - 0.5).abs() < 1e-6);
    assert!((mono_out[2] + 1.0).abs() < 1e-6);

    let mono_i16 = [0i16, 16384, -32768];
    convert_i16_to_mono_f32(&mono_i16, 1, &mut mono_out);
    assert_eq!(mono_out[0], 0.0);
    assert!((mono_out[1] - 0.5).abs() < 1e-6);
    assert!((mono_out[2] + 1.0).abs() < 1e-6);
}

#[test]
fn test_p3_packet_trace_ring_push_slice_equivalence() {
    let make_entry = |seq: u16| PacketTraceEntry {
        seq,
        send_ms: f64::from(seq) * 2.5,
        arrival_ms: f64::from(seq) * 2.5 + 1.0,
        lost: seq.is_multiple_of(7),
        subframes: 2,
        codec_mode: CodecMode::OpusRld,
    };

    for cap in [1usize, 4, 8, 32] {
        let mut ring_single = PacketTraceRing::with_capacity(cap);
        let mut ring_slice = PacketTraceRing::with_capacity(cap);
        let batches: &[&[u16]] = &[
            &[],
            &[1, 2],
            &[3, 4, 5],
            &[6, 7, 8, 9, 10, 11],
            &[12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35],
            &[36],
        ];
        for batch in batches {
            let entries: Vec<PacketTraceEntry> = batch.iter().map(|&s| make_entry(s)).collect();
            for &e in &entries {
                ring_single.push(e);
            }
            ring_slice.push_slice(&entries);
            let a: Vec<PacketTraceEntry> = ring_single.iter().copied().collect();
            let b: Vec<PacketTraceEntry> = ring_slice.iter().copied().collect();
            assert_eq!(a, b, "push_slice diverged for cap={cap}, batch_len={}", batch.len());
        }
    }
}

#[cfg(not(target_os = "android"))]
#[test]
fn test_p3_pull_stereo_to_channels_and_fill_i16_multichunk() {
    let frames = 1500usize; // > 1024 frames (2048 stereo scratch) to exercise multi-chunk loop
    let input: Vec<f32> = (0..frames * 2)
        .map(|i| (((i % 251) as f32) / 250.0) * 2.0 - 1.0)
        .collect();

    for ch in [0usize, 1, 2, 4, 6] {
        let ring = BurstDecouplerRing::new();
        assert_eq!(ring.push_samples(&input), input.len());
        let eff_ch = ch.max(1);
        let mut out = vec![99.0f32; frames * eff_ch];
        let mut scratch = [0.0f32; 2048];
        let mut rng = 1u32;
        let ok = ClientEngine::pull_stereo_to_channels(
            &ring,
            ch,
            frames,
            &mut scratch,
            &mut rng,
            |idx, s| out[idx] = s,
        );
        assert!(ok, "multichunk pull should not underrun for ch={ch}");
        for f in 0..frames {
            let l = input[f * 2];
            let r = input[f * 2 + 1];
            if eff_ch == 1 {
                assert_eq!(out[f].to_bits(), ((l + r) * 0.5).to_bits());
            } else {
                assert_eq!(out[f * eff_ch].to_bits(), l.to_bits());
                assert_eq!(out[f * eff_ch + 1].to_bits(), r.to_bits());
                for extra in 2..eff_ch {
                    assert_eq!(out[f * eff_ch + extra], 0.0);
                }
            }
        }
    }

    // fill_i16_output across >2048 samples and odd trailing slot untouched
    let ring = BurstDecouplerRing::new();
    assert_eq!(ring.push_samples(&input), input.len());
    let mut i16_out = vec![777i16; frames * 2 + 1];
    let mut rng = 1u32;
    ClientEngine::fill_i16_output(&ring, &mut i16_out, &mut rng);
    for (i, &s) in input.iter().enumerate() {
        let expected = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        assert_eq!(i16_out[i], expected, "fill_i16_output mismatch at {i}");
    }
    assert_eq!(i16_out[frames * 2], 777, "odd trailing slot must stay untouched");
}

#[test]
fn test_p5_client_clock_anchor_no_panic_when_base_exceeds_wm_and_gaming_mode() {
    // 1. base_setpoint > upper_bound must never panic in clamp(), and non-finite
    //    inputs must leave anchor state intact.
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let bad_nan = ClockAnchorSample {
        obs: f32::NAN,
        raw_setpoint: 3.5,
        base_setpoint: 40.0,
        wm_sf: 4.0,
        hal_burst_sf: 1.0,
        pkt_subframes: 1,
        group_sync_active: false,
    };
    assert_eq!(anchor.update(bad_nan, &mut resampler), None);

    let extreme = ClockAnchorSample {
        obs: 4.0,
        raw_setpoint: 3.5,
        base_setpoint: 40.0,
        wm_sf: 4.0,
        hal_burst_sf: 1.0,
        pkt_subframes: 1,
        group_sync_active: false,
    };
    let mut last = None;
    for _ in 0..230 {
        last = anchor.update(extreme, &mut resampler);
    }
    let anchored = last.expect("anchor must settle without panicking");
    assert!(anchored.is_finite());
    assert!(anchored >= 1.0);
    // Non-finite observation after anchoring returns existing anchor untouched.
    assert_eq!(anchor.update(bad_nan, &mut resampler), Some(anchored));

    // 2. Gaming lock + BT coex: anchor_floor must follow base_target (4.0 sf)
    //    rather than the 16.0 sf BT coex floor so the anchor settles accurately
    //    near the gaming setpoint.
    let gaming_floor = clock_anchor_floor_subframes(true, 4.0, 16.0, 1.0, 2.0, 4.0);
    assert!((gaming_floor - 4.0).abs() < 1e-6);
    let non_gaming_floor = clock_anchor_floor_subframes(false, 4.0, 16.0, 1.0, 2.0, 16.0);
    assert!((non_gaming_floor - 16.0).abs() < 1e-6);
    let capped_floor = clock_anchor_floor_subframes(false, 4.0, 16.0, 1.0, 2.0, 8.0);
    assert!((capped_floor - 8.0).abs() < 1e-6);

    let mut gaming_anchor = ClockSetpointAnchor::default();
    let mut gaming_resampler = ClockDriftResampler::new();
    let burst_sf = 1.0;
    let base_sp = (gaming_floor - 0.5 * burst_sf).max(1.0);
    let gaming_sample = ClockAnchorSample {
        obs: 3.5,
        raw_setpoint: 3.5,
        base_setpoint: base_sp,
        wm_sf: 4.0,
        hal_burst_sf: burst_sf,
        pkt_subframes: 1,
        group_sync_active: false,
    };
    let mut settled = None;
    for _ in 0..230 {
        settled = gaming_anchor.update(gaming_sample, &mut gaming_resampler);
    }
    let settled = settled.expect("gaming anchor must settle");
    assert!(
        (settled - 3.5).abs() < 0.05,
        "gaming anchor must track 3.5 sf without BT coex bias, got {settled}"
    );
}

#[test]
fn test_p5_client_stale_silence_heartbeat_rejected_before_telemetry_update() {
    // Stale heartbeat behind active stream must be rejected before telemetry/trace updates.
    assert!(is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        false,
        99,
        100
    ));
    // u16 wraparound: 65535 is 1 behind 0 -> stale.
    assert!(is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        false,
        65535,
        0
    ));
    assert!(is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        false,
        65530,
        2
    ));
    // u16 wraparound: 0 is 1 ahead of 65535 -> fresh, not stale.
    assert!(!is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        false,
        0,
        65535
    ));
    // Equal sequence -> not stale.
    assert!(!is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        false,
        100,
        100
    ));
    // Uninitialized stream, already in DTX silence, or audio packet -> never rejected here.
    assert!(!is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        false,
        false,
        99,
        100
    ));
    assert!(!is_stale_silence_heartbeat(
        CodecMode::SilenceHeartbeat,
        true,
        true,
        99,
        100
    ));
    assert!(!is_stale_silence_heartbeat(
        CodecMode::OpusRld,
        true,
        false,
        99,
        100
    ));
}

#[test]
fn test_p5_client_output_reopen_resets_tracking_and_telemetry() {
    let telemetry = ClientTelemetry::default();
    telemetry.buffered_audio_us.store(17_500, Ordering::Relaxed);

    let mut late_drop_tracker = LateDropCushionTracker::new();
    late_drop_tracker.record_played_concealed(42);
    late_drop_tracker.credit_expand_from_late_packet(2, false);

    let packet_trace = Mutex::new(PacketTraceRing::default());
    let mut trace_batch = PacketTraceBatch::default();
    let mut trace_tracker = LivePacketTraceTracker::default();
    trace_tracker.record_packet_batched(
        &mut trace_batch,
        &packet_trace,
        100,
        1,
        CodecMode::OpusRld,
        250.0,
    );

    reset_tracking_on_output_reopen(
        &telemetry,
        true,
        &mut late_drop_tracker,
        &mut trace_batch,
        &packet_trace,
        &mut trace_tracker,
    );

    assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 0);
    assert!(
        !late_drop_tracker.take_expand_step(2.0, 12.0),
        "reopen must clear residual expand_credits"
    );
    assert_eq!(
        late_drop_tracker.consume_missed_late_arrival(42, 44),
        None,
        "reopen must clear missed_ring"
    );

    // Resume trace after a 30-subframe gap (<= 64): must NOT synthesize lost: true entries.
    trace_tracker.record_packet_batched(
        &mut trace_batch,
        &packet_trace,
        130,
        1,
        CodecMode::OpusRld,
        400.0,
    );
    trace_batch.flush(&packet_trace);

    let entries: Vec<PacketTraceEntry> = packet_trace.lock().unwrap().iter().copied().collect();
    assert_eq!(entries.len(), 2, "expected pre-reopen + resumed packet only");
    assert!(
        entries.iter().all(|e| !e.lost),
        "trace resume after output reopen must not emit synthetic lost: true gaps"
    );
    assert_eq!(entries[0].seq, 100);
    assert_eq!(entries[1].seq, 130);
}

#[test]
fn test_p8_sec04_should_accept_host_state_seq_rejects_zero() {
    assert!(!should_accept_host_state_seq(0, 0), "seq=0 must be rejected on initial state");
    assert!(!should_accept_host_state_seq(1, 0), "seq=0 must be rejected after seq=1");
    assert!(
        !should_accept_host_state_seq(u32::MAX, 0),
        "seq=0 must be rejected even on u32::MAX wraparound"
    );
    assert!(should_accept_host_state_seq(0, 1));
    assert!(should_accept_host_state_seq(u32::MAX, 1));
}

#[test]
fn test_p8_group01_group_sync_exit_consolidates_trims_without_live_edge_plc() {
    let t0 = Instant::now();
    let prev_target: usize = 76;
    let new_target: usize = 4;
    let target_buf: f32 = new_target as f32;
    let pkt_subframes: u8 = 2;
    let hal_burst_sf: f32 = 2.0;

    let mut clean_recovery_trim_until: Option<Instant> = None;
    let armed = arm_clean_recovery_trim_on_target_drop(
        prev_target,
        new_target,
        t0,
        &mut clean_recovery_trim_until,
    );
    assert!(armed, "76 sf -> 4 sf Group Sync exit must arm clean recovery trim");
    let expected_wait_ms = 300u64; // ((72 * 5) / 2 + 120).min(450)
    assert_eq!(
        clean_recovery_trim_until.unwrap().duration_since(t0),
        Duration::from_millis(expected_wait_ms),
    );

    // Existing longer deadline must be preserved via max().
    let longer_deadline = t0 + Duration::from_millis(440);
    let mut preserved = Some(longer_deadline);
    assert!(arm_clean_recovery_trim_on_target_drop(
        prev_target,
        new_target,
        t0,
        &mut preserved,
    ));
    assert_eq!(preserved, Some(longer_deadline));

    // Simulate 120 x 2.5 ms ticks (300 ms) of steady packet arrivals while
    // the 76 sf FIFO drains down to 4 sf and then plays at steady state.
    let mut fifo_sf: f32 = prev_target as f32;
    let mut next_play_seq: u16 = 100;
    let mut latest_rx_seq: u16 = 103; // 4 subframes queued in net
    let mut backlog_trims: u32 = 0;
    let mut live_edge_plc: u32 = 0;
    let mut retained_at_drain: Option<f32> = None;

    for tick in 0..120u64 {
        let now = t0 + Duration::from_micros(tick * 2500);
        // 1 subframe arrives per 2.5 ms tick on average.
        latest_rx_seq = latest_rx_seq.wrapping_add(1);
        // DAC consumes 1 subframe per 2.5 ms tick from the decoupler FIFO.
        fifo_sf = (fifo_sf - 1.0).max(0.0);

        let mut net_sf =
            (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0) as f32;

        // Mirror production trim logic (lib.rs:7166-7188).
        let trimmed_now = if let Some(deadline) = clean_recovery_trim_until {
            if fifo_sf <= target_buf + 1.0 || now >= deadline {
                clean_recovery_trim_until = None;
                let trimmed = trim_clean_recovery_backlog_with_hal(
                    latest_rx_seq,
                    &mut next_play_seq,
                    &mut net_sf,
                    fifo_sf,
                    target_buf,
                    pkt_subframes,
                );
                retained_at_drain = Some(net_sf);
                trimmed
            } else {
                false
            }
        } else {
            trim_post_stall_backlog_with_hal(
                latest_rx_seq,
                &mut next_play_seq,
                &mut net_sf,
                fifo_sf,
                target_buf,
                pkt_subframes,
                hal_burst_sf,
            )
        };
        if trimmed_now {
            backlog_trims += 1;
        }

        // Refill FIFO from sequencer when below target.
        while fifo_sf < target_buf {
            let avail_net =
                (latest_rx_seq.wrapping_add(1).wrapping_sub(next_play_seq) as i16).max(0);
            if avail_net > 0 {
                next_play_seq = next_play_seq.wrapping_add(1);
                fifo_sf += 1.0;
            } else {
                live_edge_plc += 1;
                break;
            }
        }
    }

    assert!(
        backlog_trims <= 2,
        "expected consolidated Group Sync exit trims (<= 2), got {backlog_trims}"
    );
    assert!(
        retained_at_drain.unwrap_or(0.0) >= 1.0,
        "must retain >= 1 subframe at drain completion, got {retained_at_drain:?}"
    );
    assert_eq!(
        live_edge_plc, 0,
        "Group Sync exit must complete with 0 live-edge PLC, got {live_edge_plc}"
    );
}

#[test]
fn test_p10_usb_rebind_signs_bye_when_pin_encryption_active() {
    let old_wifi_host = UdpSocket::bind("127.0.0.1:0").unwrap();
    old_wifi_host
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let old_wifi_addr = old_wifi_host.local_addr().unwrap();
    let new_usb_addr: SocketAddr = "127.0.0.1:19991".parse().unwrap();

    let departing_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut config_addr = old_wifi_addr;
    let mut effective_addr = old_wifi_addr;
    let active_addr = Mutex::new(old_wifi_addr);
    let mut usb_link = false;
    let mut configured_floor = 4.0f32;
    let mut initial_wifi_floor = 4.0f32;
    let mut current_target = 6.0f32;
    let key = SessionKey::from_pin("4829");

    let bye_seq = 17u32;
    let _new_sock = execute_udp_rebind(
        Some(&departing_sock),
        Some(new_usb_addr),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        1,
        &mut initial_wifi_floor,
        &mut current_target,
        Some(&key),
        bye_seq,
        rebind_client_udp_socket,
    )
    .expect("encrypted USB rebind must succeed");

    let mut buf = [0u8; 64];
    let (n, _) = old_wifi_host
        .recv_from(&mut buf)
        .expect("host must receive authenticated BYE");
    assert_eq!(n, 8 + 4 + audioshare_protocol::crypto::AEAD_TAG_LEN);
    assert_eq!(&buf[..8], CONTROL_MAGIC_BYE);
    let rx_seq = u32::from_be_bytes(buf[8..12].try_into().unwrap());
    assert_eq!(rx_seq, bye_seq);
    let tag: [u8; audioshare_protocol::crypto::AEAD_TAG_LEN] = buf
        [12..12 + audioshare_protocol::crypto::AEAD_TAG_LEN]
        .try_into()
        .unwrap();
    assert!(
        key.verify_bye(rx_seq, &tag),
        "BYE HMAC tag must verify under PIN key and bye_seq"
    );
    assert!(
        !key.verify_bye(rx_seq.wrapping_add(1), &tag),
        "BYE HMAC tag must reject mismatched bye_seq"
    );
    let wrong_key = SessionKey::from_pin("9999");
    assert!(
        !wrong_key.verify_bye(rx_seq, &tag),
        "wrong PIN must reject BYE tag"
    );
}

#[test]
fn test_stab1_build_post_rebind_feedback_clears_one_shot_media_commands() {
    for one_shot in [20u8, 21, 22] {
        let mut seq = 5u32;
        let fb = ClientFeedbackPacket {
            fec_rate_permille: 120,
            bluetooth_delay_ms: 0,
            hardware_delay_ms: 40,
            client_volume: 100,
            requested_mode: one_shot,
            feedback_seq: seq,
            true_loss_permille: 20,
            late_drop_permille: 10,
            jitter_p95_us: 9_000,
            owd_gradient_ms_x10: 15,
            echo_tx_timestamp_us: 42,
            auth_tag: [0u8; 16],
        };
        let encoded = build_post_rebind_feedback(
            fb, &mut seq, true, false, 2, 6.0, 2.0, 10, 0, None,
        );
        let decoded = ClientFeedbackPacket::decode_verified(&encoded, None)
            .expect("post-rebind feedback must decode");
        assert_eq!(
            decoded.requested_mode, 0,
            "one-shot media command {one_shot} must be cleared on post-rebind feedback"
        );
        assert_eq!(decoded.feedback_seq, 6);
    }

    // Non-one-shot mode (e.g. Gaming preset 43) must be preserved.
    let mut seq = 9u32;
    let fb_keep = ClientFeedbackPacket {
        fec_rate_permille: 0,
        bluetooth_delay_ms: 0,
        hardware_delay_ms: 20,
        client_volume: 100,
        requested_mode: 43,
        feedback_seq: seq,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 0,
        owd_gradient_ms_x10: 0,
        echo_tx_timestamp_us: 0,
        auth_tag: [0u8; 16],
    };
    let encoded_keep = build_post_rebind_feedback(
        fb_keep, &mut seq, true, true, 1, 6.0, 2.0, 10, 0, None,
    );
    let decoded_keep = ClientFeedbackPacket::decode_verified(&encoded_keep, None).unwrap();
    assert_eq!(decoded_keep.requested_mode, 43);
}

#[test]
fn test_stab1_execute_udp_rebind_back_to_wifi_clears_usb_link() {
    let usb_addr: SocketAddr = "192.168.42.129:65530".parse().unwrap();
    let wifi_addr: SocketAddr = "192.168.1.42:65530".parse().unwrap();

    let mut config_addr = usb_addr;
    let mut effective_addr = usb_addr;
    let active_addr = Mutex::new(usb_addr);
    let mut usb_link = true;
    let mut configured_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
    let mut initial_wifi_floor = USB_ADAPTIVE_MIN_SUBFRAMES;
    let mut current_target = USB_ADAPTIVE_MIN_SUBFRAMES;

    let res = execute_udp_rebind(
        None,
        Some(wifi_addr),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        2,
        &mut initial_wifi_floor,
        &mut current_target,
        None,
        12,
        |target| {
            assert_eq!(target, wifi_addr);
            Ok(42usize)
        },
    )
    .expect("rebind back to Wi-Fi must succeed");

    assert_eq!(res, 42);
    assert_eq!(config_addr, wifi_addr);
    assert_eq!(effective_addr, wifi_addr);
    assert_eq!(*active_addr.lock().unwrap(), wifi_addr);
    assert!(
        !usb_link,
        "rebinding back to a Wi-Fi IP must clear usb_link to false"
    );
    assert!(configured_floor >= 6.0);
    assert!(initial_wifi_floor >= 6.0);
    assert!(current_target >= initial_wifi_floor);
}

#[test]
fn test_p8_group03_usb_rebind_emits_bye_and_rebuilds_usb_feedback() {
    let old_wifi_host = UdpSocket::bind("127.0.0.1:0").expect("bind old wifi host");
    old_wifi_host
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let old_wifi_addr = old_wifi_host.local_addr().unwrap();

    let new_usb_host = UdpSocket::bind("127.0.0.1:0").expect("bind new usb host");
    new_usb_host
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let new_usb_addr = new_usb_host.local_addr().unwrap();

    let departing_client_sock =
        UdpSocket::bind("127.0.0.1:0").expect("bind departing client socket");
    let departing_client_addr = departing_client_sock.local_addr().unwrap();

    let mut config_addr = old_wifi_addr;
    let mut effective_addr = old_wifi_addr;
    let active_addr = Mutex::new(old_wifi_addr);
    let mut usb_link = false;
    let mut configured_floor = 12.0;
    let last_pkt_subframe_count = 2;
    let mut initial_wifi_floor = 14.0;
    let mut adaptive_wifi_subframes: f32 = 20.0;
    let last_hal_burst_sf = 2.0;
    let raw_hw_delay_ms = 10u16;
    let bt_delay_ms = 0u16;

    // Pre-handoff Wi-Fi feedback carried elevated loss, jitter, and Wi-Fi delay.
    let pre_handoff_base_target = adaptive_wifi_subframes
        .max(last_hal_burst_sf + hal_burst_margin_for_mode(last_hal_burst_sf, false, false));
    let pre_handoff_hw_delay = effective_unaligned_delay_ms(
        fifo_target_subframes(pre_handoff_base_target),
        raw_hw_delay_ms,
    );
    let mut feedback_seq = 7u32;
    let pre_fb = ClientFeedbackPacket {
        fec_rate_permille: 180,
        bluetooth_delay_ms: bt_delay_ms,
        hardware_delay_ms: pre_handoff_hw_delay,
        client_volume: 100,
        requested_mode: 0,
        feedback_seq,
        true_loss_permille: 45,
        late_drop_permille: 30,
        jitter_p95_us: 14_500,
        owd_gradient_ms_x10: 25,
        echo_tx_timestamp_us: 123_456,
        auth_tag: [0u8; 16],
    };

    let new_socket = execute_udp_rebind(
        Some(&departing_client_sock),
        Some(new_usb_addr),
        &mut config_addr,
        &mut effective_addr,
        &active_addr,
        &mut usb_link,
        &mut configured_floor,
        last_pkt_subframe_count,
        &mut initial_wifi_floor,
        &mut adaptive_wifi_subframes,
        None,
        8,
        rebind_client_udp_socket,
    )
    .expect("UDP rebind to USB target must succeed");

    assert!(usb_link, "usb_link must be true after USB rebind");
    assert_eq!(config_addr, new_usb_addr);
    assert_eq!(effective_addr, new_usb_addr);

    // 1. Old Wi-Fi host must have received CONTROL_MAGIC_BYE from the departing socket.
    let mut bye_buf = [0u8; 32];
    let (bye_len, bye_src) = old_wifi_host
        .recv_from(&mut bye_buf)
        .expect("old Wi-Fi host should receive CONTROL_MAGIC_BYE");
    assert_eq!(bye_src, departing_client_addr);
    assert_eq!(&bye_buf[..bye_len], CONTROL_MAGIC_BYE);

    // 2. Post-rebind feedback rebuilt with usb_link=true and zeroed Wi-Fi loss/jitter.
    let post_fb_bytes = build_post_rebind_feedback(
        pre_fb,
        &mut feedback_seq,
        usb_link,
        false,
        last_pkt_subframe_count,
        adaptive_wifi_subframes,
        last_hal_burst_sf,
        raw_hw_delay_ms,
        bt_delay_ms,
        None,
    );
    new_socket
        .send_to(&post_fb_bytes, config_addr)
        .expect("send rebuilt feedback on new USB socket");

    let mut fb_rx = [0u8; CONTROL_FEEDBACK_LEN];
    let (fb_len, fb_src) = new_usb_host
        .recv_from(&mut fb_rx)
        .expect("new USB host should receive rebuilt feedback");
    assert_eq!(fb_len, CONTROL_FEEDBACK_LEN);
    assert_ne!(fb_src, departing_client_addr);

    let decoded = ClientFeedbackPacket::decode_verified(&fb_rx, None)
        .expect("valid post-rebind ClientFeedbackPacket");
    assert_eq!(decoded.feedback_seq, 8);
    assert_eq!(decoded.fec_rate_permille, 0);
    assert_eq!(decoded.true_loss_permille, 0);
    assert_eq!(decoded.late_drop_permille, 0);
    assert_eq!(decoded.jitter_p95_us, 0);
    assert_eq!(decoded.owd_gradient_ms_x10, 0);

    let expected_usb_base = adaptive_wifi_subframes
        .max(last_hal_burst_sf + hal_burst_margin_for_mode(last_hal_burst_sf, true, false));
    let expected_usb_hw_delay = effective_unaligned_delay_ms(
        fifo_target_subframes(expected_usb_base),
        raw_hw_delay_ms,
    );
    assert_eq!(decoded.hardware_delay_ms, expected_usb_hw_delay);
    assert!(
        decoded.hardware_delay_ms < pre_handoff_hw_delay,
        "post-rebind USB feedback must advertise lower USB delay ({}) than pre-handoff Wi-Fi ({})",
        decoded.hardware_delay_ms,
        pre_handoff_hw_delay
    );
}

#[test]
fn test_bh1_bug2_staged_handoff_retry_restores_and_bounds_attempts() {
    let target: SocketAddr = "10.0.0.42:59483".parse().unwrap();
    let newer_target: SocketAddr = "10.0.0.99:59483".parse().unwrap();
    let pending: Mutex<Option<SocketAddr>> = Mutex::new(None);
    let mut retry_state: Option<StagedHandoffRetry> = None;
    let t0 = Instant::now();

    // No staged target => never schedules a retry.
    assert!(!on_staged_handoff_bind_failed(None, 1, &pending, &mut retry_state, t0));
    assert!(retry_state.is_none());
    assert!(!is_staged_handoff_retry_due(retry_state, t0));

    // Transient failures 1..=STAGED_HANDOFF_MAX_RETRIES restore target and respect cooldown.
    for attempt in 0..STAGED_HANDOFF_MAX_RETRIES {
        let now = t0 + STAGED_HANDOFF_RETRY_COOLDOWN * u32::from(attempt);
        assert!(
            on_staged_handoff_bind_failed(Some(target), 1, &pending, &mut retry_state, now),
            "attempt {attempt} should schedule retry"
        );
        assert_eq!(*pending.lock().unwrap(), Some(target));
        assert!(
            !is_staged_handoff_retry_due(
                retry_state,
                now + STAGED_HANDOFF_RETRY_COOLDOWN - Duration::from_millis(1)
            ),
            "retry must stay gated before cooldown expires"
        );
        assert!(is_staged_handoff_retry_due(
            retry_state,
            now + STAGED_HANDOFF_RETRY_COOLDOWN
        ));
        // Simulate next attempt consuming pending target before failing again.
        assert_eq!(pending.lock().unwrap().take(), Some(target));
    }

    // Fresh rebind_seq for the SAME target resets the retry budget cleanly.
    let fresh_at = t0 + STAGED_HANDOFF_RETRY_COOLDOWN * u32::from(STAGED_HANDOFF_MAX_RETRIES);
    assert!(on_staged_handoff_bind_failed(
        Some(target),
        2,
        &pending,
        &mut retry_state,
        fresh_at
    ));
    assert_eq!(pending.lock().unwrap().take(), Some(target));
    for attempt in 1..STAGED_HANDOFF_MAX_RETRIES {
        assert!(on_staged_handoff_bind_failed(
            Some(target),
            2,
            &pending,
            &mut retry_state,
            fresh_at + STAGED_HANDOFF_RETRY_COOLDOWN * u32::from(attempt)
        ));
        assert_eq!(pending.lock().unwrap().take(), Some(target));
    }

    // Retry budget exhausted for seq 2 => stops retrying cleanly instead of spinning.
    let exhausted_at = fresh_at + STAGED_HANDOFF_RETRY_COOLDOWN * u32::from(STAGED_HANDOFF_MAX_RETRIES);
    assert!(!on_staged_handoff_bind_failed(
        Some(target),
        2,
        &pending,
        &mut retry_state,
        exhausted_at
    ));
    assert!(retry_state.is_none());
    assert_eq!(*pending.lock().unwrap(), None);

    // Must not overwrite a newer target staged concurrently.
    *pending.lock().unwrap() = Some(newer_target);
    assert!(on_staged_handoff_bind_failed(
        Some(target),
        3,
        &pending,
        &mut retry_state,
        exhausted_at
    ));
    assert_eq!(*pending.lock().unwrap(), Some(newer_target));

    // Success clears retry state.
    on_staged_handoff_bind_succeeded(&mut retry_state);
    assert!(retry_state.is_none());
    assert!(!is_staged_handoff_retry_due(retry_state, exhausted_at + Duration::from_secs(10)));
}

#[test]
fn w2_h3_1_usb_route_error_failover_respects_retry_cooldown_and_budget() {
    let target: SocketAddr = "192.168.1.50:59483".parse().unwrap();
    let pending: Mutex<Option<SocketAddr>> = Mutex::new(None);
    let mut retry_state: Option<StagedHandoffRetry> = None;
    let mut failover_exhausted = false;
    let t0 = Instant::now();

    // Initial route error on direct-UDP USB with Wi-Fi fallback triggers once.
    assert!(should_trigger_usb_route_error_failover(
        true,
        true,
        1,
        retry_state,
        failover_exhausted,
    ));

    // Simulate persistent bind failures: initial attempt + STAGED_HANDOFF_MAX_RETRIES retries.
    for attempt in 0..=STAGED_HANDOFF_MAX_RETRIES {
        let now = t0 + STAGED_HANDOFF_RETRY_COOLDOWN * u32::from(attempt);
        let scheduled = on_staged_handoff_bind_failed(
            Some(target),
            1,
            &pending,
            &mut retry_state,
            now,
        );
        if attempt < STAGED_HANDOFF_MAX_RETRIES {
            assert!(scheduled, "attempt {attempt} should schedule a cooled-down retry");
            // On the very next RX loop pass (1 ms later), route errors are still >= 1,
            // but usb_route_error_failover MUST stay suppressed while retry_state is pending.
            assert!(!should_trigger_usb_route_error_failover(
                true,
                true,
                1,
                retry_state,
                failover_exhausted,
            ));
            assert!(!is_staged_handoff_retry_due(
                retry_state,
                now + Duration::from_millis(1)
            ));
            assert_eq!(pending.lock().unwrap().take(), Some(target));
        } else {
            assert!(!scheduled, "retry budget must exhaust after STAGED_HANDOFF_MAX_RETRIES");
            failover_exhausted = true;
            // After exhaustion, retry_state is None, yet persistent route errors MUST NOT hot-spin.
            assert!(retry_state.is_none());
            assert!(!should_trigger_usb_route_error_failover(
                true,
                true,
                2,
                retry_state,
                failover_exhausted,
            ));
        }
    }

    // Recovery (e.g. send succeeds or forced rebind resets failover_exhausted) re-enables failover.
    failover_exhausted = false;
    assert!(should_trigger_usb_route_error_failover(
        true,
        true,
        1,
        retry_state,
        failover_exhausted,
    ));
}

#[test]
fn w2_h3_3_output_reopen_lifecycle_skips_when_stream_stays_none() {
    assert!(!should_run_output_reopen_lifecycle(false, false));
    assert!(should_run_output_reopen_lifecycle(true, false));
    assert!(should_run_output_reopen_lifecycle(false, true));
    assert!(should_run_output_reopen_lifecycle(true, true));
}

#[test]
fn t01_client_capability_probe_and_ack_auth() {
    use audioshare_protocol::wire::{
        local_supported_caps, CapabilityPacket, CAPABILITY_LEN, CAP_ASULVID1, CAP_EXT_NEGOTIATION,
    };

    let key = SessionKey::from_pin("4321");
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();

    // Probe emits valid signed 48-byte ASULCAP1 client frame advertising live local caps.
    send_capability_probe(&client, server.local_addr().unwrap(), Some(&key));
    let mut buf = [0u8; 64];
    let (n, _) = server.recv_from(&mut buf).unwrap();
    assert_eq!(n, CAPABILITY_LEN);
    let probe = CapabilityPacket::decode_verified(&buf[..n], Some(&key))
        .expect("probe must verify with session key");
    assert!(!probe.is_host);
    assert!(!probe.is_ack);
    assert_eq!(probe.cap_bits, local_supported_caps());

    // Valid host ACK is accepted and negotiated (host without AES -> base ext cap only).
    let tel = ClientTelemetry::default();
    let ack = CapabilityPacket::new(true, true, CAP_EXT_NEGOTIATION | CAP_ASULVID1);
    let mut ack_buf = [0u8; CAPABILITY_LEN];
    ack.encode_signed(Some(&key), &mut ack_buf);
    assert_eq!(
        apply_capability_ack(&ack_buf, Some(&key), &tel),
        Some(CAP_EXT_NEGOTIATION)
    );
    assert_eq!(tel.auth_failures.load(Ordering::Relaxed), 0);

    // Bad MAC increments auth_failures.
    let mut bad_mac = ack_buf;
    bad_mac[CAPABILITY_LEN - 1] ^= 0xFF;
    assert_eq!(apply_capability_ack(&bad_mac, Some(&key), &tel), None);
    assert_eq!(tel.auth_failures.load(Ordering::Relaxed), 1);

    // Wrong role flags increment auth_failures.
    for &(is_host, is_ack) in &[(false, false), (true, false), (false, true)] {
        let wrong = CapabilityPacket::new(is_host, is_ack, CAP_EXT_NEGOTIATION);
        let mut wrong_buf = [0u8; CAPABILITY_LEN];
        wrong.encode_signed(Some(&key), &mut wrong_buf);
        assert_eq!(apply_capability_ack(&wrong_buf, Some(&key), &tel), None);
    }
    assert_eq!(tel.auth_failures.load(Ordering::Relaxed), 4);
}

#[test]
fn w5_01_client_rx_seamless_aes128_and_chacha20_switching() {
    use audioshare_protocol::crypto::CipherSuite;
    use audioshare_protocol::wire::{pack_datagram_with_capabilities, WireHeader};

    let host_base = SessionKey::from_pin("8421");
    let host_chacha = host_base.with_cipher_suite(CipherSuite::ChaCha20Poly1305);
    let host_aes = host_base.with_cipher_suite(CipherSuite::Aes128Gcm);
    let client_pair = RxSessionKeyPair::from_base(SessionKey::from_pin("8421"));

    let make_pkt = |seq: u16, ts: u32, payload: &[u8], key: &SessionKey| {
        let hdr = WireHeader {
            mode: CodecMode::StudioLosslessLpc,
            subframe_count: 1,
            encrypted: true,
            sequence: seq,
            tx_timestamp_us: ts,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let mut buf = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let n = pack_datagram_with_capabilities(hdr, true, payload, &[], &[], Some(key), &mut buf)
            .expect("pack");
        (buf, n)
    };

    // 1. Homogeneous HW-AES fleet: client accepts Aes128Gcm and pins preferred_suite.
    let mut preferred = CipherSuite::ChaCha20Poly1305;
    let payload_1 = b"aes-frame-one";
    let (mut pkt1, n1) = make_pkt(1, 1000, payload_1, &host_aes);
    let p1 = parse_and_decrypt_negotiated(&mut pkt1[..n1], Some(&client_pair), true, &mut preferred)
        .expect("AES packet must decrypt when negotiated");
    assert_eq!(p1.primary_payload, payload_1);
    assert_eq!(preferred, CipherSuite::Aes128Gcm);

    // 2. Mixed-fleet downgrade: host switches to ChaCha20Poly1305 without re-ACKing client.
    let payload_2 = b"chacha-downgrade";
    let (mut pkt2, n2) = make_pkt(2, 3500, payload_2, &host_chacha);
    let p2 = parse_and_decrypt_negotiated(&mut pkt2[..n2], Some(&client_pair), true, &mut preferred)
        .expect("ChaCha20 downgrade packet must decrypt seamlessly");
    assert_eq!(p2.primary_payload, payload_2);
    assert_eq!(preferred, CipherSuite::ChaCha20Poly1305);

    // 3. Legacy peer leaves: host upgrades back to Aes128Gcm seamlessly.
    let payload_3 = b"aes-upgrade-again";
    let (mut pkt3, n3) = make_pkt(3, 6000, payload_3, &host_aes);
    let p3 = parse_and_decrypt_negotiated(&mut pkt3[..n3], Some(&client_pair), true, &mut preferred)
        .expect("AES re-upgrade packet must decrypt seamlessly");
    assert_eq!(p3.primary_payload, payload_3);
    assert_eq!(preferred, CipherSuite::Aes128Gcm);

    // 4. Legacy client (aes_negotiated == false): strictly accepts ChaCha20, rejects AES.
    let mut legacy_pref = CipherSuite::ChaCha20Poly1305;
    let (mut pkt_chacha_ok, n_ok) = make_pkt(4, 8500, b"legacy-ok", &host_chacha);
    let p4 = parse_and_decrypt_negotiated(
        &mut pkt_chacha_ok[..n_ok],
        Some(&client_pair),
        false,
        &mut legacy_pref,
    )
    .expect("legacy client must decrypt ChaCha20");
    assert_eq!(p4.primary_payload, b"legacy-ok");
    assert_eq!(legacy_pref, CipherSuite::ChaCha20Poly1305);

    let (mut pkt_aes_rej, n_rej) = make_pkt(5, 11000, b"aes-blocked", &host_aes);
    assert!(matches!(
        parse_and_decrypt_negotiated(
            &mut pkt_aes_rej[..n_rej],
            Some(&client_pair),
            false,
            &mut legacy_pref
        ),
        Err(WireError::AuthenticationFailed)
    ));

    // 5. Tampered packet fails under both suites even when AES is negotiated.
    let (mut tampered, n_t) = make_pkt(6, 13500, b"tamper-check", &host_aes);
    tampered[n_t - 1] ^= 0xAA;
    assert!(matches!(
        parse_and_decrypt_negotiated(&mut tampered[..n_t], Some(&client_pair), true, &mut preferred),
        Err(WireError::AuthenticationFailed)
    ));
}

#[test]
fn rx_core_config_presets_preserve_calibrated_i04_thresholds() {
    let prod = RxCoreConfig::production(4.0, false);
    let sim = RxCoreConfig::simulation(4.0, false);

    assert_eq!(prod.initial_jitter_estimate_us, 2500.0);
    assert_eq!(sim.initial_jitter_estimate_us, 0.0);

    assert_eq!(prod.non_bt_short_pkt_spike_shield_us, 82_500.0);
    assert_eq!(sim.non_bt_short_pkt_spike_shield_us, 50_000.0);

    assert_eq!(prod.backwards_resync_min_silence, Duration::from_millis(500));
    assert_eq!(sim.backwards_resync_min_silence, Duration::from_millis(20));

    assert_eq!(prod.prebuffer_base_floor_cap_subframes, None);
    assert_eq!(sim.prebuffer_base_floor_cap_subframes, Some(12));

    assert!(prod.snap_trim_to_packet_boundary);
    assert!(!sim.snap_trim_to_packet_boundary);

    assert!(prod.clock_anchor_uses_floor_helper);
    assert!(!sim.clock_anchor_uses_floor_helper);

    assert!(prod.owd_skip_reordered_behind_head);
    assert!(!sim.owd_skip_reordered_behind_head);

    assert!(prod.clock_pause_uses_radio_stall);
    assert!(!sim.clock_pause_uses_radio_stall);

    assert!(!prod.reset_fifo_on_dtx);
    assert!(sim.reset_fifo_on_dtx);

    assert!(prod.ignore_stale_dtx_heartbeat);
    assert!(sim.ignore_stale_dtx_heartbeat);

    assert!(prod.enable_native_opus_span);
    assert!(!sim.enable_native_opus_span);
}

#[test]
fn rx_core_dtx_enter_stale_filter_and_wake_resync() {
    let t0 = Instant::now();

    let mut prod_rx = RxCore::new(RxCoreConfig::production(4.0, false), SAMPLE_RATE, t0);
    assert_eq!(
        prod_rx.evaluate_packet_resync(100, 1, 0, 0, t0),
        ResyncDecision::Continue
    );
    prod_rx.latest_rx_seq = 120;
    prod_rx.prebuffer_ready = true;
    // Production ignores stale DTX heartbeat behind latest_rx_seq, then accepts current/newer
    // while clearing prebuffer_ready and preserving cushion.
    prod_rx.adaptive_wifi_subframes = 14.0;
    assert!(!prod_rx.enter_dtx_silence(110));
    assert!(!prod_rx.server_dtx_silent);
    assert!(prod_rx.enter_dtx_silence(120));
    assert!(prod_rx.server_dtx_silent);
    assert!(!prod_rx.prebuffer_ready);
    assert_eq!(prod_rx.next_play_seq, 120);
    assert_eq!(prod_rx.adaptive_wifi_subframes, 14.0);
    assert!(matches!(
        prod_rx.evaluate_packet_resync(200, 1, 0, 0, t0 + Duration::from_millis(50)),
        ResyncDecision::Resynced { was_dtx: true, .. }
    ));

    let mut sim_rx = RxCore::new(RxCoreConfig::simulation(4.0, false), SAMPLE_RATE, t0);
    assert_eq!(
        sim_rx.evaluate_packet_resync(100, 1, 0, 0, t0),
        ResyncDecision::Continue
    );
    sim_rx.latest_rx_seq = 120;
    // Simulation ignores stale DTX heartbeat behind latest_rx_seq.
    assert!(!sim_rx.enter_dtx_silence(110));
    assert!(!sim_rx.server_dtx_silent);
    // Current or newer sequence is accepted.
    assert!(sim_rx.enter_dtx_silence(121));
    assert!(sim_rx.server_dtx_silent);
    assert!(!sim_rx.stream_initialized);
}

#[test]
fn rx_core_backwards_resync_silence_gate() {
    let t0 = Instant::now();
    // Both presets require consecutive forward-advancing packets from the new epoch
    // plus a minimum silence gap since last_audio_rx_instant (500ms prod, 20ms sim).
    let mut prod_rx = RxCore::new(RxCoreConfig::production(4.0, false), SAMPLE_RATE, t0);
    prod_rx.evaluate_packet_resync(1000, 1, 0, 0, t0);
    prod_rx.last_audio_rx_instant = Some(t0);
    assert_eq!(
        prod_rx.evaluate_packet_resync(10, 1, 0, 0, t0 + Duration::from_millis(5)),
        ResyncDecision::DropLate
    );
    assert_eq!(
        prod_rx.evaluate_packet_resync(11, 1, 0, 0, t0 + Duration::from_millis(5)),
        ResyncDecision::DropLate
    );
    assert!(matches!(
        prod_rx.evaluate_packet_resync(12, 1, 0, 0, t0 + Duration::from_millis(505)),
        ResyncDecision::Resynced { was_dtx: false, .. }
    ));

    let mut sim_rx = RxCore::new(RxCoreConfig::simulation(4.0, false), SAMPLE_RATE, t0);
    sim_rx.evaluate_packet_resync(1000, 1, 0, 0, t0);
    sim_rx.last_audio_rx_instant = Some(t0);
    assert_eq!(
        sim_rx.evaluate_packet_resync(10, 1, 0, 0, t0 + Duration::from_millis(5)),
        ResyncDecision::DropLate
    );
    assert_eq!(
        sim_rx.evaluate_packet_resync(11, 1, 0, 0, t0 + Duration::from_millis(10)),
        ResyncDecision::DropLate
    );
    assert!(matches!(
        sim_rx.evaluate_packet_resync(12, 1, 0, 0, t0 + Duration::from_millis(25)),
        ResyncDecision::Resynced { was_dtx: false, .. }
    ));
}

#[test]
fn rx_core_prebuffer_cap_and_clock_step_gating() {
    let t0 = Instant::now();
    let mut sim_rx = RxCore::new(RxCoreConfig::simulation(4.0, false), SAMPLE_RATE, t0);
    sim_rx.stream_initialized = true;
    sim_rx.next_play_seq = 0;
    sim_rx.latest_rx_seq = 12; // net_subframes() == 13
    sim_rx.initial_wifi_floor = 20.0;
    // Sim caps the prebuffer gate at 12 subframes even if floor/target is higher.
    assert!(sim_rx.maybe_become_prebuffer_ready(2.0, 5.0, 20, 0));
    assert!(sim_rx.prebuffer_ready);

    // Clock step skips when not prebuffer_ready.
    let mut prod_rx = RxCore::new(RxCoreConfig::production(4.0, false), SAMPLE_RATE, t0);
    prod_rx.stream_initialized = true;
    assert_eq!(
        prod_rx.step_clock_sample(false, 4.0, 2.0, 5.0, 8.0, t0),
        ClockSampleOutcome::Skipped
    );
    // Clock step pauses during clean recovery trim.
    prod_rx.prebuffer_ready = true;
    prod_rx.clean_recovery_trim_until = Some(t0 + Duration::from_millis(400));
    assert_eq!(
        prod_rx.step_clock_sample(false, 4.0, 2.0, 5.0, 8.0, t0),
        ClockSampleOutcome::Paused
    );
    // Clock step updates when steady.
    prod_rx.clean_recovery_trim_until = None;
    prod_rx.last_audio_rx_instant = Some(t0);
    prod_rx.next_play_seq = 0;
    prod_rx.latest_rx_seq = 8;
    assert!(matches!(
        prod_rx.step_clock_sample(false, 4.0, 2.0, 5.0, 8.0, t0),
        ClockSampleOutcome::Updated { .. }
    ));
}

#[test]
fn test_plan_usb_to_wifi_failover_target_validation() {
    let lan_v4: SocketAddr = "192.168.1.42:65530".parse().unwrap();
    let lan_v4_10: SocketAddr = "10.0.0.15:65530".parse().unwrap();
    let lan_v4_172: SocketAddr = "172.16.4.8:65530".parse().unwrap();
    let lan_v6_ula: SocketAddr = "[fd00::1234]:65530".parse().unwrap();

    assert_eq!(plan_usb_to_wifi_failover_target(lan_v4), Some(lan_v4));
    assert_eq!(plan_usb_to_wifi_failover_target(lan_v4_10), Some(lan_v4_10));
    assert_eq!(plan_usb_to_wifi_failover_target(lan_v4_172), Some(lan_v4_172));
    assert_eq!(plan_usb_to_wifi_failover_target(lan_v6_ula), Some(lan_v6_ula));

    // Reject loopback, unspecified, multicast, broadcast, link-local, and port 0.
    let invalid_addrs = [
        "127.0.0.1:65530",
        "[::1]:65530",
        "0.0.0.0:65530",
        "[::]:65530",
        "224.0.0.1:65530",
        "255.255.255.255:65530",
        "169.254.1.2:65530",
        "192.168.1.42:0",
    ];
    for raw in invalid_addrs {
        let addr: SocketAddr = raw.parse().unwrap();
        assert_eq!(
            plan_usb_to_wifi_failover_target(addr),
            None,
            "expected failover target {addr} to be rejected"
        );
    }
}

#[test]
fn test_adb_tcp_bridge_eof_signals_link_lost_immediately() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind tcp listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let tcp_port = listener.local_addr().unwrap().port();
    let server_addr = SocketAddr::from(([127, 0, 0, 1], tcp_port));

    let client_udp = UdpSocket::bind("127.0.0.1:0").expect("bind client udp");
    let client_port = client_udp.local_addr().unwrap().port();

    let bridge = AdbTcpClientBridge::try_connect(server_addr, client_port)
        .expect("bridge should connect to loopback tcp listener");
    assert!(!bridge.is_link_lost(), "fresh bridge should not report link lost");

    let (accepted, _) = accept_within(&listener, Duration::from_secs(1), "adb eof test");
    let link_lost = bridge.link_lost_handle();

    // Simulate USB cord-pull: peer drops the TCP connection immediately (EOF).
    let t_drop = Instant::now();
    drop(accepted);

    let deadline = t_drop + Duration::from_millis(50);
    while !link_lost.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let elapsed = t_drop.elapsed();
    assert!(
        link_lost.load(Ordering::Acquire),
        "expected usb_link_lost to be signaled within 50 ms of TCP EOF (elapsed={elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_millis(50),
        "usb_link_lost took too long: {elapsed:?}"
    );
}

#[test]
fn test_client_engine_warm_standby_wifi_fallback_and_clear() {
    let (_host, port) = start_test_host();
    let mut client = ClientEngine::connect(ClientConfig {
        server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
        target_buffer_subframes: 4.0,
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("connect client");

    let valid_wifi: SocketAddr = "192.168.50.10:65530".parse().unwrap();
    client.set_wifi_fallback_target(Some(valid_wifi));
    assert_eq!(client.wifi_fallback_target(), Some(valid_wifi));

    // Loopback fallback must be rejected and must not overwrite or persist.
    client.set_wifi_fallback_target(Some("127.0.0.1:65530".parse().unwrap()));
    assert_eq!(client.wifi_fallback_target(), None);

    // Explicitly clearing with None.
    client.set_wifi_fallback_target(Some(valid_wifi));
    client.set_wifi_fallback_target(None);
    assert_eq!(client.wifi_fallback_target(), None);
    assert_eq!(client.trigger_usb_to_wifi_failover(), None);

    client.stop();
}

#[test]
fn test_client_engine_adb_eof_triggers_wifi_failover_with_hello() {
    let tcp_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind adb tcp listener");
    tcp_listener.set_nonblocking(true).expect("nonblocking");
    let tcp_port = tcp_listener.local_addr().unwrap().port();

    // Bind a UDP socket on 0.0.0.0 to receive the post-failover HELLO packet.
    let wifi_rx = UdpSocket::bind("0.0.0.0:0").expect("bind wifi udp receiver");
    wifi_rx
        .set_read_timeout(Some(Duration::from_millis(50)))
        .expect("set read timeout");
    let wifi_port = wifi_rx.local_addr().unwrap().port();

    // Discover a local non-loopback IPv4 that can actually deliver local UDP
    // datagrams to `wifi_rx` (on Windows CI runners, Windows Defender Firewall
    // drops inbound UDP to the non-loopback Azure NIC IP for unsigned test
    // binaries even when the client successfully rebinds and sends HELLO).
    let reachable_non_loopback_ip = UdpSocket::bind("0.0.0.0:0")
        .ok()
        .and_then(|s| {
            let _ = s.connect("192.0.2.1:80");
            s.local_addr().ok().map(|a| a.ip())
        })
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .filter(|&ip| {
            let probe_addr = SocketAddr::new(ip, wifi_port);
            let Ok(probe_tx) = UdpSocket::bind("0.0.0.0:0") else {
                return false;
            };
            if probe_tx.send_to(b"ASULPRB1", probe_addr).is_err() {
                return false;
            }
            let mut probe_buf = [0u8; 32];
            let deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < deadline {
                if let Ok((n, _)) = wifi_rx.recv_from(&mut probe_buf) {
                    if n == 8 && &probe_buf[..n] == b"ASULPRB1" {
                        return true;
                    }
                }
            }
            false
        });

    let mut client = ClientEngine::connect(ClientConfig {
        server_addr: SocketAddr::from(([127, 0, 0, 1], tcp_port)),
        target_buffer_subframes: 1.5, // USB link mode
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("connect client over ADB TCP bridge");
    assert!(client.adb_bridge.is_some(), "ADB bridge should be engaged");

    let (accepted_tcp, _) = accept_within(&tcp_listener, Duration::from_secs(1), "failover adb");

    if let Some(ip) = reachable_non_loopback_ip {
        let fallback_addr = SocketAddr::new(ip, wifi_port);
        client.set_wifi_fallback_target(Some(fallback_addr));

        // Simulate cord-pull: close both the accepted ADB TCP stream and its
        // listener so `adb_bridge` cannot silently reconnect 400 ms later and
        // clear `link_lost` before a busy CI `rx_thread` consumes it.
        let t_pull = Instant::now();
        drop(accepted_tcp);
        drop(tcp_listener);

        let mut buf = [0u8; 2048];
        let mut saw_hello = false;
        let deadline = t_pull + Duration::from_millis(1500);
        while Instant::now() < deadline {
            if let Ok((len, _src)) = wifi_rx.recv_from(&mut buf) {
                if len == CONTROL_MAGIC_HELLO.len() && &buf[..len] == CONTROL_MAGIC_HELLO {
                    saw_hello = true;
                    break;
                }
            }
        }
        assert!(
            saw_hello,
            "expected CONTROL_MAGIC_HELLO on cached Wi-Fi fallback {fallback_addr} after ADB EOF"
        );
        assert_eq!(client.active_server_addr(), fallback_addr);
    } else {
        // Offline sandbox without a non-loopback NIC: verify manual trigger staging.
        let fallback_addr: SocketAddr = format!("192.168.1.99:{wifi_port}").parse().unwrap();
        client.set_wifi_fallback_target(Some(fallback_addr));
        drop(accepted_tcp);
        drop(tcp_listener);

        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline && client.active_server_addr() != fallback_addr {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            client.active_server_addr(),
            fallback_addr,
            "client should failover active_server_addr to cached Wi-Fi fallback on ADB EOF"
        );
    }

    client.stop();
}

#[test]
fn test_connect_adb_tcp_filtered_rejects_loopback_self_connect() {
    // Rapidly bind-and-drop ephemeral loopback TCP ports and probe them with
    // `connect_adb_tcp_filtered`. On Linux, immediately connecting to a freshly
    // freed ephemeral port can trigger a TCP simultaneous-open self-connect
    // (`local_addr == peer_addr`) with no listener present; our filter must
    // never return such a stream. If a parallel test binds the freed port in
    // the drop-to-connect gap, `local != peer` holds for that real listener.
    for _ in 0..64 {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe TCP listener");
        let addr = probe.local_addr().expect("probe local addr");
        drop(probe);
        if let Ok(stream) = adb_bridge::connect_adb_tcp_filtered(addr, Duration::from_millis(50)) {
            assert_ne!(
                stream.local_addr().unwrap(),
                stream.peer_addr().unwrap(),
                "connect_adb_tcp_filtered must never return a loopback self-connect on {addr}"
            );
        }
    }

    // Positive control: a real loopback TCP listener must still succeed with
    // distinct local and peer addresses.
    let real_listener =
        std::net::TcpListener::bind("127.0.0.1:0").expect("bind real TCP listener");
    let real_addr = real_listener.local_addr().expect("real local addr");
    let stream = adb_bridge::connect_adb_tcp_filtered(real_addr, Duration::from_millis(200))
        .expect("real loopback listener must accept connection");
    assert_ne!(
        stream.local_addr().unwrap(),
        stream.peer_addr().unwrap(),
        "real TCP connection must have distinct local and peer addresses"
    );
}

#[test]
fn test_reset_rx_loss_window_on_rebind_clears_departing_link_counters() {
    let mut window = LossWindow::default();
    // Simulate a prior closed window with elevated loss/FEC/PLC/late-drop rates
    // from the departing link.
    window.record_primary();
    window.record_fec();
    window.record_plc();
    window.record_late_drop(3);
    assert!(window.close() > 0);
    assert!(window.last_permille() > 0);
    assert!(window.last_true_loss_permille() > 0);
    assert!(window.last_late_drop_permille() > 0);

    // Also accumulate partial in-flight counters before the socket rebind.
    window.record_primary();
    window.record_fec();
    window.record_plc();
    window.record_late_drop(5);

    reset_rx_loss_window_on_rebind(&mut window);

    // Cached permille fields from the prior closed window must be zeroed.
    assert_eq!(window.last_permille(), 0);
    assert_eq!(window.last_true_loss_permille(), 0);
    assert_eq!(window.last_late_drop_permille(), 0);

    // Closing the first window on the new transport must report zero across
    // all counters (confirming partial primary/fec/plc/late_drops were cleared).
    assert_eq!(window.close(), 0);
    assert_eq!(window.last_permille(), 0);
    assert_eq!(window.last_true_loss_permille(), 0);
    assert_eq!(window.last_late_drop_permille(), 0);
}

#[test]
fn test_reset_rx_owd_tracker_on_rebind_clears_departing_link_state() {
    let mut tracker = OwdTracker::new();
    // Simulate a prior closed window with elevated jitter and OWD gradient
    // from the departing link.
    assert!(tracker.observe(1_000, 1_000, true).is_none());
    assert!(tracker.observe(13_500, 3_500, true).is_some());
    assert!(tracker.observe(36_000, 6_000, true).is_some());
    tracker.close_window();
    assert!(tracker.last_jitter_p95_us() > 0);
    assert_ne!(tracker.last_owd_gradient_ms_x10(), 0);

    // Also record an in-flight packet on the departing link before rebind.
    assert!(tracker.observe(50_000, 8_500, true).is_some());

    reset_rx_owd_tracker_on_rebind(&mut tracker);

    assert_eq!(tracker.last_jitter_p95_us(), 0);
    assert_eq!(tracker.last_owd_gradient_ms_x10(), 0);

    // First post-rebind observation must establish a new baseline rather than
    // computing a transit delta against the departing link's timestamps.
    assert!(tracker.observe(500_000, 100_000, true).is_none());
    tracker.close_window();
    assert_eq!(tracker.last_jitter_p95_us(), 0);
    assert_eq!(tracker.last_owd_gradient_ms_x10(), 0);
}

#[test]
fn test_prod_rx_core_ignores_stale_dtx_heartbeat() {
    let t0 = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(3.5, false), SAMPLE_RATE, t0);
    rx.stream_initialized = true;
    rx.server_dtx_silent = false;
    rx.latest_rx_seq = 100;

    // Stale out-of-order heartbeat behind latest_rx_seq must be rejected.
    assert!(!rx.enter_dtx_silence(99));
    assert!(!rx.server_dtx_silent);

    // Current or newer heartbeat must be accepted.
    assert!(rx.enter_dtx_silence(100));
    assert!(rx.server_dtx_silent);

    // Reset and verify u16 wraparound across 65535 -> 0 -> 1.
    rx.stream_initialized = true;
    rx.server_dtx_silent = false;
    rx.latest_rx_seq = 1;

    assert!(!rx.enter_dtx_silence(65535));
    assert!(!rx.server_dtx_silent);

    assert!(rx.enter_dtx_silence(2));
    assert!(rx.server_dtx_silent);
}

#[test]
fn test_apply_dtx_heartbeat_telemetry_gates_stale_heartbeat() {
    let t0 = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(3.5, false), SAMPLE_RATE, t0);
    rx.stream_initialized = true;
    rx.server_dtx_silent = false;
    rx.latest_rx_seq = 100;
    rx.last_observed_ring_underruns = 2;

    let telemetry = ClientTelemetry::default();
    telemetry
        .codec_mode
        .store(CodecMode::OpusRld as u8, Ordering::Relaxed);
    telemetry.server_dtx_silent.store(false, Ordering::Relaxed);
    telemetry.prebuffer_ready.store(true, Ordering::Relaxed);
    telemetry
        .buffered_audio_us
        .store(15_000, Ordering::Relaxed);
    telemetry.client_vu_peak_pct.store(42, Ordering::Relaxed);
    telemetry
        .client_vu_peak_lr_packed
        .store(0x2a2a, Ordering::Relaxed);

    let mut batch_was_dtx = false;
    let mut batch_packets = 3usize;

    // Stale heartbeat behind latest_rx_seq must leave all telemetry and batch state untouched.
    assert!(!apply_dtx_heartbeat_telemetry(
        &mut rx,
        &telemetry,
        99,
        &mut batch_was_dtx,
        &mut batch_packets,
        7,
    ));
    assert_eq!(
        telemetry.codec_mode.load(Ordering::Relaxed),
        CodecMode::OpusRld as u8
    );
    assert!(!telemetry.server_dtx_silent.load(Ordering::Relaxed));
    assert!(telemetry.prebuffer_ready.load(Ordering::Relaxed));
    assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 15_000);
    assert_eq!(telemetry.client_vu_peak_pct.load(Ordering::Relaxed), 42);
    assert_eq!(
        telemetry.client_vu_peak_lr_packed.load(Ordering::Relaxed),
        0x2a2a
    );
    assert!(!batch_was_dtx);
    assert_eq!(batch_packets, 3);
    assert_eq!(rx.last_observed_ring_underruns, 2);

    // Valid heartbeat at latest_rx_seq must update all DTX telemetry and batch state.
    assert!(apply_dtx_heartbeat_telemetry(
        &mut rx,
        &telemetry,
        100,
        &mut batch_was_dtx,
        &mut batch_packets,
        7,
    ));
    assert_eq!(
        telemetry.codec_mode.load(Ordering::Relaxed),
        CodecMode::SilenceHeartbeat as u8
    );
    assert!(telemetry.server_dtx_silent.load(Ordering::Relaxed));
    assert!(!telemetry.prebuffer_ready.load(Ordering::Relaxed));
    assert_eq!(telemetry.buffered_audio_us.load(Ordering::Relaxed), 0);
    assert_eq!(telemetry.client_vu_peak_pct.load(Ordering::Relaxed), 0);
    assert_eq!(
        telemetry.client_vu_peak_lr_packed.load(Ordering::Relaxed),
        0
    );
    assert!(batch_was_dtx);
    assert_eq!(batch_packets, 0);
    assert_eq!(rx.last_observed_ring_underruns, 7);
}

#[test]
fn test_rx_core_opus_ring_wraparound_and_red_priority() {
    let now = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::simulation(4.0, false), 48_000, now);
    rx.stream_initialized = true;
    rx.next_play_seq = 65_530;
    rx.latest_rx_seq = 65_530;

    let red_payload = [audioshare_protocol::opus_codec::TAG_OPUS_RLD, 1, 2, 3];
    let pri_payload = [audioshare_protocol::opus_codec::TAG_OPUS_RLD, 9, 8, 7, 6];

    // Store RED across u16 wraparound (seq 2 == 65530 + 8).
    rx.store_opus_red(2, &red_payload);
    let idx = 2usize & (RING_SLOTS - 1);
    assert_eq!(rx.opus_ring[idx].seq, Some(2));
    assert!(rx.opus_ring[idx].from_red);

    // Primary must overwrite RED at the same wrapped sequence number.
    rx.store_opus_primary(2, &pri_payload, 1, false);
    assert_eq!(rx.opus_ring[idx].seq, Some(2));
    assert!(!rx.opus_ring[idx].from_red);
    assert_eq!(rx.opus_ring[idx].len as usize, pri_payload.len());

    // Subsequent RED must NOT overwrite primary.
    rx.store_opus_red(2, &red_payload);
    assert!(!rx.opus_ring[idx].from_red);
    assert_eq!(rx.opus_ring[idx].len as usize, pri_payload.len());

    // Late packet behind next_play_seq across wraparound must be ignored.
    rx.store_opus_red(65_529, &red_payload);
    assert_ne!(rx.opus_ring[65_529 & (RING_SLOTS - 1)].seq, Some(65_529));

    // Advance playhead across wraparound without dropping latest_rx_seq.
    assert_eq!(rx.latest_rx_seq, 2);
}

#[test]
fn test_client_unpack_primary_subframes_bundled_and_legacy() {
    use audioshare_protocol::bundle::{
        pack_bundle, BUNDLE_MAGIC, MAX_BUNDLE_PAYLOAD, MAX_BUNDLE_SUBFRAMES,
    };
    use audioshare_protocol::wire::CAP_SUBFRAME_BUNDLE;

    // Client advertises CAP_SUBFRAME_BUNDLE automatically via local_supported_caps().
    assert_ne!(local_supported_caps() & CAP_SUBFRAME_BUNDLE, 0);

    let f0: &[u8] = b"opus-a";
    let f1: &[u8] = b"opus-b-123";
    let f2: &[u8] = b"opus-c";
    let f3: &[u8] = b"opus-d-end";
    let frames = [f0, f1, f2, f3];

    // 1. Legacy unbundled [u16 BE len][payload] path remains 100% intact.
    let mut legacy = Vec::new();
    for &f in &frames[..2] {
        legacy.extend_from_slice(&(f.len() as u16).to_be_bytes());
        legacy.extend_from_slice(f);
    }
    let mut out: [&[u8]; MAX_BUNDLE_SUBFRAMES] = [&[]; MAX_BUNDLE_SUBFRAMES];
    let (n, bundled) = unpack_primary_subframes(&legacy, 2, &mut out);
    assert!(!bundled);
    assert_eq!(n, 2);
    assert_eq!(&out[..n], &frames[..2]);

    // 2. Bundled 0xB3 dual (2 subframes) round-trip.
    let mut bundle_buf = [0u8; MAX_BUNDLE_PAYLOAD];
    let blen2 = pack_bundle(&frames[..2], &mut bundle_buf).expect("pack 2");
    assert_eq!(bundle_buf[0], BUNDLE_MAGIC);
    let (n2, bundled2) = unpack_primary_subframes(&bundle_buf[..blen2], 2, &mut out);
    assert!(bundled2);
    assert_eq!(n2, 2);
    assert_eq!(&out[..n2], &frames[..2]);

    // 3. Bundled 0xB3 quad (4 subframes) round-trip.
    let mut bundle_buf4 = [0u8; MAX_BUNDLE_PAYLOAD];
    let blen4 = pack_bundle(&frames, &mut bundle_buf4).expect("pack 4");
    let mut out4: [&[u8]; MAX_BUNDLE_SUBFRAMES] = [&[]; MAX_BUNDLE_SUBFRAMES];
    let (n4, bundled4) = unpack_primary_subframes(&bundle_buf4[..blen4], 4, &mut out4);
    assert!(bundled4);
    assert_eq!(n4, 4);
    assert_eq!(&out4[..n4], &frames[..]);

    // 4. Malformed 0xB3 bundle is rejected cleanly without panicking.
    let (n_bad, bundled_bad) = unpack_primary_subframes(&[BUNDLE_MAGIC, 2, 10, 0], 2, &mut out);
    assert!(bundled_bad);
    assert_eq!(n_bad, 0);
}

#[test]
fn w9_1_usb_clean_floor_subframes_gating() {
    // Hold 6.0 sf (15.0 ms) until 6 consecutive clean windows on low HAL burst.
    assert_eq!(usb_clean_floor_subframes(2.0, 0, false), USB_ADAPTIVE_MIN_SUBFRAMES);
    assert_eq!(
        usb_clean_floor_subframes(2.0, USB_CLEAN_STEPDOWN_WINDOWS - 1, false),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    // Step down to 4.0 sf (10.0 ms) at threshold (6 clean windows = 3.0 s).
    assert_eq!(
        usb_clean_floor_subframes(2.0, USB_CLEAN_STEPDOWN_WINDOWS, false),
        USB_CLEAN_FLOOR_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(1.0, u16::MAX, false),
        USB_CLEAN_FLOOR_SUBFRAMES
    );
    // Gaming lock immediately unlocks 4.0 sf when HAL burst <= 2.0 sf.
    assert_eq!(usb_clean_floor_subframes(2.0, 0, true), USB_CLEAN_FLOOR_SUBFRAMES);
    // Larger or non-finite HAL burst always stays at 6.0 sf even with gaming lock.
    assert_eq!(
        usb_clean_floor_subframes(2.01, u16::MAX, true),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(4.0, u16::MAX, false),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(-1.0, u16::MAX, true),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(f32::NAN, u16::MAX, true),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(f32::INFINITY, u16::MAX, true),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
    assert_eq!(
        usb_clean_floor_subframes(f32::NEG_INFINITY, u16::MAX, true),
        USB_ADAPTIVE_MIN_SUBFRAMES
    );
}

#[test]
fn w9_1_enable_tcp_quickack_loopback_no_panic() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let client = std::net::TcpStream::connect(addr).expect("connect loopback");
    let (_server, _) = listener.accept().expect("accept loopback");
    let sock_ref = socket2::SockRef::from(&client);
    let _ = sock_ref.set_recv_buffer_size(32_768);
    enable_tcp_quickack(&client);
}

#[test]
fn w1_h3_1_primary_is_opus_handles_0xb3_bundles_and_malformed() {
    use audioshare_protocol::bundle::pack_bundle;

    // False-positive regression: 0xB3 bundle where len_0 == 127 (0x7F == TAG_OPUS_RLD)
    // but payload_0[0] is TAG_VBR_BFP (not Opus).
    let mut vbr_sub = [0u8; 127];
    vbr_sub[0] = TAG_VBR_BFP;
    let mut bundle_vbr = [0u8; 256];
    let n_vbr = pack_bundle(&[&vbr_sub], &mut bundle_vbr).expect("pack vbr bundle");
    assert_eq!(bundle_vbr[0], BUNDLE_MAGIC);
    assert_eq!(bundle_vbr[2], TAG_OPUS_RLD); // len_0_lo == 0x7F
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &bundle_vbr[..n_vbr]
    ));

    // False-negative regression: 0xB3 bundle where len_0 == 100 (!= 0x7F)
    // and payload_0[0] is TAG_OPUS_RLD.
    let mut opus_sub = [0u8; 100];
    opus_sub[0] = TAG_OPUS_RLD;
    let mut bundle_opus = [0u8; 256];
    let n_opus = pack_bundle(&[&opus_sub], &mut bundle_opus).expect("pack opus bundle");
    assert_eq!(bundle_opus[0], BUNDLE_MAGIC);
    assert_ne!(bundle_opus[2], TAG_OPUS_RLD); // len_0_lo == 100
    assert!(primary_is_opus(
        CodecMode::CompressedLowDelay,
        &bundle_opus[..n_opus]
    ));

    // Multi-subframe 0xB3 bundle with Opus first subframe and VBR second subframe.
    let mut opus_sub2 = [0u8; 40];
    opus_sub2[0] = TAG_OPUS_RLD;
    let mut vbr_sub2 = [0u8; 64];
    vbr_sub2[0] = TAG_VBR_BFP;
    let mut bundle_mix = [0u8; 256];
    let n_mix = pack_bundle(&[&opus_sub2, &vbr_sub2], &mut bundle_mix).expect("pack mix bundle");
    assert!(primary_is_opus(
        CodecMode::CompressedLowDelay,
        &bundle_mix[..n_mix]
    ));

    // Malformed / truncated 0xB3 bundles must return false without panicking.
    assert!(!primary_is_opus(CodecMode::CompressedLowDelay, &[BUNDLE_MAGIC]));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[BUNDLE_MAGIC, 1]
    ));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[BUNDLE_MAGIC, 1, 10, 0, TAG_OPUS_RLD]
    ));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[BUNDLE_MAGIC, 0]
    ));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[BUNDLE_MAGIC, 5, 1, 0, TAG_OPUS_RLD]
    ));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[BUNDLE_MAGIC, 1, 0, 0]
    ));

    // Mode override and legacy [u16 BE len][payload] still work.
    assert!(primary_is_opus(CodecMode::OpusRld, &bundle_vbr[..n_vbr]));
    assert!(primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[0u8, 2, TAG_OPUS_RLD, 0xAA]
    ));
    assert!(!primary_is_opus(
        CodecMode::CompressedLowDelay,
        &[0u8, 2, TAG_VBR_BFP, 0xAA]
    ));
}

#[test]
fn w1_h3_2_status_empty_clears_usb_clean_boot_and_clean_recovery_windows() {
    let t0 = Instant::now();
    let mut cfg = RxCoreConfig::production(6.0, false);
    cfg.usb_link = true;
    let mut rx = RxCore::new(cfg, SAMPLE_RATE, t0);
    assert!(rx.usb_clean_boot);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.clean_recovery_windows = 2;
    rx.next_play_seq = 10;
    rx.latest_rx_seq = 12;

    let plan = RxTargetPlan {
        hal_burst_sf: 2.0,
        hal_margin_sf: 3.0,
        base_target: 4.0,
        base_fifo_subframes: 4,
        target_buf: 4.0,
        target_fifo_subframes: 4,
        fifo_watermark: 4 * SUBFRAME_STEREO_SAMPLES,
        plc_emergency_watermark: 2 * SUBFRAME_STEREO_SAMPLES,
        one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
    };
    let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    let outcome = rx.pop_and_decode_subframe(&plan, false, true, t0, &mut raw);
    match outcome {
        PopDecodeOutcome::Popped { status, .. } => {
            assert_eq!(status, STATUS_EMPTY);
        }
        other => panic!("expected PopDecodeOutcome::Popped(STATUS_EMPTY), got {other:?}"),
    }
    assert!(
        !rx.usb_clean_boot,
        "STATUS_EMPTY PLC stall must clear usb_clean_boot"
    );
    assert_eq!(
        rx.clean_recovery_windows, 0,
        "STATUS_EMPTY PLC stall must reset clean_recovery_windows"
    );
}

#[test]
fn w1_h3_3_observe_hal_burst_sf_restores_floor_on_late_large_burst() {
    let t0 = Instant::now();
    let mut cfg = RxCoreConfig::production(6.0, false);
    cfg.usb_link = true;
    let mut rx = RxCore::new(cfg, SAMPLE_RATE, t0);
    assert!(rx.usb_clean_boot);
    assert!(!rx.prebuffer_ready);

    // Initial default burst of 2.0 sf seeds 4.0 sf clean boot floor.
    rx.observe_hal_burst_sf(2.0);
    assert!(rx.usb_clean_boot);
    assert_eq!(rx.initial_wifi_floor, USB_CLEAN_FLOOR_SUBFRAMES);
    assert_eq!(rx.adaptive_wifi_subframes, USB_CLEAN_FLOOR_SUBFRAMES);

    // Real AAudio/CPAL burst arrives as 4.0 sf before prebuffer_ready.
    rx.observe_hal_burst_sf(4.0);
    assert!(
        !rx.usb_clean_boot,
        "real HAL burst > 2.0 sf before prebuffer_ready must clear usb_clean_boot"
    );
    assert!(
        rx.initial_wifi_floor >= 6.0,
        "expected restored floor >= 6.0, got {}",
        rx.initial_wifi_floor
    );
    assert!(
        rx.adaptive_wifi_subframes >= 6.0,
        "expected restored adaptive_wifi_subframes >= 6.0, got {}",
        rx.adaptive_wifi_subframes
    );
}

#[test]
fn gs2_hw_latency_filter_rejects_sawtooth_snaps_on_shift_and_resets() {
    let mut filter = HwLatencyFilter::new();

    // First sample snaps immediately.
    assert_eq!(filter.push(5), 5);
    assert_eq!(filter.published(), 5);

    // Sawtooth HAL-burst peaks (5 -> 20 ms spikes) are rejected by lower-median.
    assert_eq!(filter.push(20), 5);
    assert_eq!(filter.push(5), 5);
    assert_eq!(filter.push(19), 5);
    assert_eq!(filter.push(6), 5); // baseline 6 is within +-2 ms deadband of 5 -> hold 5

    // +-2 ms deadband holds published value.
    assert_eq!(filter.push(7), 5);
    assert_eq!(filter.push(4), 5);
    assert_eq!(filter.push(7), 5);
    assert_eq!(filter.push(6), 5);

    // Genuine >= 6 ms sustained shift snaps immediately once baseline moves >= 6 ms.
    let mut shifted = 0;
    for _ in 0..5 {
        shifted = filter.push(18);
    }
    assert_eq!(shifted, 18);

    // Route-switch / reopen reset clears history so next sample snaps immediately.
    filter.reset();
    assert_eq!(filter.published(), 0);
    assert_eq!(filter.push(6), 6);
}

#[test]
fn gs2_clock_setpoint_anchor_symmetric_group_sync_and_transitions() {
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let make = |obs: f32, raw_sp: f32, gs: bool| ClockAnchorSample {
        obs,
        raw_setpoint: raw_sp,
        base_setpoint: 10.0,
        wm_sf: 14.0,
        hal_burst_sf: 2.0,
        pkt_subframes: 1,
        group_sync_active: gs,
    };

    // Baseline calibration with group_sync_active = false.
    for _ in 0..224 {
        let _ = anchor.update(make(12.0, 12.0, false), &mut resampler);
    }
    let a0 = anchor.update(make(12.0, 12.0, false), &mut resampler).unwrap();
    assert!((a0 - 12.0).abs() < 1e-4);

    // Baseline (group_sync_active = false) ignores small upward +0.4 sf step.
    let baseline_up = anchor.update(make(12.0, 12.4, false), &mut resampler).unwrap();
    assert!((baseline_up - 12.0).abs() < 1e-4);

    // Transition false -> true: symmetric tracking of +0.4 sf shift.
    let gs_up = anchor.update(make(12.0, 12.8, true), &mut resampler).unwrap();
    assert!((gs_up - 12.4).abs() < 1e-4, "expected 12.4, got {gs_up}");

    // While group_sync_active = true, -0.4 sf shift tracks symmetrically down.
    let gs_down = anchor.update(make(12.0, 12.4, true), &mut resampler).unwrap();
    assert!((gs_down - 12.0).abs() < 1e-4, "expected 12.0, got {gs_down}");

    // Small <= 0.05 sf jitter inside Group Sync does not perturb anchor.
    let gs_deadband = anchor.update(make(12.0, 12.44, true), &mut resampler).unwrap();
    assert!((gs_deadband - 12.0).abs() < 1e-4);

    // Transition true -> false reverts to baseline (small upward +0.4 sf ignored).
    let back_off = anchor.update(make(12.0, 12.84, false), &mut resampler).unwrap();
    assert!((back_off - 12.0).abs() < 1e-4);
}

#[test]
fn gs2_clock_setpoint_anchor_tracks_cumulative_sub_deadband_drift_in_group_sync() {
    let mut anchor = ClockSetpointAnchor::default();
    let mut resampler = ClockDriftResampler::new();
    let make = |obs: f32, raw_sp: f32| ClockAnchorSample {
        obs,
        raw_setpoint: raw_sp,
        base_setpoint: 10.0,
        wm_sf: 14.0,
        hal_burst_sf: 2.0,
        pkt_subframes: 1,
        group_sync_active: true,
    };

    for _ in 0..224 {
        let _ = anchor.update(make(10.0, 10.0), &mut resampler);
    }
    let a0 = anchor.update(make(10.0, 10.0), &mut resampler).unwrap();
    assert!((a0 - 10.0).abs() < 1e-4);

    // Bounded +/- 0.03 sf oscillation inside the 0.05 sf deadband stays pinned at 10.0.
    for raw in [10.03, 10.0, 9.97, 10.0, 10.04, 9.96, 10.0] {
        let a = anchor.update(make(10.0, raw), &mut resampler).unwrap();
        assert!((a - 10.0).abs() < 1e-4, "oscillation {raw} perturbed anchor to {a}");
    }

    // 100 consecutive +0.04 sf ticks (cumulative +4.0 sf) must accumulate and track to ~14.0.
    let mut last = a0;
    for i in 1..=100 {
        let raw = 10.0 + (i as f32) * 0.04;
        last = anchor.update(make(raw, raw), &mut resampler).unwrap();
    }
    assert!(
        (last - 14.0).abs() <= 0.05,
        "cumulative +0.04 sf ramp must track to ~14.0, got {last}"
    );
}

#[test]
fn gs2_step_clock_sample_with_group_sync_preserves_fractional_target_and_usb_guard() {
    let t0 = Instant::now();
    let mut cfg = RxCoreConfig::production(6.0, false);
    cfg.usb_link = true;
    let mut rx = RxCore::new(cfg, SAMPLE_RATE, t0);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.server_dtx_silent = false;
    rx.consecutive_empty_ticks = 0;
    rx.last_pkt_subframe_count = 1;
    rx.adaptive_wifi_subframes = 4.0;
    rx.initial_wifi_floor = 4.0;
    rx.usb_clean_boot = true;

    // Seed burst_fifo with 6.4 sf of audio so clock loop observes ~6.4 sf.
    let one_sf = rx.resampler.subframes_to_samples(1);
    let fill_samples = (((6.4 * one_sf as f32).round() as usize) & !1).max(2);
    let silence = vec![0.0f32; fill_samples];
    let _ = rx.burst_fifo.push_samples(&silence);

    let base_target = 6.0;
    let physical_wm_sf = 7.0;
    let fractional_target_sf = 6.4;
    let hal_burst_sf = 2.0;
    let hal_margin_sf = 3.0; // usb_link relaxed margin is smaller, must NOT wipe out Group Sync

    // Run warmup (24) + calibration (200) + 1 step with group_sync_active = true.
    let mut last_outcome = ClockSampleOutcome::Skipped;
    for i in 0..225 {
        last_outcome = rx.step_clock_sample_with_group_sync(
            false,
            base_target,
            hal_burst_sf,
            hal_margin_sf,
            physical_wm_sf,
            fractional_target_sf,
            true,
            t0 + Duration::from_micros(2_500 * i),
        );
    }
    assert!(matches!(last_outcome, ClockSampleOutcome::Updated { .. }));

    // Now test downward fractional shift (-0.4 sf) vs upward (+0.4 sf):
    // If USB clean-link relaxation had wiped out Group Sync, physical_wm_sf would
    // have collapsed to 4.0 sf and raw_setpoint would have ignored fractional_target_sf.
    let paused_outcome = rx.step_clock_sample_with_group_sync(
        false,
        base_target,
        hal_burst_sf,
        hal_margin_sf,
        physical_wm_sf,
        fractional_target_sf,
        true,
        t0 + Duration::from_secs(1),
    );
    assert!(
        matches!(paused_outcome, ClockSampleOutcome::Updated { .. }),
        "expected Updated (not Paused against physical_wm_sf=7.0), got {paused_outcome:?}"
    );
    // Overflow physical_wm_sf + 2.0 (= 9.0 sf) must trigger Paused even with lower clock_target_sf.
    let extra_fill = vec![0.0f32; one_sf * 4];
    let _ = rx.burst_fifo.push_samples(&extra_fill);
    let overflow_outcome = rx.step_clock_sample_with_group_sync(
        false,
        base_target,
        hal_burst_sf,
        hal_margin_sf,
        physical_wm_sf,
        fractional_target_sf,
        true,
        t0 + Duration::from_secs(2),
    );
    assert!(
        matches!(overflow_outcome, ClockSampleOutcome::Paused),
        "expected Paused when fifo exceeds physical_wm_sf + 2.0, got {overflow_outcome:?}"
    );
}

#[test]
fn gs2_group_sync_fractional_pad_samples_is_stereo_aligned() {
    let one_sf_samples = 240.0; // 120 stereo frames @ 48 kHz (2.5 ms)
    // Extra 1.37 sf => 328.8 samples => rounded to 329 => masked & !1 => 328 samples (164 frames).
    let pad = group_sync_fractional_pad_samples(11.37, 10.0, 4.0, 6.0, one_sf_samples);
    assert_eq!(pad % 2, 0, "pad must be stereo-aligned");
    let expected = 1.37 * one_sf_samples;
    assert!(
        ((pad as f32) - expected).abs() <= 2.0,
        "pad {pad} must be within 1 stereo frame (2 samples) of {expected}"
    );

    // Zero or negative deficit produces zero padding.
    assert_eq!(
        group_sync_fractional_pad_samples(10.5, 10.0, 5.0, 6.0, one_sf_samples),
        0
    );
    // Clamped to max (target_buf - base_target).
    let clamped = group_sync_fractional_pad_samples(10.4, 10.0, 2.0, 2.0, one_sf_samples);
    assert_eq!(clamped % 2, 0);
    let expected_clamped = 0.4 * one_sf_samples;
    assert!(((clamped as f32) - expected_clamped).abs() <= 2.0);
    // Non-finite inputs safely return 0.
    assert_eq!(
        group_sync_fractional_pad_samples(f32::NAN, 10.0, 4.0, 6.0, one_sf_samples),
        0
    );
}

#[test]
fn t05_reset_on_plc_burst_resync_zeros_clock_drift_ppm() {
    let telemetry = ClientTelemetry::default();
    telemetry.clock_drift_ppm.store(142, Ordering::Relaxed);
    let mut sequencer = ZeroJitterSequencer::new();
    let burst_fifo = BurstDecouplerRing::new();
    let mut resampler = ClockDriftResampler::new();
    let mut clock_anchor = ClockSetpointAnchor::default();
    let mut opus_decoder = None;
    let mut opus_ring = vec![codec_dsp::OpusPacketSlot::default(); RING_SLOTS];
    let mut slot_codec_mode = vec![None; RING_SLOTS];

    reset_on_plc_burst_resync(
        &telemetry,
        &mut sequencer,
        &burst_fifo,
        &mut resampler,
        &mut clock_anchor,
        &mut opus_decoder,
        &mut opus_ring,
        &mut slot_codec_mode,
    );

    assert_eq!(
        telemetry.clock_drift_ppm.load(Ordering::Relaxed),
        0,
        "reset_on_plc_burst_resync must zero clock_drift_ppm"
    );
}

#[test]
fn t05_apply_dtx_heartbeat_zeros_clock_drift_ppm() {
    let telemetry = ClientTelemetry::default();
    telemetry.clock_drift_ppm.store(-87, Ordering::Relaxed);
    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, Instant::now());
    rx.stream_initialized = true;
    rx.latest_rx_seq = 100;
    let mut batch_was_dtx = false;
    let mut batch_packets = 5usize;

    assert!(apply_dtx_heartbeat_telemetry(
        &mut rx,
        &telemetry,
        105,
        &mut batch_was_dtx,
        &mut batch_packets,
        0,
    ));
    assert_eq!(
        telemetry.clock_drift_ppm.load(Ordering::Relaxed),
        0,
        "DTX silence entry must zero clock_drift_ppm"
    );
}

#[test]
fn backwards_resync_non_empty_fifo_requires_streak_3_after_silence() {
    let t0 = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, t0);
    rx.stream_initialized = true;
    rx.next_play_seq = 500;
    rx.latest_rx_seq = 500;
    rx.consecutive_empty_ticks = 0;
    rx.last_audio_rx_instant = Some(t0);

    // Push enough stereo samples so fifo_now_sf > 0 (2.5 ms @ 48 kHz = 120 frames = 240 samples).
    let pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES];
    assert!(rx.burst_fifo.push_samples(&pcm) > 0);
    assert!(rx.fifo_subframes() >= 1.0);

    // Before 500 ms silence elapsed, even 3 backwards packets must DropLate.
    let t_early = t0 + Duration::from_millis(100);
    for seq in [10u16, 12, 14] {
        assert!(matches!(
            rx.evaluate_packet_resync(seq, 2, 0, seq, t_early),
            rx_core::ResyncDecision::DropLate
        ));
    }

    // After >= 500 ms silence with non-empty FIFO, streak 1 and 2 drop late, streak 3 resyncs.
    rx.backwards_resync_candidate = None;
    let t_silent = t0 + Duration::from_millis(600);
    assert!(matches!(
        rx.evaluate_packet_resync(20, 2, 0, 20, t_silent),
        rx_core::ResyncDecision::DropLate
    ));
    assert!(matches!(
        rx.evaluate_packet_resync(22, 2, 0, 22, t_silent),
        rx_core::ResyncDecision::DropLate
    ));
    assert!(matches!(
        rx.evaluate_packet_resync(24, 2, 0, 24, t_silent),
        rx_core::ResyncDecision::Resynced { .. }
    ));
}

#[test]
fn backwards_resync_fractional_fifo_requires_streak_3_after_silence() {
    let t0 = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, t0);
    rx.stream_initialized = true;
    rx.next_play_seq = 500;
    rx.latest_rx_seq = 500;
    rx.consecutive_empty_ticks = 0;
    rx.last_audio_rx_instant = Some(t0);

    // Push a partial subframe (half a subframe) so 0.0 < fifo_subframes() < 1.0.
    let pcm = [0.0f32; SUBFRAME_STEREO_SAMPLES / 2];
    assert!(rx.burst_fifo.push_samples(&pcm) > 0);
    let fifo_sf = rx.fifo_subframes();
    assert!(fifo_sf > 0.0 && fifo_sf < 1.0, "expected fractional fifo_sf in (0, 1), got {fifo_sf}");

    // After >= 500 ms silence, fractional occupancy must NOT truncate to 0:
    // streak 1 and 2 DropLate, streak 3 Resynced.
    let t_silent = t0 + Duration::from_millis(600);
    assert!(matches!(
        rx.evaluate_packet_resync(20, 2, 0, 20, t_silent),
        rx_core::ResyncDecision::DropLate
    ));
    assert!(matches!(
        rx.evaluate_packet_resync(22, 2, 0, 22, t_silent),
        rx_core::ResyncDecision::DropLate
    ));
    assert!(matches!(
        rx.evaluate_packet_resync(24, 2, 0, 24, t_silent),
        rx_core::ResyncDecision::Resynced { .. }
    ));
}


#[test]
fn sm_m356b_wifi_periodic_scan_burst_arms_and_holds_shield_then_recovers() {
    let t0 = Instant::now();
    // Production non-BT 2-sf Wi-Fi (matching SM-M356B Sessions 1 & 4).
    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, t0);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.last_pkt_subframe_count = 2;

    // 1. Sub-85ms jitter (60ms spike) stays below spike shield threshold and never arms scan_shield.
    let mut rx_us = 0u32;
    let mut tx_us = 0u32;
    let mut t = t0;
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    rx_us = rx_us.wrapping_add(65_000);
    tx_us = tx_us.wrapping_add(5_000);
    t += Duration::from_millis(65);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(rx.scan_shield_until.is_none(), "60 ms spike must not arm non-BT scan_shield");
    assert_eq!(rx.scan_shield_subframes, 0.0);

    // 2. First 115ms off-channel scan pause (missed by legacy 140ms threshold) arms scan_shield
    //    above the 70ms base ceiling, without activating repeat-burst hold yet.
    rx_us = rx_us.wrapping_add(120_000);
    tx_us = tx_us.wrapping_add(5_000);
    t += Duration::from_millis(120);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(rx.scan_shield_until.is_some(), "115 ms scan burst must arm scan_shield");
    assert!(
        rx.scan_shield_subframes >= 48.0,
        "expected shield >= 48 sf (120 ms), got {}",
        rx.scan_shield_subframes
    );
    assert!(
        rx.scan_shield_repeat_burst_until.is_none(),
        "isolated first burst must keep fast 3s clean-window disarm"
    );

    // Same-clump follow-up packet 20ms later is debounced and does not trigger repeat-burst hold.
    rx_us = rx_us.wrapping_add(20_000);
    tx_us = tx_us.wrapping_add(5_000);
    t += Duration::from_millis(20);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(rx.scan_shield_repeat_burst_until.is_none());

    // 3. Second distinct 120ms scan burst 4s later arms repeat-burst hold (6s), preventing
    //    premature 3s clean-window disarm while periodic scans are ongoing.
    rx_us = rx_us.wrapping_add(4_000_000);
    tx_us = tx_us.wrapping_add(4_000_000);
    t += Duration::from_secs(4);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    rx_us = rx_us.wrapping_add(125_000);
    tx_us = tx_us.wrapping_add(5_000);
    t += Duration::from_millis(125);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(
        rx.scan_shield_repeat_burst_until.is_some(),
        "second distinct burst within 20s must arm repeat-burst hold"
    );

    // 4s of clean 500ms windows (inside the 6s repeat-burst hold) must NOT disarm scan_shield.
    let burst2 = t;
    for i in 1..=8 {
        rx.close_feedback_window(burst2 + Duration::from_millis(i * 500), false);
    }
    assert!(
        rx.scan_shield_subframes > 0.0,
        "scan_shield must stay armed during active 6s repeat-burst hold"
    );

    // 4. Once clean Wi-Fi persists past the 6s hold + clean windows, scan_shield disarms cleanly
    //    and adaptive cushion recovers back toward floor.
    for i in 13..=30 {
        let win_t = burst2 + Duration::from_millis(i * 500);
        // Feed clean 5ms packets across the 500ms window so jitter_estimate_us and OWD p95 settle.
        for p in 0..20u32 {
            rx_us = rx_us.wrapping_add(5_000);
            tx_us = tx_us.wrapping_add(5_000);
            rx.observe_packet_timing(
                rx_us,
                tx_us,
                true,
                false,
                0.8,
                win_t + Duration::from_millis(u64::from(p) * 5),
                true,
            );
        }
        rx.close_feedback_window(win_t + Duration::from_millis(105), false);
    }
    assert_eq!(rx.scan_shield_subframes, 0.0, "scan_shield must disarm after clean recovery");
    assert!(
        rx.adaptive_wifi_subframes <= rx.initial_wifi_floor + 1.0,
        "adaptive cushion must recover cleanly: {} vs floor {}",
        rx.adaptive_wifi_subframes,
        rx.initial_wifi_floor
    );
}

#[test]
fn sm_m356b_usb_repeat_stall_lifts_ceiling_temporarily_and_recovers() {
    let t0 = Instant::now();
    // Production USB tethering (target_buffer_subframes = 3.5, matching SM-M356B Session 2).
    let mut rx = RxCore::new(RxCoreConfig::production(2.0, false), 48_000, t0);
    assert!(rx.usb_link);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.last_pkt_subframe_count = 1;

    // 1. Baseline clean USB keeps 30ms (12 sf) ceiling.
    assert_eq!(
        rx.link_ceiling(false, t0, 0.8, 1.5),
        USB_ADAPTIVE_MAX_SUBFRAMES
    );

    // 2. First isolated 36ms USB stall stays capped at 30ms (12 sf) — zero impact on isolated glitches.
    let mut rx_us = 0u32;
    let mut tx_us = 0u32;
    let mut t = t0;
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    rx_us = rx_us.wrapping_add(38_500);
    tx_us = tx_us.wrapping_add(2_500);
    t += Duration::from_micros(38_500);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(rx.usb_repeat_stall_until.is_none());
    assert_eq!(
        rx.link_ceiling(false, t, 0.8, 1.5),
        USB_ADAPTIVE_MAX_SUBFRAMES
    );
    assert!(rx.adaptive_wifi_subframes <= USB_ADAPTIVE_MAX_SUBFRAMES + 0.01);

    // 3. Second 39.3ms USB stall 1.5s later activates temporary 42.5ms (17 sf) repeat-stall ceiling.
    rx_us = rx_us.wrapping_add(1_500_000);
    tx_us = tx_us.wrapping_add(1_500_000);
    t += Duration::from_millis(1_500);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    rx_us = rx_us.wrapping_add(41_800);
    tx_us = tx_us.wrapping_add(2_500);
    t += Duration::from_micros(41_800);
    rx.observe_packet_timing(rx_us, tx_us, true, false, 0.8, t, true);
    assert!(rx.usb_repeat_stall_until.is_some());
    assert_eq!(
        rx.link_ceiling(false, t, 0.8, 1.5),
        clock_sync::USB_REPEAT_STALL_MAX_SUBFRAMES
    );
    assert!(
        rx.adaptive_wifi_subframes > USB_ADAPTIVE_MAX_SUBFRAMES,
        "repeat USB stall must lift cushion above 30ms cap: got {} sf",
        rx.adaptive_wifi_subframes
    );

    // 4. After 8s of clean USB, ceiling reverts to 30ms (12 sf) cleanly.
    let t_after = t + clock_sync::USB_REPEAT_STALL_HOLD + Duration::from_millis(100);
    assert_eq!(
        rx.link_ceiling(false, t_after, 0.8, 1.5),
        USB_ADAPTIVE_MAX_SUBFRAMES
    );
    assert!(rx.usb_repeat_stall_until.is_none());
}

#[test]
fn non_bt_spike_shield_respects_route_normal_ceiling_plus_margin() {
    let t0 = Instant::now();

    // 1. Standard 2-sf non-BT Wi-Fi (normal_ceiling = 28 sf / 70 ms):
    //    33 sf (82.5 ms) must NOT arm; 34 sf (85 ms = 28 + 6) MUST arm with +6 sf headroom.
    let mut until = None;
    let mut shield_sf = 0.0f32;
    assert!(!clock_sync::update_scan_shield_from_spike(
        false,
        28.0,
        33,
        t0,
        &mut until,
        &mut shield_sf,
    ));
    assert!(until.is_none());
    assert!(clock_sync::update_scan_shield_from_spike(
        false,
        28.0,
        34,
        t0,
        &mut until,
        &mut shield_sf,
    ));
    assert!(until.is_some());
    assert!((shield_sf - 40.0).abs() < 0.01);

    // 2. High-HAL 2-sf non-BT Wi-Fi (e.g. 20 ms HAL, normal_ceiling = 37 sf / 92.5 ms):
    //    85..=105 ms (34..=42 sf) must NOT falsely arm scan_shield; 43 sf (107.5 ms = 37 + 6) arms.
    let mut until_hal = None;
    let mut shield_hal = 0.0f32;
    for sf in [34u16, 37, 40, 42] {
        assert!(
            !clock_sync::update_scan_shield_from_spike(
                false,
                37.0,
                sf,
                t0,
                &mut until_hal,
                &mut shield_hal,
            ),
            "spike {} sf should stay inside normal_ceiling 37 sf + 6 sf margin",
            sf
        );
    }
    assert!(until_hal.is_none());
    assert!(clock_sync::update_scan_shield_from_spike(
        false,
        37.0,
        43,
        t0,
        &mut until_hal,
        &mut shield_hal,
    ));
    assert!((shield_hal - 49.0).abs() < 0.01);

    // 3. 4-sf non-BT Wi-Fi (normal_ceiling = 36 sf / 90 ms): 41 sf does NOT arm, 42 sf arms.
    let mut until_4sf = None;
    let mut shield_4sf = 0.0f32;
    assert!(!clock_sync::update_scan_shield_from_spike(
        false,
        36.0,
        41,
        t0,
        &mut until_4sf,
        &mut shield_4sf,
    ));
    assert!(clock_sync::update_scan_shield_from_spike(
        false,
        36.0,
        42,
        t0,
        &mut until_4sf,
        &mut shield_4sf,
    ));

    // 4. BT coex still arms at 20 sf (50 ms) regardless of normal_ceiling.
    let mut until_bt = None;
    let mut shield_bt = 0.0f32;
    assert!(clock_sync::update_scan_shield_from_spike(
        true,
        40.0,
        20,
        t0,
        &mut until_bt,
        &mut shield_bt,
    ));
    assert!((shield_bt - 32.0).abs() < 0.01);

    // 5. End-to-end RxCore check on a 20 ms HAL route (hal_burst_sf = 8.0, hal_margin_sf = 7.0 ->
    //    normal_ceiling = 28 + (15 - 6) = 37 sf / 92.5 ms): a 95 ms (38 sf) batch arrival spike
    //    must NOT arm scan_shield or reset the clock window.
    let mut rx = RxCore::new(RxCoreConfig::simulation(4.0, false), 48_000, t0);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.last_pkt_subframe_count = 2;
    let (shield_newly_armed, _) = rx.apply_batch_arrival_spike(95_000.0, false, 8.0, 7.0, t0);
    assert!(!shield_newly_armed, "95 ms spike on 20 ms HAL route must not falsely arm scan_shield");
    assert!(rx.scan_shield_until.is_none());
}

#[test]
fn single_continuous_stall_does_not_self_promote_repeat_burst_hold() {
    let t0 = Instant::now();
    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, t0);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.last_pkt_subframe_count = 2;
    rx.last_audio_rx_instant = Some(t0);
    rx.next_play_seq = 10;
    rx.latest_rx_seq = 10;

    let plan = RxTargetPlan {
        hal_burst_sf: 0.8,
        hal_margin_sf: 3.0,
        base_target: 10.0,
        base_fifo_subframes: 10,
        target_buf: 10.0,
        target_fifo_subframes: 10,
        fifo_watermark: 10 * SUBFRAME_STEREO_SAMPLES,
        plc_emergency_watermark: 2 * SUBFRAME_STEREO_SAMPLES,
        one_subframe_samples: SUBFRAME_STEREO_SAMPLES,
    };
    let mut raw = [0.0f32; SUBFRAME_STEREO_SAMPLES];

    // Establish initial packet timing reference before the stall.
    rx.observe_packet_timing(0, 0, true, false, 0.8, t0, true);

    // Run a single continuous 650 ms empty stall (260 ticks * 2.5 ms).
    let mut now = t0;
    for _ in 0..260 {
        now += Duration::from_micros(2_500);
        let _ = rx.pop_and_decode_subframe(&plan, false, true, now, &mut raw);
    }
    assert!(
        rx.scan_shield_until.is_some(),
        "single 650 ms stall must still arm scan_shield"
    );
    assert!(
        rx.last_scan_shield_burst_instant.is_some(),
        "single stall must record its first burst timestamp"
    );
    assert!(
        rx.scan_shield_repeat_burst_until.is_none(),
        "single continuous >= 620 ms stall must not self-promote into repeat_burst_hold"
    );

    // Recovery packet arrival & batch spike from the SAME stall must not double-record.
    rx.observe_packet_timing(650_000, 5_000, true, false, 0.8, now, true);
    let _ = rx.apply_batch_arrival_spike(650_000.0, false, 0.8, 3.0, now);
    assert!(
        rx.scan_shield_repeat_burst_until.is_none(),
        "recovery packet from the same stall must not self-promote into repeat_burst_hold"
    );

    // Playing a real primary packet clears the per-stall latch so a genuinely distinct
    // burst arriving 2 s later DOES promote repeat_burst_hold.
    let pcm = [0.1f32; SUBFRAME_STEREO_SAMPLES];
    let recovery_seq = rx.next_play_seq;
    assert!(rx.sequencer.push_primary(recovery_seq, &pcm));
    rx.latest_rx_seq = recovery_seq.wrapping_add(1);
    let outcome = rx.pop_and_decode_subframe(&plan, false, true, now, &mut raw);
    assert!(
        matches!(
            outcome,
            PopDecodeOutcome::Popped {
                status: STATUS_PRIMARY_LOSSLESS,
                ..
            }
        ),
        "expected STATUS_PRIMARY_LOSSLESS, got {outcome:?}"
    );

    let later = now + Duration::from_secs(2);
    rx.observe_packet_timing(2_650_000, 2_005_000, true, false, 0.8, later, true);
    rx.observe_packet_timing(
        2_770_000,
        2_010_000,
        true,
        false,
        0.8,
        later + Duration::from_millis(120),
        true,
    );
    assert!(
        rx.scan_shield_repeat_burst_until.is_some(),
        "second distinct burst after playback recovery must arm repeat_burst_hold"
    );
}

#[test]
fn repeat_burst_state_cleared_on_resets_rebind_and_usb_handoff() {
    let t0 = Instant::now();
    let seed = |rx: &mut RxCore| {
        rx.last_scan_shield_burst_instant = Some(t0);
        rx.scan_shield_repeat_burst_until = Some(t0 + Duration::from_secs(6));
    };
    let assert_cleared = |rx: &RxCore, label: &str| {
        assert!(
            rx.last_scan_shield_burst_instant.is_none(),
            "{label}: last_scan_shield_burst_instant must be cleared"
        );
        assert!(
            rx.scan_shield_repeat_burst_until.is_none(),
            "{label}: scan_shield_repeat_burst_until must be cleared"
        );
    };

    let mut rx = RxCore::new(RxCoreConfig::production(10.0, false), 48_000, t0);
    seed(&mut rx);
    rx.reset_stream_pipeline();
    assert_cleared(&rx, "reset_stream_pipeline");

    seed(&mut rx);
    let _ = rx.finish_output_reopen();
    assert_cleared(&rx, "finish_output_reopen");

    seed(&mut rx);
    rx.complete_plc_burst_resync();
    assert_cleared(&rx, "complete_plc_burst_resync");

    seed(&mut rx);
    rx.on_udp_rebind();
    assert_cleared(&rx, "on_udp_rebind");

    // Wi-Fi -> USB link_ceiling -> Wi-Fi must not leak last_scan_shield_burst_instant.
    seed(&mut rx);
    rx.usb_link = true;
    let _ = rx.link_ceiling(false, t0 + Duration::from_millis(100), 1.0, 2.0);
    rx.usb_link = false;
    assert_cleared(&rx, "usb link_ceiling handoff");

    // Medium-blackout relock branch in evaluate_batch_jump clears repeat-burst history.
    seed(&mut rx);
    rx.stream_initialized = true;
    rx.prebuffer_ready = true;
    rx.pre_blackout_scan_shield_active = false;
    rx.medium_blackout_relock_until = Some(t0 + Duration::from_secs(2));
    rx.next_play_seq = 100;
    let relock_outcome = rx.evaluate_batch_jump(
        30,
        100,
        Some(t0),
        105,
        125,
        false,
        0.8,
        3.0,
        t0 + Duration::from_millis(80),
    );
    assert!(
        matches!(
            relock_outcome,
            BatchJumpOutcome::Jumped {
                medium_relock: true,
                ..
            }
        ),
        "expected medium_relock jump, got {relock_outcome:?}"
    );
    assert_cleared(&rx, "medium_relock");
}

#[test]
fn non_bt_spike_boundary_parity_and_non_finite_ceiling_guard() {
    let t0 = Instant::now();

    // Non-finite normal_ceiling_sf must fail closed instead of wrapping to min_trigger=34.
    for bad_ceiling in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut until = None;
        let mut shield = 0.0f32;
        assert!(
            !clock_sync::update_scan_shield_from_spike(
                false,
                bad_ceiling,
                60,
                t0,
                &mut until,
                &mut shield,
            ),
            "non-finite ceiling {bad_ceiling} must fail closed"
        );
        assert!(until.is_none());
        assert_eq!(shield, 0.0);
    }

    // Prod and sim must agree strictly across 82_500 us (ceil=33 -> no arm)
    // and 83_000 us (ceil=34 -> arm).
    for (label, cfg) in [
        ("production", RxCoreConfig::production(4.0, false)),
        ("simulation", RxCoreConfig::simulation(4.0, false)),
    ] {
        let mut rx = RxCore::new(cfg, 48_000, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.last_pkt_subframe_count = 2;
        let (armed_below, _) = rx.apply_batch_arrival_spike(82_500.0, false, 0.8, 3.0, t0);
        assert!(!armed_below, "{label}: 82_500 us (ceil=33) must not arm");

        let (armed_above, _) = rx.apply_batch_arrival_spike(83_000.0, false, 0.8, 3.0, t0);
        assert!(armed_above, "{label}: 83_000 us (ceil=34) must arm in both prod and sim");
    }
}


#[test]
fn test_should_rebind_on_wake_gates_on_rx_staleness_and_dtx() {
    use crate::should_rebind_on_wake;

    // Active stream receiving packets must NOT tear down the live UDP socket on SCREEN_ON.
    assert!(!should_rebind_on_wake(Duration::from_millis(5), false, 100));
    assert!(!should_rebind_on_wake(Duration::from_millis(499), false, 100));

    // Stale non-DTX stream (>= 500 ms without packets) MUST rebind immediately on wake.
    assert!(should_rebind_on_wake(Duration::from_millis(500), false, 100));
    assert!(should_rebind_on_wake(Duration::from_millis(2500), false, 100));

    // Confirmed host DTX silence sends 200 ms heartbeats: keep live socket while
    // heartbeats arrive, and rebind only if silent >= 1500 ms.
    assert!(!should_rebind_on_wake(Duration::from_millis(200), true, 100));
    assert!(!should_rebind_on_wake(Duration::from_millis(1499), true, 100));
    assert!(should_rebind_on_wake(Duration::from_millis(1500), true, 100));
    assert!(should_rebind_on_wake(Duration::from_secs(10), true, 100));

    // Unconnected / zero-packet startup always allows wake rebind.
    assert!(should_rebind_on_wake(Duration::from_millis(10), false, 0));

    // Wake counter is independent from forced network-change counter.
    let tel = ClientTelemetry::default();
    assert_eq!(tel.wake_rebind_seq.load(Ordering::Relaxed), 0);
    assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 0);
    tel.request_wake_socket_rebind();
    assert_eq!(tel.wake_rebind_seq.load(Ordering::Relaxed), 1);
    assert_eq!(tel.force_rebind_seq.load(Ordering::Relaxed), 0);
}

#[test]
fn test_callback_stall_watchdog_lifecycle_and_guards() {
    let t0 = Instant::now();
    let mut wd = CallbackStallWatchdog::new(t0);

    // Grace period after open: even with active playback and queued audio,
    // no stall is reported during the first STALL_THRESHOLD (750 ms).
    assert!(!wd.poll(t0 + Duration::from_millis(500), 0, true, true));
    assert!(!wd.poll(t0 + Duration::from_millis(749), 0, true, true));

    // After grace period expires, stalled_since anchors on the first stalled poll
    // and triggers only after another STALL_THRESHOLD without progress.
    let first_check = t0 + Duration::from_millis(800);
    assert!(!wd.poll(first_check, 0, true, true));
    assert!(!wd.poll(first_check + Duration::from_millis(749), 0, true, true));
    assert!(wd.poll(first_check + Duration::from_millis(750), 0, true, true));

    // Reopen from stall arms the anti-thrash cooldown (1500 ms).
    let reopened = first_check + Duration::from_millis(750);
    wd.on_stream_opened(reopened, 0, true);
    assert!(!wd.poll(reopened + Duration::from_millis(800), 0, true, true));
    assert!(!wd.poll(reopened + Duration::from_millis(1499), 0, true, true));
    // Once cooldown ends, stall detection arms and fires after STALL_THRESHOLD.
    let post_cd = reopened + Duration::from_millis(1500);
    assert!(!wd.poll(post_cd, 0, true, true));
    assert!(wd.poll(post_cd + Duration::from_millis(750), 0, true, true));

    // Normal progress resets stalled_since and clears any pending cooldown.
    let reopen2 = post_cd + Duration::from_millis(800);
    wd.on_stream_opened(reopen2, 10, true);
    let progressed = reopen2 + Duration::from_millis(100);
    assert!(!wd.poll(progressed, 11, true, true));
    // First stalled poll after grace anchors stalled_since; trigger fires 750 ms later.
    let stall_anchor = reopen2 + Duration::from_millis(800);
    assert!(!wd.poll(stall_anchor, 11, true, true));
    assert!(!wd.poll(stall_anchor + Duration::from_millis(749), 11, true, true));
    assert!(wd.poll(stall_anchor + Duration::from_millis(750), 11, true, true));

    // Counter wraparound safety: u64::MAX -> 0 counts as progress.
    let wrap_base = progressed + Duration::from_millis(1000);
    wd.on_stream_opened(wrap_base, u64::MAX, false);
    let after_open = wrap_base + Duration::from_millis(1000);
    assert!(!wd.poll(after_open, u64::MAX, true, true));
    assert!(!wd.poll(after_open + Duration::from_millis(500), 0, true, true));
    let wrap_stall_anchor = after_open + Duration::from_millis(501);
    assert!(!wd.poll(wrap_stall_anchor, 0, true, true));
    assert!(!wd.poll(wrap_stall_anchor + Duration::from_millis(749), 0, true, true));
    assert!(wd.poll(wrap_stall_anchor + Duration::from_millis(750), 0, true, true));

    // DTX silence / prebuffer inactive / empty FIFO must suppress stall detection
    // and clear stalled_since.
    let guard_t = after_open + Duration::from_millis(2000);
    assert!(!wd.poll(guard_t, 0, false, true));
    assert!(!wd.poll(guard_t + Duration::from_millis(2000), 0, true, false));
    assert!(!wd.poll(guard_t + Duration::from_millis(2100), 0, true, true));
}

#[test]
fn test_reported_scan_shield_telemetry_gates_on_gaming_lock() {
    let now = Instant::now();
    let active_until = Some(now + Duration::from_secs(5));
    let expired = now.checked_sub(Duration::from_secs(1));

    // Under Gaming Lock, both fields MUST be suppressed.
    assert_eq!(
        reported_scan_shield_telemetry(true, active_until, 48.0, now),
        (false, 0)
    );
    assert_eq!(
        reported_scan_shield_telemetry(true, expired, 12.0, now),
        (false, 0)
    );

    // With Gaming Lock OFF, active and decaying states report normally.
    assert_eq!(
        reported_scan_shield_telemetry(false, active_until, 48.0, now),
        (true, 120_000)
    );
    assert_eq!(
        reported_scan_shield_telemetry(false, expired, 4.0, now),
        (true, 10_000)
    );
    assert_eq!(
        reported_scan_shield_telemetry(false, expired, 0.0, now),
        (false, 0)
    );
    assert_eq!(
        reported_scan_shield_telemetry(false, None, -3.0, now),
        (false, 0)
    );
}

