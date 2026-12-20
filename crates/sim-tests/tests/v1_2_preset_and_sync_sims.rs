//! Pass 9 (`P9-SIMS`) loopback integration simulations for `StreamPreset`
//! (`Balanced` / `Gaming` / `Audiophile`) live switching and multi-client
//! `ASULHST3` contention, mute/unmute resync, and mid-session PIN swap.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use audioshare_client_engine::{ClientConfig, ClientEngine};
use audioshare_host_engine::{HostConfig, HostEngine};
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::wire::{CodecMode, StreamPreset};

fn start_test_host() -> (HostEngine, u16) {
    for _ in 0..32 {
        let probe = UdpSocket::bind("127.0.0.1:0").expect("bind probe UDP socket");
        let port = probe.local_addr().expect("probe local addr").port();
        drop(probe);
        let config = HostConfig {
            bind_port: port,
            use_test_tone: true,
            subframes_per_packet: 1,
            enable_smart_dtx: false,
        };
        if let Ok(engine) = HostEngine::start(config, vec![]) {
            engine.telemetry.prefer_opus.store(true, Ordering::Relaxed);
            return (engine, port);
        }
    }
    panic!("no free UDP port for test host");
}

fn connect_loopback_client(port: u16) -> ClientEngine {
    ClientEngine::connect(ClientConfig {
        server_addr: SocketAddr::from(([127, 0, 0, 1], port)),
        target_buffer_subframes: 4.0,
        preamp_gain_db: 0.0,
        dolby_effects: false,
    })
    .expect("connect loopback ClientEngine")
}

fn apply_host_preset(host: &HostEngine, preset: StreamPreset) {
    host.telemetry
        .stream_preset
        .store(preset.as_u8(), Ordering::Relaxed);
    host.telemetry
        .quality_profile
        .store(preset.default_quality_profile() as u8, Ordering::Relaxed);
    host.telemetry
        .host_gaming_lock
        .store(preset.enables_gaming_lock(), Ordering::Relaxed);
}

fn unpack_host_synced_state(packed: u64) -> (StreamPreset, QualityProfile, bool, u16) {
    let preset = StreamPreset::from_u8((packed & 0x0F) as u8);
    let profile = QualityProfile::from_u8(((packed >> 4) & 0x0F) as u8);
    let gaming_lock = ((packed >> 12) & 0x01) != 0;
    let rev = (packed >> 16) as u16;
    (preset, profile, gaming_lock, rev)
}

fn wait_until<F>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

#[test]
fn sim_audiophile_preset_and_live_preset_switching() {
    let (mut host, port) = start_test_host();
    let mut client = connect_loopback_client(port);

    // Wait for initial handshake, audio stream, and initial ASULHST3 sync in Balanced.
    assert!(
        wait_until(Duration::from_millis(1500), || {
            host.telemetry.active_clients_count.load(Ordering::Relaxed) >= 1
                && client.telemetry.packets_received.load(Ordering::Relaxed) > 0
                && client
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire)
                    != 0
        }),
        "client failed to connect and receive initial ASULHST3 state (port={}, clients={}, cli_pkts_rx={}, packed={:#x})",
        port,
        host.telemetry.active_clients_count.load(Ordering::Relaxed),
        client.telemetry.packets_received.load(Ordering::Relaxed),
        client.telemetry.host_synced_state_packed.load(Ordering::Acquire)
    );

    let (init_preset, _init_profile, init_gaming_lock, mut last_rev) = unpack_host_synced_state(
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    assert_eq!(init_preset, StreamPreset::Balanced);
    assert!(!init_gaming_lock);
    assert!(last_rev >= 1, "initial ASULHST3 revision must be >= 1");
    assert!(!host.telemetry.host_gaming_lock.load(Ordering::Relaxed));
    assert!(!client.telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed));

    // Phase 1 -> 2: Balanced -> Gaming.
    apply_host_preset(&host, StreamPreset::Gaming);
    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (preset, _qp, lock, rev) = unpack_host_synced_state(
                client
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            let host_codec =
                CodecMode::from_u8(host.telemetry.active_codec_mode.load(Ordering::Relaxed));
            let client_codec =
                CodecMode::from_u8(client.telemetry.codec_mode.load(Ordering::Relaxed));
            preset == StreamPreset::Gaming
                && lock
                && rev > last_rev
                && host.telemetry.host_gaming_lock.load(Ordering::Relaxed)
                && client.telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed)
                && host_codec == Some(CodecMode::OpusRld)
                && client_codec == Some(CodecMode::OpusRld)
        }),
        "Gaming phase failed to engage host_gaming_lock + OpusRld (host_codec={:?}, client_codec={:?}, packed={:#x})",
        CodecMode::from_u8(host.telemetry.active_codec_mode.load(Ordering::Relaxed)),
        CodecMode::from_u8(client.telemetry.codec_mode.load(Ordering::Relaxed)),
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    let (_, _, _, gaming_rev) = unpack_host_synced_state(
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    assert!(
        gaming_rev > last_rev,
        "ASULHST3 revision must advance monotonically on Gaming switch ({gaming_rev} <= {last_rev})"
    );
    last_rev = gaming_rev;

    // Phase 2 -> 3: Gaming -> Audiophile.
    apply_host_preset(&host, StreamPreset::Audiophile);
    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (preset, qp, lock, rev) = unpack_host_synced_state(
                client
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            let host_qp =
                QualityProfile::from_u8(host.telemetry.quality_profile.load(Ordering::Relaxed));
            let host_codec =
                CodecMode::from_u8(host.telemetry.active_codec_mode.load(Ordering::Relaxed));
            let client_codec =
                CodecMode::from_u8(client.telemetry.codec_mode.load(Ordering::Relaxed));
            preset == StreamPreset::Audiophile
                && qp == QualityProfile::StudioLossless
                && !lock
                && rev > last_rev
                && host_qp == QualityProfile::StudioLossless
                && host_codec == Some(CodecMode::StudioLosslessLpc)
                && client_codec == Some(CodecMode::StudioLosslessLpc)
                && !client.telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed)
        }),
        "Audiophile phase failed to engage StudioLossless / StudioLosslessLpc with gaming_mode_hard_lock=false \
         (host_qp={:?}, host_codec={:?}, client_codec={:?}, client_lock={})",
        QualityProfile::from_u8(host.telemetry.quality_profile.load(Ordering::Relaxed)),
        CodecMode::from_u8(host.telemetry.active_codec_mode.load(Ordering::Relaxed)),
        CodecMode::from_u8(client.telemetry.codec_mode.load(Ordering::Relaxed)),
        client.telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed),
    );
    let (_, _, _, audiophile_rev) = unpack_host_synced_state(
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    assert!(
        audiophile_rev > last_rev,
        "ASULHST3 revision must advance monotonically on Audiophile switch ({audiophile_rev} <= {last_rev})"
    );
    assert_eq!(
        client.telemetry.stream_resyncs.load(Ordering::Relaxed),
        0,
        "Audiophile live preset transition must produce zero stream_resyncs"
    );
    last_rev = audiophile_rev;

    // Phase 3 -> 4: Audiophile -> Balanced.
    apply_host_preset(&host, StreamPreset::Balanced);
    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (preset, qp, lock, rev) = unpack_host_synced_state(
                client
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            preset == StreamPreset::Balanced
                && qp == QualityProfile::SmartAuto
                && !lock
                && rev > last_rev
                && !host.telemetry.host_gaming_lock.load(Ordering::Relaxed)
                && !host.telemetry.client_gaming_lock.load(Ordering::Relaxed)
                && !client.telemetry.gaming_mode_hard_lock.load(Ordering::Relaxed)
        }),
        "Balanced return failed to clear host_gaming_lock/client_gaming_lock \
         (host_lock={}, client_lock={}, packed={:#x})",
        host.telemetry.host_gaming_lock.load(Ordering::Relaxed),
        host.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    let (_, _, _, balanced_rev) = unpack_host_synced_state(
        client
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    assert!(
        balanced_rev > last_rev,
        "ASULHST3 revision must advance monotonically on Balanced return ({balanced_rev} <= {last_rev})"
    );
    assert_eq!(
        client.telemetry.stream_resyncs.load(Ordering::Relaxed),
        0,
        "full Balanced->Gaming->Audiophile->Balanced cycle must incur zero stream_resyncs"
    );

    client.stop();
    host.stop();
}

#[test]
fn sim_multi_client_asulhst3_contention_pin_and_mute_sync() {
    let (mut host, port) = start_test_host();

    // Connect client_a first so we can capture its exact SocketAddr deterministically.
    let mut client_a = connect_loopback_client(port);
    assert!(
        wait_until(Duration::from_millis(2500), || {
            host.connected_clients().len() == 1
                && client_a
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire)
                    != 0
        }),
        "client_a failed to register with host (clients={}, pkts_rx={}, packed={:#x})",
        host.connected_clients().len(),
        client_a.telemetry.packets_received.load(Ordering::Relaxed),
        client_a
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );
    let addr_a = host.connected_clients()[0].addr;

    // Connect client_b second and wait for both peers to receive initial ASULHST3.
    let mut client_b = connect_loopback_client(port);
    assert!(
        wait_until(Duration::from_millis(2500), || {
            host.connected_clients().len() == 2
                && client_b
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire)
                    != 0
        }),
        "client_b failed to register with host (clients={}, pkts_rx={}, packed={:#x})",
        host.connected_clients().len(),
        client_b.telemetry.packets_received.load(Ordering::Relaxed),
        client_b
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );

    // Wait past the host's 2 s `JOIN_PROFILE_OVERRIDE_GRACE` window so both
    // loopback peers can issue remote preset/profile commands.
    std::thread::sleep(Duration::from_millis(2100));

    // (a) client_a requests Gaming -> both converge to Gaming;
    //     client_b sends QualityProfile::StudioLossless -> host clears host_gaming_lock
    //     and peer gaming_lock and both converge to Audiophile.
    client_a.set_stream_preset(StreamPreset::Gaming);
    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (pa, _, la, _) = unpack_host_synced_state(
                client_a
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            let (pb, _, lb, _) = unpack_host_synced_state(
                client_b
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            host.telemetry.host_gaming_lock.load(Ordering::Relaxed)
                && StreamPreset::from_u8(host.telemetry.stream_preset.load(Ordering::Relaxed))
                    == StreamPreset::Gaming
                && pa == StreamPreset::Gaming
                && la
                && pb == StreamPreset::Gaming
                && lb
        }),
        "both clients failed to converge to Gaming after client_a requested Gaming"
    );

    // Legacy QualityProfile command (`1..=5`, so StudioLossless = 1 + 1 = 2).
    client_b
        .telemetry
        .pending_media_command
        .store(QualityProfile::StudioLossless as u8 + 1, Ordering::Release);
    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (pa, qpa, la, _) = unpack_host_synced_state(
                client_a
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            let (pb, qpb, lb, _) = unpack_host_synced_state(
                client_b
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            !host.telemetry.host_gaming_lock.load(Ordering::Relaxed)
                && !host.telemetry.client_gaming_lock.load(Ordering::Relaxed)
                && StreamPreset::from_u8(host.telemetry.stream_preset.load(Ordering::Relaxed))
                    == StreamPreset::Audiophile
                && QualityProfile::from_u8(host.telemetry.quality_profile.load(Ordering::Relaxed))
                    == QualityProfile::StudioLossless
                && pa == StreamPreset::Audiophile
                && qpa == QualityProfile::StudioLossless
                && !la
                && !client_a
                    .telemetry
                    .gaming_mode_hard_lock
                    .load(Ordering::Relaxed)
                && pb == StreamPreset::Audiophile
                && qpb == QualityProfile::StudioLossless
                && !lb
                && !client_b
                    .telemetry
                    .gaming_mode_hard_lock
                    .load(Ordering::Relaxed)
        }),
        "client_b QualityProfile::StudioLossless failed to clear host/peer gaming_lock and converge both peers to Audiophile \
         (host_lock={}, client_lock={}, host_preset={:?}, a_packed={:#x}, b_packed={:#x})",
        host.telemetry.host_gaming_lock.load(Ordering::Relaxed),
        host.telemetry.client_gaming_lock.load(Ordering::Relaxed),
        StreamPreset::from_u8(host.telemetry.stream_preset.load(Ordering::Relaxed)),
        client_a
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
        client_b
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );

    // (b) Host mutes client_a, switches preset to Gaming, waits 150 ms, unmutes client_a
    //     -> client_a must converge to Gaming within 500 ms.
    host.set_client_muted(addr_a, true);
    apply_host_preset(&host, StreamPreset::Gaming);
    std::thread::sleep(Duration::from_millis(150));

    assert!(
        wait_until(Duration::from_millis(500), || {
            let (pb, _, lb, _) = unpack_host_synced_state(
                client_b
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            pb == StreamPreset::Gaming && lb
        }),
        "unmuted client_b should already have converged to Gaming"
    );

    host.set_client_muted(addr_a, false);
    assert!(
        wait_until(Duration::from_millis(500), || {
            let (pa, _, la, _) = unpack_host_synced_state(
                client_a
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            pa == StreamPreset::Gaming
                && la
                && StreamPreset::from_u8(client_a.telemetry.latency_preset.load(Ordering::Relaxed))
                    == StreamPreset::Gaming
                && client_a
                    .telemetry
                    .gaming_mode_hard_lock
                    .load(Ordering::Relaxed)
        }),
        "client_a failed to converge to Gaming within 500 ms after unmute (a_packed={:#x})",
        client_a
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );

    // (c) Mid-session PIN swap: host sets PIN "4829" and switches preset to Balanced;
    //     within 300 ms both clients set PIN "4829" -> both converge to Balanced.
    host.set_encryption_pin(Some("4829"));
    apply_host_preset(&host, StreamPreset::Balanced);
    std::thread::sleep(Duration::from_millis(100));
    client_a.set_encryption_pin(Some("4829"));
    client_b.set_encryption_pin(Some("4829"));

    assert!(
        wait_until(Duration::from_millis(1500), || {
            let (pa, _, la, _) = unpack_host_synced_state(
                client_a
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            let (pb, _, lb, _) = unpack_host_synced_state(
                client_b
                    .telemetry
                    .host_synced_state_packed
                    .load(Ordering::Acquire),
            );
            pa == StreamPreset::Balanced
                && !la
                && !client_a
                    .telemetry
                    .gaming_mode_hard_lock
                    .load(Ordering::Relaxed)
                && pb == StreamPreset::Balanced
                && !lb
                && !client_b
                    .telemetry
                    .gaming_mode_hard_lock
                    .load(Ordering::Relaxed)
        }),
        "clients failed to converge to Balanced after mid-session PIN swap \
         (a_packed={:#x}, b_packed={:#x})",
        client_a
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
        client_b
            .telemetry
            .host_synced_state_packed
            .load(Ordering::Acquire),
    );

    client_a.stop();
    client_b.stop();
    host.stop();
}
