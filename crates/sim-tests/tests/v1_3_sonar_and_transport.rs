use std::io;
use std::net::SocketAddr;

use audioshare_protocol::sync_and_eq::{LatencySonar, SonarCalibrationSession, SonarLagEstimate};
use audioshare_protocol::transport::{MockPacketTransport, PacketTransport};
use audioshare_protocol::wire::StreamPreset;
use audioshare_sim_tests::engine_sim::{run_sim, CodecChoice, SimConfig, TransportMode};
use audioshare_sim_tests::signals::SignalKind;

const SAMPLE_RATE: u32 = 48_000;

/// Deterministic xorshift32 PRNG returning values in `[-1.0, 1.0]`.
fn next_noise(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x as f32 / u32::MAX as f32) * 2.0 - 1.0
}

fn generate_mono_delayed_chirp(
    total_len: usize,
    delay_ms: f32,
    gain: f32,
    noise_amp: f32,
    seed: u32,
) -> Vec<f32> {
    let mut chirp_stereo = [0.0f32; 240];
    LatencySonar::inject_chirp(&mut chirp_stereo);

    let delay_samples = (delay_ms * SAMPLE_RATE as f32 / 1000.0).round() as usize;
    let mut out = vec![0.0f32; total_len];
    let mut rng = seed;
    for s in &mut out {
        *s = next_noise(&mut rng) * noise_amp;
    }
    for i in 0..120 {
        let idx = delay_samples + i;
        if idx < total_len {
            out[idx] += chirp_stereo[i * 2] * gain;
        }
    }
    out
}

fn generate_stereo_delayed_chirp(
    total_frames: usize,
    delay_ms: f32,
    gain: f32,
    noise_amp: f32,
    seed: u32,
) -> Vec<f32> {
    let mono = generate_mono_delayed_chirp(total_frames, delay_ms, gain, noise_amp, seed);
    let mut stereo = Vec::with_capacity(total_frames * 2);
    for s in mono {
        stereo.push(s);
        stereo.push(s);
    }
    stereo
}

#[test]
fn sonar_mono_recovers_known_delays_with_attenuation_and_noise() {
    let cases = [
        (5.0f32, 0.80f32, 0.005f32, 0x1111_2222u32),
        (23.5f32, 0.05f32, 0.005f32, 0x3333_4444u32),
        (87.25f32, 0.05f32, 0.008f32, 0x5555_6666u32),
    ];

    for (delay_ms, gain, noise_amp, seed) in cases {
        let buf = generate_mono_delayed_chirp(12_000, delay_ms, gain, noise_amp, seed);
        let est = LatencySonar::estimate_chirp_lag_mono(&buf, SAMPLE_RATE, 0.35)
            .unwrap_or_else(|| panic!("expected chirp detection for delay_ms={delay_ms}, gain={gain}"));
        let err_ms = (est.lag_ms - delay_ms).abs();
        assert!(
            err_ms < 0.5,
            "mono delay={delay_ms} ms (gain={gain}, noise={noise_amp}): est={:.4} ms, err={:.4} ms, conf={:.3}, snr={:.2}",
            est.lag_ms,
            err_ms,
            est.confidence,
            est.snr_ratio
        );
        assert!(est.confidence >= 0.35 && est.confidence <= 1.001);
        assert!(est.snr_ratio >= 2.0);
    }
}

#[test]
fn sonar_stereo_recovers_known_delays_with_attenuation_and_noise() {
    let cases = [
        (5.0f32, 0.05f32, 0.004f32, 0x7777_8888u32),
        (23.5f32, 0.05f32, 0.005f32, 0x9999_AAAAu32),
        (87.25f32, 0.05f32, 0.006f32, 0xBBBB_CCCCu32),
    ];

    for (delay_ms, gain, noise_amp, seed) in cases {
        let buf = generate_stereo_delayed_chirp(12_000, delay_ms, gain, noise_amp, seed);
        let est = LatencySonar::estimate_chirp_lag_stereo(&buf, SAMPLE_RATE, 0.35)
            .unwrap_or_else(|| panic!("expected stereo chirp detection for delay_ms={delay_ms}, gain={gain}"));
        let err_ms = (est.lag_ms - delay_ms).abs();
        assert!(
            err_ms < 0.5,
            "stereo delay={delay_ms} ms (gain={gain}, noise={noise_amp}): est={:.4} ms, err={:.4} ms, conf={:.3}, snr={:.2}",
            est.lag_ms,
            err_ms,
            est.confidence,
            est.snr_ratio
        );
    }
}

#[test]
fn sonar_rejects_silence_dc_tone_and_click() {
    let silence = vec![0.0f32; 8_000];
    assert!(LatencySonar::estimate_chirp_lag_mono(&silence, SAMPLE_RATE, 0.35).is_none());

    let dc = vec![0.5f32; 8_000];
    assert!(LatencySonar::estimate_chirp_lag_mono(&dc, SAMPLE_RATE, 0.35).is_none());

    let tone: Vec<f32> = (0..8_000)
        .map(|i| (2.0 * std::f32::consts::PI * 5_000.0 * i as f32 / SAMPLE_RATE as f32).sin() * 0.5)
        .collect();
    assert!(LatencySonar::estimate_chirp_lag_mono(&tone, SAMPLE_RATE, 0.60).is_none());

    let mut click = vec![0.0f32; 8_000];
    click[1_000] = 0.9;
    assert!(LatencySonar::estimate_chirp_lag_mono(&click, SAMPLE_RATE, 0.35).is_none());
}

#[test]
fn sonar_calibration_session_rejects_outliers_and_clamps_trim() {
    let mut session = SonarCalibrationSession::new(0.40);
    assert!(session.calibrated_lag_ms().is_none());
    assert!(session.recommended_delay_trim_ms(0.0).is_none());

    // Low-confidence estimate should be rejected.
    assert!(!session.record_estimate(SonarLagEstimate {
        lag_samples: 100,
        lag_ms: 2.08,
        confidence: 0.20,
        snr_ratio: 5.0,
    }));

    // Good cluster around ~23.5 ms plus two strong outliers.
    let samples = [23.4f32, 23.6, 23.5, 23.45, 95.0, 2.1, 23.55];
    for &ms in &samples {
        assert!(session.record_estimate(SonarLagEstimate {
            lag_samples: (ms * 48.0) as usize,
            lag_ms: ms,
            confidence: 0.85,
            snr_ratio: 6.0,
        }));
    }

    let calibrated = session.calibrated_lag_ms().expect("calibrated median");
    assert!(
        (calibrated - 23.5).abs() < 0.2,
        "expected median near 23.5 ms after outlier rejection, got {calibrated}"
    );
    assert_eq!(session.recommended_delay_trim_ms(0.0), Some(24));
    assert_eq!(session.recommended_delay_trim_ms(100.0), Some(-50));
    assert_eq!(session.recommended_delay_trim_ms(-100.0), Some(50));
}

#[test]
fn mock_packet_transport_tx_rx_and_fault_injection() {
    let local: SocketAddr = "127.0.0.1:65530".parse().unwrap();
    let peer: SocketAddr = "192.168.1.42:50000".parse().unwrap();
    let transport = MockPacketTransport::new(local);

    assert_eq!(transport.local_addr().unwrap(), local);

    // One-shot send fault injection.
    transport.inject_next_send_error(io::ErrorKind::NetworkUnreachable);
    let err = transport.send_to(b"hello", peer).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NetworkUnreachable);
    assert_eq!(transport.sent_len(), 0);

    // Subsequent send succeeds and preserves payload + destination.
    assert_eq!(transport.send_to(b"hello", peer).unwrap(), 5);
    assert_eq!(transport.send_to(b"world!", peer).unwrap(), 6);
    assert_eq!(transport.sent_len(), 2);
    assert_eq!(transport.pop_sent(), Some((b"hello".to_vec(), peer)));
    assert_eq!(transport.pop_sent(), Some((b"world!".to_vec(), peer)));
    assert_eq!(transport.pop_sent(), None);

    // Empty RX queue returns WouldBlock.
    let mut rx_buf = [0u8; 64];
    let err = transport.recv_from(&mut rx_buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);

    // One-shot recv fault injection does not drop queued packets.
    transport.push_recv(b"ping".to_vec(), peer);
    transport.inject_next_recv_error(io::ErrorKind::ConnectionReset);
    let err = transport.recv_from(&mut rx_buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);

    let (n, from) = transport.recv_from(&mut rx_buf).unwrap();
    assert_eq!(&rx_buf[..n], b"ping");
    assert_eq!(from, peer);
}

#[test]
fn v1_3_clean_usb_and_wifi_latency_parity_holds() {
    let cases = [
        (
            "usb_1sf_lossless_clean",
            SimConfig {
                name: "v1_3_usb_1sf_lossless_clean".to_string(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::UsbClean,
                codec: CodecChoice::Lossless16,
                subframes_per_pkt: 1,
                duration_sec: 4.0,
                stream_preset: StreamPreset::Balanced,
                ..SimConfig::default()
            },
        ),
        (
            "wifi_2sf_lossless_clean",
            SimConfig {
                name: "v1_3_wifi_2sf_lossless_clean".to_string(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiClean,
                codec: CodecChoice::Lossless16,
                subframes_per_pkt: 2,
                duration_sec: 4.0,
                stream_preset: StreamPreset::Balanced,
                ..SimConfig::default()
            },
        ),
    ];

    for (label, cfg) in cases {
        let r = run_sim(&cfg).report;
        assert_eq!(r.counters.xruns, 0, "{label}: unexpected xruns");
        assert_eq!(r.counters.resync_stops, 0, "{label}: unexpected resync_stops");
        assert_eq!(r.counters.plc_frames, 0, "{label}: unexpected plc_frames");
        assert!(
            r.latency.p50_ms <= 16.0,
            "{label}: lat_p50_ms={:.2} exceeded 16.0 ms ceiling",
            r.latency.p50_ms
        );
        assert!(
            r.snr_db >= 50.0,
            "{label}: snr_db={:.2} fell below 50.0 dB floor",
            r.snr_db
        );
    }
}

#[test]
fn v1_3_gaming_mode_keeps_low_latency_envelope() {
    let cfg = SimConfig {
        name: "v1_3_gaming_wifi_moderate".to_string(),
        signal: SignalKind::MusicLike,
        transport: TransportMode::WifiModerate,
        codec: CodecChoice::SmartAuto,
        duration_sec: 4.0,
        stream_preset: StreamPreset::Gaming,
        ..SimConfig::default()
    };

    let r = run_sim(&cfg).report;
    assert_eq!(r.counters.xruns, 0, "gaming_wifi_moderate: unexpected xruns");
    assert_eq!(
        r.counters.resync_stops, 0,
        "gaming_wifi_moderate: unexpected resync_stops"
    );
    assert!(
        r.latency.p50_ms <= 36.0,
        "gaming_wifi_moderate: lat_p50_ms={:.2} exceeded 36.0 ms ceiling",
        r.latency.p50_ms
    );
    assert!(
        r.snr_db >= 40.0,
        "gaming_wifi_moderate: snr_db={:.2} fell below 40.0 dB floor",
        r.snr_db
    );
}

