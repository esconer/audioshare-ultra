use audioshare_host_engine::{
    ConnectedClient, MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS,
};

use super::state::*;
use super::vbcable::VbCableOnboardingState;
use super::*;

#[test]
fn test_lipsync_hysteresis() {
    assert!(!should_apply_lipsync(0, 0));
    assert!(!should_apply_lipsync(50, 50));
    assert!(
        should_apply_lipsync(5, 0),
        "the first non-zero report must apply"
    );
    assert!(
        should_apply_lipsync(50, 0),
        "the first report after startup must apply"
    );
    assert!(!should_apply_lipsync(55, 50));
    assert!(!should_apply_lipsync(59, 50));
    assert!(should_apply_lipsync(60, 50));
    assert!(
        should_apply_lipsync(0, 50),
        "returning to zero must always apply"
    );
    assert!(
        should_apply_lipsync(5, 60),
        "a large downward change must apply"
    );
}

#[test]
fn test_lipsync_toggle_off_clears_applied_offset() {
    // Enabled: feed the first BT report through, then apply only changes
    // that pass the hysteresis filter.
    assert_eq!(lipsync_offset_to_apply(true, 145, 0), Some(145));
    assert_eq!(lipsync_offset_to_apply(true, 150, 145), None);
    assert_eq!(lipsync_offset_to_apply(true, 160, 145), Some(160));

    // Disabled after a 160 ms offset was applied: the sink must be reset
    // instead of keeping audio 160 ms behind the video forever.
    assert_eq!(lipsync_offset_to_apply(false, 160, 160), Some(0));
    // ... and the reset happens exactly once.
    assert_eq!(lipsync_offset_to_apply(false, 160, 0), None);
    // Disabled before anything was applied: nothing to do.
    assert_eq!(lipsync_offset_to_apply(false, 145, 0), None);
}

#[test]
fn test_format_windows_bt_lipsync_hint() {
    assert_eq!(format_windows_bt_lipsync_hint(0), None);
    let hint = format_windows_bt_lipsync_hint(245).expect("non-zero delay produces hint");
    assert!(hint.contains("-245 ms"), "unexpected hint: {hint}");
    assert!(
        hint.contains(
            "Enable Earbud Gaming / Low-Latency Mode or LE Audio (LC3) to reduce browser lag to ~40-60 ms."
        ),
        "missing low-latency/LC3 tip: {hint}"
    );
}

#[test]
fn test_qr_iface_defaults_to_wifi_and_keeps_manual_choice() {
    let usb = NetworkInterfaceInfo {
        name: "enp0s20f0u1".into(),
        ip: "192.168.42.100".parse().unwrap(),
        is_usb_tethering: true,
    };
    let eth = NetworkInterfaceInfo {
        name: "enp3s0".into(),
        ip: "192.168.1.10".parse().unwrap(),
        is_usb_tethering: false,
    };
    let wifi = NetworkInterfaceInfo {
        name: "wlp2s0".into(),
        ip: "192.168.1.20".parse().unwrap(),
        is_usb_tethering: false,
    };
    // list_valid_host_interfaces() sorts USB first; the QR code must not
    // default to that unreachable RNDIS address.
    let interfaces = vec![usb.clone(), eth, wifi];
    assert_eq!(default_qr_iface_index(&interfaces), 1);
    // An operator selection survives a refresh, but a vanished index falls
    // back to the Wi-Fi/LAN default.
    assert_eq!(refreshed_qr_iface_index(&interfaces, 2), 2);
    assert_eq!(refreshed_qr_iface_index(&interfaces, 99), 1);
    assert_eq!(default_qr_iface_index(&[usb]), 0);
    assert_eq!(default_qr_iface_index(&[]), 0);
}

#[test]
fn test_desktop_config_string_parser() {
    let mut app = AudioShareApp::test_instance();
    let config_sample = "\
dark_mode=false
minimize_on_close=true
autostart_stream_on_launch=true
os_boot_autostart=false
hotspot_ssid=AudioShare_Direct
hotspot_pass=pass1234
quality_profile=4
prefer_opus=true
target_bitrate_kbps=320
usb_low_latency_pacing=true
enable_smart_dtx=false
enable_virtual_speaker=true
auto_bt_video_lipsync=true
host_master_volume=75
enable_pin_encryption=true
pairing_pin=9999
manual_server_ip=192.168.1.50:65530
preamp_gain_db=6.5
eq_bass_db=3.0
eq_presence_db=-2.0
eq_treble_db=4.5
channel_role=1
binaural_crossfeed=true
night_mode_drc=true
latency_debug=true
gaming_hard_lock=true
enable_group_sync=false
group_sync_trim_ms=45
phone_rx_mode=1
";
    app.parse_config_string(config_sample);
    assert!(!app.dark_mode);
    assert!(app.minimize_on_close);
    assert!(app.autostart_stream_on_launch);
    assert!(!app.os_boot_autostart);
    assert_eq!(app.hotspot_ssid, "AudioShare_Direct");
    assert_eq!(app.hotspot_pass, "pass1234");
    assert_eq!(app.quality_profile, QualityProfile::StudioLossless24Bit);
    assert!(app.prefer_opus);
    assert_eq!(app.target_bitrate_kbps, 320);
    assert!(app.usb_low_latency_pacing);
    assert!(!app.enable_smart_dtx);
    assert!(app.enable_virtual_speaker);
    assert!(!app.enable_group_sync);
    assert_eq!(app.group_sync_trim_ms, 45);
    assert_eq!(app.host_master_volume, 75);
    assert!(app.enable_pin_encryption);
    assert_eq!(app.pairing_pin, "9999");
    assert_eq!(app.manual_server_ip, "192.168.1.50:65530");
    assert!((app.preamp_gain_db - 6.5).abs() < 1e-4);
    assert!((app.eq_bass_db - 3.0).abs() < 1e-4);
    assert!((app.eq_presence_db - (-2.0)).abs() < 1e-4);
    assert!((app.eq_treble_db - 4.5).abs() < 1e-4);
    assert_eq!(app.channel_role, ChannelRole::LeftMono);
    assert!(app.binaural_crossfeed);
    assert!(app.night_mode_drc);
    assert!(!app.latency_debug);
    assert!(app.gaming_hard_lock);
    assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
}

#[test]
fn test_prefer_opus_config_always_migrates_to_true() {
    let mut app = AudioShareApp::test_instance();
    // Legacy VBR opt-outs and arbitrary values must all migrate to Opus:
    // Pure-Rust VBR is no longer a user-selectable codec backend.
    app.parse_config_string("prefer_opus=false\n");
    assert!(app.prefer_opus);
    app.parse_config_string("prefer_opus=1\n");
    assert!(app.prefer_opus);
    app.parse_config_string("prefer_opus=anything\n");
    assert!(app.prefer_opus);
    app.parse_config_string("prefer_opus=\n");
    assert!(app.prefer_opus);
}

#[test]
fn test_desktop_config_string_parser_bitrate_clamping() {
    let mut app = AudioShareApp::test_instance();
    // Lower bound clamp (min 96)
    app.parse_config_string("target_bitrate_kbps=32\n");
    assert_eq!(app.target_bitrate_kbps, 96);

    // Upper bound clamp (max 320)
    app.parse_config_string("target_bitrate_kbps=1000\n");
    assert_eq!(app.target_bitrate_kbps, 510);

    // Within range
    app.parse_config_string("target_bitrate_kbps=160\n");
    assert_eq!(app.target_bitrate_kbps, 160);
}

#[test]
fn test_app_selection_pid_retention_across_refresh() {
    let app1 = AudioAppEntry {
        id: 1,
        pid: 1001,
        name: "Browser".into(),
    };
    let app2 = AudioAppEntry {
        id: 2,
        pid: 2002,
        name: "Music Player".into(),
    };
    let app3 = AudioAppEntry {
        id: 3,
        pid: 3003,
        name: "Game".into(),
    };

    let audio_apps_initial = [app1.clone(), app2.clone(), app3.clone()];
    // Select app2 (index 1, PID 2002)
    let selected_app_idx = Some(1);
    let prev_pid = selected_app_idx.and_then(|idx| audio_apps_initial.get(idx).map(|a| a.pid));
    assert_eq!(prev_pid, Some(2002));

    // After refresh, Browser (app1) closed, and a new app (Chat) opened before Music Player
    let app_chat = AudioAppEntry {
        id: 4,
        pid: 4004,
        name: "Chat".into(),
    };
    let audio_apps_refreshed = [app_chat, app2.clone(), app3.clone()];

    // With PID-based preservation:
    let new_selected_idx = prev_pid.and_then(|pid| {
        audio_apps_refreshed.iter().position(|a| a.pid == pid)
    });
    assert_eq!(new_selected_idx, Some(1)); // Still points to Music Player (PID 2002)

    // Now test when Music Player (PID 2002) exits entirely
    let audio_apps_closed = [app3.clone()];
    let closed_selected_idx = prev_pid.and_then(|pid| {
        audio_apps_closed.iter().position(|a| a.pid == pid)
    });
    assert_eq!(closed_selected_idx, None);
}

#[test]
fn test_pairing_pin_effective_resolution() {
    fn effective_pin(enabled: bool, pin: &str) -> Option<&str> {
        if enabled && !pin.trim().is_empty() {
            Some(pin)
        } else {
            None
        }
    }

    assert_eq!(effective_pin(true, "1234"), Some("1234"));
    assert_eq!(effective_pin(true, "  "), None);
    assert_eq!(effective_pin(true, ""), None);
    assert_eq!(effective_pin(false, "1234"), None);
    assert_eq!(effective_pin(false, ""), None);
}

#[test]
fn test_effective_client_pin_respects_open_host_flag() {
    // Discovered open host (use_pin = false) ignores local host PIN encryption.
    assert_eq!(effective_client_pin(false, true, "482910"), None);
    // Encrypted host or manual IP with encryption ON uses trimmed PIN.
    assert_eq!(effective_client_pin(true, true, " 482910 "), Some("482910"));
    assert_eq!(effective_client_pin(true, false, "482910"), None);
    assert_eq!(effective_client_pin(true, true, "   "), None);
}

fn icon_pixel(icon: &egui::IconData, x: usize, y: usize) -> [u8; 4] {
    let idx = (y * icon.width as usize + x) * 4;
    [
        icon.rgba[idx],
        icon.rgba[idx + 1],
        icon.rgba[idx + 2],
        icon.rgba[idx + 3],
    ]
}

#[test]
fn test_window_icon_dimensions_and_corners() {
    let icon = build_studio_window_icon();
    assert_eq!(icon.width, 64);
    assert_eq!(icon.height, 64);
    assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63)] {
        assert_eq!(
            icon_pixel(&icon, x, y)[3],
            0,
            "corner ({x},{y}) must be transparent"
        );
    }
}

#[test]
fn test_window_icon_center_bar_is_white() {
    let icon = build_studio_window_icon();
    let p = icon_pixel(&icon, 32, 32);
    assert_eq!(p[3], 255);
    assert!(
        p[0] > 240 && p[1] > 240 && p[2] > 240,
        "center lossless bar must be white, got {p:?}"
    );
}

#[test]
fn test_window_icon_arcs_use_cyan_and_emerald_brand_colors() {
    let icon = build_studio_window_icon();
    let left = icon_pixel(&icon, 10, 32);
    assert_eq!(left[3], 255);
    assert!(
        left[2] > 220 && left[1] > 130,
        "left transmission arc must stay cyan/blue, got {left:?}"
    );
    let right = icon_pixel(&icon, 54, 32);
    assert_eq!(right[3], 255);
    assert!(
        right[1] > 130 && right[1] > right[2],
        "right receiver arc must stay emerald, got {right:?}"
    );
}

#[test]
fn test_window_icon_stereo_bars_use_brand_colors() {
    let icon = build_studio_window_icon();
    let left = icon_pixel(&icon, 26, 32);
    assert!(
        left[2] > 220 && left[1] > 150,
        "left bar must be cyan, got {left:?}"
    );
    let right = icon_pixel(&icon, 38, 32);
    assert!(
        right[1] > 180 && right[2] < 190,
        "right bar must be emerald, got {right:?}"
    );
}

#[test]
fn test_parse_config_disables_encryption_when_pin_empty() {
    let mut app = AudioShareApp::test_instance();
    app.parse_config_string("enable_pin_encryption=true
pairing_pin=   
");
    assert!(!app.enable_pin_encryption);
    assert!(app.pairing_pin.is_empty());

    app.parse_config_string("enable_pin_encryption=true
pairing_pin=482910
");
    assert!(app.enable_pin_encryption);
    assert_eq!(app.pairing_pin, "482910");
}

#[test]
fn test_build_client_startup_options_seeds_all_dsp_and_gaming_lock() {
    let mut app = AudioShareApp::test_instance();
    app.eq_bass_db = 3.5;
    app.eq_presence_db = -1.5;
    app.eq_treble_db = 2.0;
    app.channel_role = ChannelRole::RightMono;
    app.binaural_crossfeed = true;
    app.night_mode_drc = true;
    app.gaming_hard_lock = true;

    let opts = app.build_client_startup_options();
    assert_eq!(opts.eq_bass_db_tenths, 35);
    assert_eq!(opts.eq_presence_db_tenths, -15);
    assert_eq!(opts.eq_treble_db_tenths, 20);
    assert_eq!(opts.channel_role, ChannelRole::RightMono as u8);
    assert!(opts.enable_binaural_crossfeed);
    assert!(opts.enable_night_mode);
    // Host-authoritative connect: stale local gaming_hard_lock must not be pushed on join.
    assert!(!opts.gaming_mode_hard_lock);
}

#[test]
fn test_window_icon_opaque_pixels_are_never_black() {
    let icon = build_studio_window_icon();
    for (i, chunk) in icon.rgba.as_chunks::<4>().0.iter().enumerate() {
        if chunk[3] > 0 {
            assert!(
                chunk[0] > 0 || chunk[1] > 0 || chunk[2] > 0,
                "opaque black pixel at index {i}"
            );
        }
    }
}

#[test]
fn test_bg_task_state_machine_clears_busy_flags_and_updates_status() {
    let mut app = AudioShareApp::test_instance();
    app.audio_apps = vec![
        AudioAppEntry { id: 10, pid: 1001, name: "Firefox".into() },
        AudioAppEntry { id: 20, pid: 2002, name: "Spotify".into() },
    ];

    // 1. Firewall task completion clears busy flag and raises toast.
    app.firewall_task_in_flight = true;
    assert!(app.has_bg_task_in_flight());
    assert!(!app.apply_bg_task_result(BgTaskResult::Firewall {
        msg: "Firewall rules applied".into(),
        firewall_ok: true,
    }));
    assert!(!app.firewall_task_in_flight);
    assert_eq!(
        app.toast.as_ref().map(|(m, _)| m.as_str()),
        Some("Firewall rules applied")
    );

    // 2. Hotspot start error clears busy flag without marking active.
    app.hotspot_task_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::HotspotStart {
        result: Err("No 5GHz adapter".into()),
    }));
    assert!(!app.hotspot_task_in_flight);
    assert!(!app.direct_hotspot_active);
    assert!(app.hotspot_status.contains("No 5GHz adapter"));

    // 3. Per-app route completion selects app and clears busy flag.
    app.app_route_task_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::AppRoute {
        session_gen: app.app_route_session_gen,
        app_id: 20,
        app_pid: 2002,
        result: Ok("Isolated Spotify".into()),
    }));
    assert!(!app.app_route_task_in_flight);
    assert_eq!(app.selected_app_idx, Some(1));
    assert_eq!(app.app_route_status, "Isolated Spotify");

    // 4. Per-app route failure preserves previous selection and clears busy flag.
    app.app_route_task_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::AppRoute {
        session_gen: app.app_route_session_gen,
        app_id: 10,
        app_pid: 1001,
        result: Err("pactl failed".into()),
    }));
    assert!(!app.app_route_task_in_flight);
    assert_eq!(app.selected_app_idx, Some(1));
    assert_eq!(app.app_route_status, "pactl failed");

    // 5. App restore completion clears busy flag and updates status.
    app.app_route_task_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::AppRestore {
        msg: "Capturing Full System Audio".into(),
    }));
    assert!(!app.app_route_task_in_flight);
    assert_eq!(app.app_route_status, "Capturing Full System Audio");

    // 6. Phone mic start failure restores fallback mode and clears busy flag.
    app.phone_mic_task_in_flight = true;
    app.phone_rx_mode = PhoneRxRoutingMode::VirtualMicForCalls;
    assert!(!app.apply_bg_task_result(BgTaskResult::PhoneMicStart {
        requested_mode: PhoneRxRoutingMode::VirtualMicForCalls,
        fallback_mode: PhoneRxRoutingMode::PlayOnPcSpeakers,
        result: Err("Audio device busy".into()),
    }));
    assert!(!app.phone_mic_task_in_flight);
    assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
    assert!(app.phone_rx_status.contains("Audio device busy"));

    // 7. Phone mic stop clears busy flag and updates status.
    app.phone_mic_task_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::PhoneMicStop));
    assert!(!app.phone_mic_task_in_flight);
    assert_eq!(app.phone_rx_status, "Phone receiver stopped.");
    assert!(!app.has_bg_task_in_flight());
}

#[test]
fn test_bg_task_audio_apps_refresh_requests_restore_when_selected_app_exits() {
    let mut app = AudioShareApp::test_instance();
    app.audio_apps = vec![
        AudioAppEntry { id: 1, pid: 101, name: "Browser".into() },
        AudioAppEntry { id: 2, pid: 202, name: "Player".into() },
    ];
    app.selected_app_idx = Some(1);
    app.audio_apps_task_in_flight = true;

    // Player (id 2, pid 202) exited -> apply_bg_task_result must clear busy
    // flag, clear selected_app_idx, and return true so caller dispatches
    // non-blocking restore instead of blocking inline.
    let needs_restore = app.apply_bg_task_result(BgTaskResult::AudioApps {
        apps: vec![AudioAppEntry { id: 1, pid: 101, name: "Browser".into() }],
    });
    assert!(!app.audio_apps_task_in_flight);
    assert_eq!(app.selected_app_idx, None);
    assert!(needs_restore);
}

#[test]
fn test_shutdown_resources_clears_busy_flags_and_is_idempotent() {
    let mut app = AudioShareApp::test_instance();
    app.firewall_task_in_flight = true;
    app.audio_apps_task_in_flight = true;
    app.app_route_task_in_flight = true;
    app.phone_mic_task_in_flight = true;
    assert!(app.has_bg_task_in_flight());

    app.shutdown_resources();
    assert!(app.shutdown_requested.load(Ordering::Acquire));
    assert!(!app.has_bg_task_in_flight());

    // Calling shutdown_resources again (e.g. Drop after on_exit) is a no-op.
    app.shutdown_resources();
    assert!(app.shutdown_requested.load(Ordering::Acquire));
    assert!(!app.has_bg_task_in_flight());
}

#[test]
fn test_status_banners_distinguish_pin_and_hardware_delay_from_wifi() {
    // Host hardware / Bluetooth delay banners
    assert_eq!(format_host_hardware_delay_banner(0, 0, 0, true, true), None);
    let bt_linux = format_host_hardware_delay_banner(180, 180, 195, true, true)
        .expect("BT delay > 40ms must show banner");
    assert!(bt_linux.contains("180 ms"));
    assert!(bt_linux.contains("not Wi-Fi lag"));
    assert!(bt_linux.contains("+195 ms"));

    let bt_win = format_host_hardware_delay_banner(55, 55, 70, false, false)
        .expect("LE Audio BT delay > 40ms must show banner");
    assert!(bt_win.contains("LE/Low-Latency"));
    assert!(bt_win.contains("not Wi-Fi lag"));

    let dolby = format_host_hardware_delay_banner(0, 95, 110, true, false)
        .expect("Non-BT hardware/Dolby delay > 40ms must show banner");
    assert!(dolby.contains("Dolby"));
    assert!(dolby.contains("95 ms"));
    assert!(dolby.contains("not Wi-Fi lag"));

    // Non-BT >= 120 ms can include Wi-Fi buffering (e.g. ScanShield) and must not claim "not Wi-Fi lag".
    let high_wifi_linux = format_host_hardware_delay_banner(0, 180, 200, true, true)
        .expect("Non-BT delay >= 120ms must show banner");
    assert!(high_wifi_linux.contains("180 ms"));
    assert!(high_wifi_linux.contains("Wi-Fi buffering"));
    assert!(!high_wifi_linux.contains("not Wi-Fi lag"));
    assert!(high_wifi_linux.contains("+200 ms"));

    let high_wifi_win = format_host_hardware_delay_banner(0, 120, 125, true, false)
        .expect("Non-BT delay >= 120ms must show banner on Windows");
    assert!(high_wifi_win.contains("120 ms"));
    assert!(high_wifi_win.contains("Wi-Fi buffering"));
    assert!(!high_wifi_win.contains("Auto video lip-sync"));
    assert!(!high_wifi_win.contains("not Wi-Fi lag"));

    // Host rejected handshake / PIN mismatch banner
    assert_eq!(format_host_rejected_handshake_banner(0, true), None);
    let rej_pin = format_host_rejected_handshake_banner(3, true).unwrap();
    assert!(rej_pin.contains("PIN mismatch"));
    assert!(rej_pin.contains("not a Wi-Fi issue"));

    // Phone mic auth mismatch banner
    assert_eq!(format_phone_mic_auth_banner(0, true), None);
    let mic_pin = format_phone_mic_auth_banner(4, true).unwrap();
    assert!(mic_pin.contains("PIN mismatch"));
    assert!(mic_pin.contains("not a Wi-Fi drop"));

    // Client auth vs idle banner
    assert_eq!(format_client_auth_or_idle_banner(0, 0, true), None);
    let client_pin = format_client_auth_or_idle_banner(2, 5, true).unwrap();
    assert!(client_pin.contains("PIN mismatch"));
    assert!(client_pin.contains("not a Wi-Fi disconnect"));
    let client_idle = format_client_auth_or_idle_banner(0, 5, true).unwrap();
    assert!(client_idle.contains("Wi-Fi/USB"));

    // Client hardware delay banner
    assert_eq!(format_client_hardware_delay_banner(0, 20), None);
    let client_bt = format_client_hardware_delay_banner(160, 0).unwrap();
    assert!(client_bt.contains("Bluetooth"));
    assert!(client_bt.contains("not Wi-Fi lag"));
    let client_hw = format_client_hardware_delay_banner(0, 85).unwrap();
    assert!(client_hw.contains("Dolby"));
    assert!(client_hw.contains("not Wi-Fi lag"));
}

#[test]
fn test_legacy_v2_mismatch_banner_and_asulctr3_telemetry_formatting() {
    assert_eq!(format_legacy_v2_mismatch_banner(0), None);
    let single = format_legacy_v2_mismatch_banner(1).expect("count=1 must show banner");
    assert_eq!(
        single,
        "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5)."
    );
    let multi = format_legacy_v2_mismatch_banner(5).expect("count=5 must show banner");
    assert!(multi.contains(
        "Legacy client detected (wire v2 / 0xA4). Update the Android app to v1.2 (wire v3 / 0xA5)."
    ));
    assert!(multi.contains("5 packets blocked"));

    assert_eq!(
        format_client_v3_telemetry(18, 12, 14_500, 45),
        "True Loss 1.8% • Late Drop 1.2% • Jitter p95 14.5 ms • OWD +4.5 ms"
    );
    assert_eq!(
        format_client_v3_telemetry(0, 0, 0, -12),
        "True Loss 0.0% • Late Drop 0.0% • Jitter p95 0.0 ms • OWD -1.2 ms"
    );
}

#[test]
fn test_snapshot_wav_filename_is_sanitized_and_timestamped() {
    let name = build_snapshot_wav_filename(1_734_567_890);
    assert_eq!(name, "audioshare-snapshot-1734567890.wav");
    assert!(name.ends_with(".wav"));
    assert!(!name.contains('/'));
    assert!(!name.contains('\\'));
    assert!(!name.contains(' '));
    assert!(name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'));
}

#[test]
fn test_write_snapshot_wav_writes_valid_riff_and_rejects_empty_or_invalid() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "audioshare-wav-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp test dir");

    // 1. Empty slice rejected cleanly with no file created.
    let empty_err = write_snapshot_wav_to_dir(&tmp_dir, &[], 1_700_000_001)
        .expect_err("empty WAV must be rejected");
    assert!(empty_err.to_lowercase().contains("no audio"));
    assert!(!tmp_dir
        .join(build_snapshot_wav_filename(1_700_000_001))
        .exists());

    // 2. Header-only (44 bytes, 0 PCM payload) rejected cleanly.
    let mut header_only = vec![0u8; 44];
    header_only[0..4].copy_from_slice(b"RIFF");
    header_only[4..8].copy_from_slice(&36u32.to_le_bytes());
    header_only[8..12].copy_from_slice(b"WAVE");
    let hdr_err = write_snapshot_wav_to_dir(&tmp_dir, &header_only, 1_700_000_002)
        .expect_err("header-only WAV must be rejected");
    assert!(hdr_err.to_lowercase().contains("no audio"));
    assert!(!tmp_dir
        .join(build_snapshot_wav_filename(1_700_000_002))
        .exists());

    // 3. Non-RIFF payload rejected cleanly.
    let bogus = vec![0x42u8; 64];
    let bogus_err = write_snapshot_wav_to_dir(&tmp_dir, &bogus, 1_700_000_003)
        .expect_err("non-RIFF payload must be rejected");
    assert!(bogus_err.to_lowercase().contains("invalid wav"));

    // 4. Valid RIFF/WAVE bytes with PCM samples written verbatim.
    let mut valid_wav = header_only;
    valid_wav[4..8].copy_from_slice(&44u32.to_le_bytes());
    valid_wav.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
    let saved_path = write_snapshot_wav_to_dir(&tmp_dir, &valid_wav, 1_700_000_004)
        .expect("valid RIFF/WAVE must succeed");
    assert_eq!(
        saved_path.file_name().and_then(|n| n.to_str()),
        Some("audioshare-snapshot-1700000004.wav")
    );
    let on_disk = std::fs::read(&saved_path).expect("read saved WAV");
    assert_eq!(on_disk, valid_wav);
    assert_eq!(&on_disk[0..4], b"RIFF");
    assert_eq!(&on_disk[8..12], b"WAVE");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_ping_and_snapshot_state_helpers_and_bg_task_machine() {
    assert!(format_ping_chime_status(ChannelRole::Stereo).contains("1 kHz"));
    assert!(format_ping_chime_status(ChannelRole::LeftMono).contains("Left"));
    assert!(format_ping_chime_status(ChannelRole::RightMono).contains("Right"));
    assert!(format_ping_chime_status(ChannelRole::CenterDialogue).contains("Center"));
    assert!(format_ping_chime_status(ChannelRole::SurroundAmbient).contains("Surround"));

    let ok_msg = format_snapshot_export_status(&Ok(std::path::PathBuf::from(
        "/tmp/audioshare-snapshot-12345.wav",
    )));
    assert!(ok_msg.contains("tmp/audioshare-snapshot-12345.wav"));
    let err_msg = format_snapshot_export_status(&Err("disk full".into()));
    assert!(err_msg.contains("disk full"));

    assert!(format_channel_check_status(ChannelRole::Stereo).contains("660"));
    assert!(format_channel_check_status(ChannelRole::LeftMono).contains("523"));
    assert!(format_channel_check_status(ChannelRole::RightMono).contains("659"));
    assert!(format_channel_check_status(ChannelRole::CenterDialogue).contains("784"));
    assert!(format_channel_check_status(ChannelRole::SurroundAmbient).contains("440"));

    // Triggering ping when disconnected is a safe no-op returning false.
    let mut app = AudioShareApp::test_instance();
    assert!(!app.trigger_client_ping_chime());
    assert!(!app.trigger_client_channel_check());

    // When disconnected (client_engine is None), SnapshotExport clears the busy flag
    // and displays the toast, without clobbering client_status_msg.
    app.client_status_msg = "Disconnected.".into();
    app.snapshot_export_in_flight = true;
    assert!(app.has_bg_task_in_flight());
    assert!(!app.apply_bg_task_result(BgTaskResult::SnapshotExport {
        result: Ok(std::path::PathBuf::from(
            "/tmp/audioshare-snapshot-99999.wav",
        )),
    }));
    assert!(!app.snapshot_export_in_flight);
    assert!(!app.has_bg_task_in_flight());
    assert_eq!(app.client_status_msg, "Disconnected.");
    assert!(app
        .toast
        .as_ref()
        .map(|(m, _)| m.contains("tmp/audioshare-snapshot-99999.wav"))
        .unwrap_or(false));

    // SnapshotExport error after disconnect also clears busy flag and shows toast
    // without clobbering client_status_msg.
    app.snapshot_export_in_flight = true;
    assert!(!app.apply_bg_task_result(BgTaskResult::SnapshotExport {
        result: Err("No audio captured yet".into()),
    }));
    assert!(!app.snapshot_export_in_flight);
    assert_eq!(app.client_status_msg, "Disconnected.");
    assert!(app
        .toast
        .as_ref()
        .map(|(m, _)| m.contains("No audio captured yet"))
        .unwrap_or(false));

    // shutdown_resources clears snapshot_export_in_flight.
    app.snapshot_export_in_flight = true;
    app.shutdown_resources();
    assert!(!app.snapshot_export_in_flight);
}

#[test]
fn test_write_snapshot_wav_avoids_same_second_filename_collisions() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "audioshare-wav-collision-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("create temp collision test dir");

    let make_wav = |payload: &[u8]| -> Vec<u8> {
        let mut wav = vec![0u8; 44];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[4..8].copy_from_slice(&((36 + payload.len()) as u32).to_le_bytes());
        wav[8..12].copy_from_slice(b"WAVE");
        wav.extend_from_slice(payload);
        wav
    };

    let ts = 1_734_567_899;
    let wav1 = make_wav(&[0x11, 0x22, 0x33, 0x44]);
    let wav2 = make_wav(&[0x55, 0x66, 0x77, 0x88]);
    let wav3 = make_wav(&[0x99, 0xAA, 0xBB, 0xCC]);

    let p1 = write_snapshot_wav_to_dir(&tmp_dir, &wav1, ts).expect("first write succeeds");
    let p2 = write_snapshot_wav_to_dir(&tmp_dir, &wav2, ts).expect("second write succeeds");
    let p3 = write_snapshot_wav_to_dir(&tmp_dir, &wav3, ts).expect("third write succeeds");

    assert_ne!(p1, p2);
    assert_ne!(p2, p3);
    assert_ne!(p1, p3);
    assert_eq!(
        p1.file_name().and_then(|n| n.to_str()),
        Some("audioshare-snapshot-1734567899.wav")
    );
    assert_eq!(
        p2.file_name().and_then(|n| n.to_str()),
        Some("audioshare-snapshot-1734567899-1.wav")
    );
    assert_eq!(
        p3.file_name().and_then(|n| n.to_str()),
        Some("audioshare-snapshot-1734567899-2.wav")
    );

    assert_eq!(std::fs::read(&p1).expect("read p1"), wav1);
    assert_eq!(std::fs::read(&p2).expect("read p2"), wav2);
    assert_eq!(std::fs::read(&p3).expect("read p3"), wav3);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn test_live_client_session_key_update_skips_unencrypted_host_and_resets_on_disconnect() {
    let key = SessionKey::from_pin("482910");
    assert!(live_client_session_key_update(false, Some(key.clone())).is_none());
    assert!(live_client_session_key_update(false, None).is_none());
    assert!(live_client_session_key_update(true, Some(key)).is_some());
    assert!(matches!(
        live_client_session_key_update(true, None),
        Some(None)
    ));

    let mut app = AudioShareApp::test_instance();
    assert!(!app.client_connected_with_pin);

    app.client_connected_with_pin = true;
    app.disconnect_client();
    assert!(!app.client_connected_with_pin);

    app.client_connected_with_pin = true;
    app.shutdown_resources();
    assert!(!app.client_connected_with_pin);
}

#[test]
fn test_format_host_peer_diagnostics_line_uses_eff_delay_label() {
    let peer = ConnectedClient {
        addr: "192.168.1.42:65530".parse().unwrap(),
        last_seen: Instant::now(),
        is_usb: false,
        muted: false,
        fec_rate_permille: 15,
        true_loss_permille: 5,
        late_drop_permille: 2,
        jitter_p95_us: 3400,
        owd_gradient_ms_x10: -12,
        bluetooth_delay_ms: 140,
        hardware_delay_ms: 42,
        client_volume: 100,
        gaming_lock: true,
        feedback_window: audioshare_protocol::wire::FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    let line = format_host_peer_diagnostics_line(&peer);
    assert!(
        line.contains("eff_delay=42ms"),
        "expected eff_delay=42ms in peer diagnostics line, got: {line}"
    );
    assert!(
        !line.contains(" hw="),
        "must not mislabel effective delay as hw=, got: {line}"
    );
    assert!(line.contains("bt=140ms"));
    assert!(line.contains("gaming=true"));
    assert!(line.contains("muted=false"));
}

#[test]
fn test_virtual_speaker_pause_state_truth_windows_and_linux() {
    // Disabled virtual speaker is never paused.
    assert!(!is_virtual_speaker_paused(
        true,
        false,
        false,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls,
        true
    ));
    // Windows: paused only when Phone Virtual Mic (VB-Cable) is active.
    assert!(is_virtual_speaker_paused(
        true,
        false,
        true,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls,
        false
    ));
    assert!(!is_virtual_speaker_paused(
        true,
        false,
        true,
        true,
        PhoneRxRoutingMode::PlayOnPcSpeakers,
        false
    ));
    // Linux: paused when a single app is isolated onto AudioShare_Ultra.
    assert!(is_virtual_speaker_paused(
        false,
        true,
        true,
        false,
        PhoneRxRoutingMode::PlayOnPcSpeakers,
        true
    ));
    assert!(!is_virtual_speaker_paused(
        false,
        true,
        true,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls,
        false
    ));
}

#[test]
fn test_loopback_feedback_guard_and_sonar_readiness_rules() {
    assert!(is_loopback_feedback_risk(
        true,
        true,
        true,
        PhoneRxRoutingMode::PlayOnPcSpeakers
    ));
    assert!(!is_loopback_feedback_risk(
        true,
        false,
        true,
        PhoneRxRoutingMode::PlayOnPcSpeakers
    ));
    assert!(!is_loopback_feedback_risk(
        true,
        true,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls
    ));

    assert!(is_sonar_probe_ready(
        true,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls
    ));
    assert!(!is_sonar_probe_ready(
        true,
        true,
        PhoneRxRoutingMode::PlayOnPcSpeakers
    ));
    assert!(!is_sonar_probe_ready(
        false,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls
    ));
}

#[test]
fn test_ppm_meters_update_from_live_vu_and_decay_or_reset_cleanly() {
    let mut ppm = uw::PpmMeterState::default();
    assert_eq!(ppm.formatted_dbfs(false), "--.- dBFS");

    // Feed live non-zero VU peak (50% sqrt-compressed VU -> amp 0.25 -> -12.04 dBFS)
    ppm.update(50, true, 0.06);
    assert!(
        (ppm.current_db - (-12.04)).abs() < 0.2,
        "expected ~-12.04 dBFS at 50% VU, got {}",
        ppm.current_db
    );
    assert!(ppm.peak_hold_db >= ppm.current_db);
    assert!(!ppm.clip_latched);
    assert_ne!(ppm.formatted_dbfs(true), "--.- dBFS");

    // Clipping at 100% latches clip indicator
    ppm.update(100, true, 0.06);
    assert!(ppm.clip_latched);

    // Decays cleanly when active drops to silence
    let peak_before = ppm.current_db;
    ppm.update(0, true, 0.25);
    assert!(ppm.current_db < peak_before);

    // Idle reset clears clip latch and returns to floor
    ppm.reset();
    assert!(!ppm.clip_latched);
    assert!(ppm.current_db <= -48.0);
    assert_eq!(ppm.formatted_dbfs(false), "--.- dBFS");
}

#[test]
fn test_host_codec_display_name_matches_protocol_codec_modes() {
    assert_eq!(
        host_codec_display_name(0, QualityProfile::SmartAuto),
        "Lossless LPC"
    );
    assert_eq!(
        host_codec_display_name(0, QualityProfile::StudioLossless24Bit),
        "Lossless 24-bit"
    );
    assert_eq!(
        host_codec_display_name(1, QualityProfile::SmartAuto),
        "Raw PCM16"
    );
    assert_eq!(
        host_codec_display_name(2, QualityProfile::SmartAuto),
        "VBR Compressed"
    );
    assert_eq!(
        host_codec_display_name(3, QualityProfile::SmartAuto),
        "DTX Silence"
    );
    assert_eq!(
        host_codec_display_name(4, QualityProfile::SmartAuto),
        "Opus RLD"
    );
    assert_eq!(
        host_codec_display_name(99, QualityProfile::SmartAuto),
        "Unknown"
    );
}

#[test]
fn test_plan_virtual_speaker_toggle_rules() {
    // Enabling while hosting updates os_guard in place with virtual speaker enabled, never restores Linux apps.
    assert_eq!(
        plan_virtual_speaker_toggle(true, true, true, true),
        VirtualSpeakerToggleAction {
            restore_linux_apps: false,
            update_os_guard_in_place: true,
            guard_virtual_speaker: true,
        }
    );
    // Disabling while hosting on Linux with isolated app restores Linux apps AND updates guard(false) in place.
    assert_eq!(
        plan_virtual_speaker_toggle(true, false, true, true),
        VirtualSpeakerToggleAction {
            restore_linux_apps: true,
            update_os_guard_in_place: true,
            guard_virtual_speaker: false,
        }
    );
    // Disabling on Windows does not trigger Linux app restore, and updates live guard(false) in place without dropping WLAN handle.
    assert_eq!(
        plan_virtual_speaker_toggle(false, false, true, true),
        VirtualSpeakerToggleAction {
            restore_linux_apps: false,
            update_os_guard_in_place: true,
            guard_virtual_speaker: false,
        }
    );
    // Toggling while idle (not hosting) does not touch os_guard.
    assert_eq!(
        plan_virtual_speaker_toggle(true, true, false, false),
        VirtualSpeakerToggleAction {
            restore_linux_apps: false,
            update_os_guard_in_place: false,
            guard_virtual_speaker: true,
        }
    );
}

#[test]
fn test_gate_global_shortcuts_respects_keyboard_focus_and_quit_modal() {
    let all = GlobalShortcuts {
        esc: true,
        ctrl_1: true,
        ctrl_2: true,
        ctrl_3: true,
        ctrl_4: true,
        ctrl_m: true,
        ctrl_comma: true,
        toggle_hud: true,
    };

    // Normal state: all shortcuts pass through.
    assert_eq!(gate_global_shortcuts(all, false, false), all);

    // Text input focused: every shortcut (including Esc) is suppressed.
    assert_eq!(
        gate_global_shortcuts(all, true, false),
        GlobalShortcuts::default()
    );
    assert_eq!(
        gate_global_shortcuts(all, true, true),
        GlobalShortcuts::default()
    );

    // Quit confirmation modal open (without text focus): only Esc passes through.
    assert_eq!(
        gate_global_shortcuts(all, false, true),
        GlobalShortcuts {
            esc: true,
            ..GlobalShortcuts::default()
        }
    );
}

#[test]
fn test_is_vbcable_missing_or_open_error_gating() {
    assert!(is_vbcable_missing_or_open_error(
        "Error: VB-Cable output device not found. Install VB-Audio Virtual Cable for Virtual Mic mode, or switch to 'Play on PC Speakers'."
    ));
    assert!(is_vbcable_missing_or_open_error(
        "Error: VB-Cable not found — kept 'Play on PC Speakers' active."
    ));
    assert!(is_vbcable_missing_or_open_error(
        "Error: Failed to open output device 'CABLE Input (VB-Audio Virtual Cable)': Device in use"
    ));
    assert!(is_vbcable_missing_or_open_error(
        "Error: Timed out opening output device 'Speakers (VB-Audio Virtual Cable)'"
    ));

    // Generic errors (PIN, UDP port, network) and non-errors must NOT trigger VB-Cable CTA.
    assert!(!is_vbcable_missing_or_open_error(
        "Error: PIN mismatch — authentication failed"
    ));
    assert!(!is_vbcable_missing_or_open_error(
        "Error: Failed to bind UDP port 65532: Address already in use"
    ));
    assert!(!is_vbcable_missing_or_open_error(
        "Error: Network timeout waiting for phone"
    ));
    assert!(!is_vbcable_missing_or_open_error(
        "Listening (UDP/USB 65532) -> CABLE Input (VB-Audio Virtual Cable)"
    ));
}

#[test]
fn test_adaptive_repaint_interval_throttles_when_silent_or_hidden() {
    // Active Broadcast with meter motion -> 60 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            false,
            true,
            false,
            false,
            true,
            false,
            false,
            false
        ),
        Some(60)
    );
    // Active Broadcast but silent meter -> 500 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            false
        ),
        Some(500)
    );
    // Active Broadcast on Settings tab -> 500 ms even if meter is moving
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Network,
            false,
            true,
            false,
            false,
            true,
            false,
            false,
            false
        ),
        Some(500)
    );
    // Active Listen with meter motion -> 60 ms; idle/DTX silent Listen -> 500 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Listen,
            false,
            false,
            true,
            false,
            false,
            true,
            false,
            false
        ),
        Some(60)
    );
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Listen,
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false
        ),
        Some(500)
    );
    // Active PhoneToPc with meter motion -> 60 ms; silent -> 500 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::PhoneToPc,
            false,
            false,
            false,
            true,
            false,
            false,
            true,
            false
        ),
        Some(60)
    );
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::PhoneToPc,
            false,
            false,
            false,
            true,
            false,
            false,
            false,
            false
        ),
        Some(500)
    );
    // Minimized while streaming -> 500 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false
        ),
        Some(500)
    );
    // Idle Listen tab -> 1000 ms; idle Broadcast -> 0 Hz (None); idle with toast/bg -> 250 ms
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Listen,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false
        ),
        Some(1000)
    );
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false
        ),
        None
    );
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            true
        ),
        Some(250)
    );
}

#[test]
fn test_unfocused_and_minimized_toast_repaint_policy() {
    // Hidden/minimized idle window must not wake at 4 Hz for an unseen toast/bg task.
    assert_eq!(
        adaptive_repaint_interval_ms(
            WorkspaceTab::Broadcast,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            true
        ),
        None
    );

    // Focused active window keeps full 60 ms meter cadence.
    assert_eq!(apply_unfocused_repaint_throttle(Some(60), true, false), Some(60));
    // Visible but unfocused window throttles 60 ms meter cadence to 250 ms (4 Hz).
    assert_eq!(
        apply_unfocused_repaint_throttle(Some(60), false, false),
        Some(250)
    );
    // Slower intervals and 0 Hz idle are untouched when unfocused.
    assert_eq!(
        apply_unfocused_repaint_throttle(Some(500), false, false),
        Some(500)
    );
    assert_eq!(
        apply_unfocused_repaint_throttle(Some(1000), false, false),
        Some(1000)
    );
    assert_eq!(apply_unfocused_repaint_throttle(None, false, false), None);
    // Minimized/hidden windows pass through unchanged.
    assert_eq!(
        apply_unfocused_repaint_throttle(Some(500), false, true),
        Some(500)
    );
}

#[test]
fn test_firewall_probe_in_flight_lifecycle() {
    let mut app = AudioShareApp::test_instance();
    assert!(!app.firewall_probe_in_flight);
    assert!(!app.has_bg_task_in_flight());

    app.firewall_probe_in_flight = true;
    assert!(app.has_bg_task_in_flight());

    assert!(!app.apply_bg_task_result(BgTaskResult::FirewallProbe {
        firewall_ok: false,
    }));
    assert!(!app.firewall_probe_in_flight);
    assert!(!app.has_bg_task_in_flight());

    app.firewall_probe_in_flight = true;
    app.shutdown_resources();
    assert!(!app.firewall_probe_in_flight);
}

#[test]
fn test_lipsync_session_tracker_resets_on_quit_after_host_stop_or_bt_disconnect() {
    let mut app = AudioShareApp::test_instance();
    assert!(!app.lipsync_tracker.needs_shutdown_reset());

    // Simulate BT headset active (180 ms) then BT disconnect / host stop (async 0 ms).
    assert!(app.lipsync_tracker.should_apply(180));
    assert!(app.lipsync_tracker.needs_shutdown_reset());
    assert!(app.lipsync_tracker.should_apply(0));
    assert_eq!(app.lipsync_tracker.last_applied_ms(), 0);
    // Bug #1 regression guard: even though last_applied is 0, quit must still
    // see `needs_shutdown_reset() == true` until `shutdown_resources()` runs.
    assert!(app.lipsync_tracker.needs_shutdown_reset());

    app.shutdown_resources();
    assert!(!app.lipsync_tracker.needs_shutdown_reset());
}

#[test]
fn test_format_host_peer_hud_line_uses_eff_label() {
    let client = ConnectedClient {
        addr: SocketAddr::from(([192, 168, 1, 77], 65530)),
        last_seen: Instant::now(),
        is_usb: true,
        fec_rate_permille: 25,
        bluetooth_delay_ms: 140,
        hardware_delay_ms: 34,
        client_volume: 85,
        muted: true,
        gaming_lock: false,
        true_loss_permille: 0,
        late_drop_permille: 0,
        jitter_p95_us: 1200,
        owd_gradient_ms_x10: 0,
        feedback_window: audioshare_protocol::wire::FeedbackReplayWindow::default(),
        consecutive_send_errors: 0,
        negotiated_caps: 0,
    };
    let line = format_host_peer_hud_line(&client);
    assert!(line.contains("[USB]"));
    assert!(line.contains("BT 140 ms"));
    assert!(line.contains("Eff 34 ms"));
    assert!(!line.contains("DAC "));
    assert!(line.contains("Vol 85% | MUTED"));
}

#[test]
fn test_pending_restore_all_apps_drains_after_in_flight_route_completes() {
    let mut app = AudioShareApp::test_instance();
    app.audio_apps = vec![AudioAppEntry {
        id: 42,
        pid: 4242,
        name: "Firefox".into(),
    }];
    app.selected_app_idx = Some(0);
    app.app_route_task_in_flight = true;

    // Request restore while an app-route worker is still in flight.
    app.dispatch_restore_all_apps_then_unload(None, Some("99".into()));
    assert_eq!(app.selected_app_idx, None);
    assert!(app.pending_restore_all_apps);
    assert_eq!(app.pending_restore_deferred_module.as_deref(), Some("99"));

    // When the in-flight AppRoute completes, it must NOT re-select the app
    // and must signal `drain_bg_tasks` (`true`) to dispatch the queued restore.
    let needs_restore = app.apply_bg_task_result(BgTaskResult::AppRoute {
        session_gen: app.app_route_session_gen,
        app_id: 42,
        app_pid: 4242,
        result: Ok("Isolated Firefox".into()),
    });
    assert!(needs_restore);
    assert!(!app.app_route_task_in_flight);
    assert_eq!(app.selected_app_idx, None);
    assert!(app.pending_restore_all_apps);
}

#[test]
fn test_stream_preset_application_and_config_roundtrip() {
    let mut app = AudioShareApp::test_instance();
    app.apply_stream_preset(StreamPreset::Gaming);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
    assert!(app.gaming_hard_lock);
    assert!(app.usb_low_latency_pacing);

    let opts = app.build_client_startup_options();
    assert_eq!(opts.latency_preset, StreamPreset::Balanced);
    assert!(!opts.gaming_mode_hard_lock);
    assert_eq!(opts.initial_quality_cmd, 0);
    assert_eq!(opts.initial_bitrate_cmd, 0);

    app.apply_stream_preset(StreamPreset::Audiophile);
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);
    assert_eq!(app.quality_profile, QualityProfile::StudioLossless);
    assert!(!app.gaming_hard_lock);
    assert!(!app.usb_low_latency_pacing);

    app.parse_config_string("stream_preset=1
manual_lipsync_trim_ms=999
");
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(app.manual_lipsync_trim_ms, MANUAL_LIPSYNC_TRIM_MAX_MS);

    app.parse_config_string("manual_lipsync_trim_ms=-999
");
    assert_eq!(app.manual_lipsync_trim_ms, MANUAL_LIPSYNC_TRIM_MIN_MS);
}

#[test]
fn test_ap_isolation_hint_six_second_threshold() {
    let start = Instant::now();
    assert!(!should_show_ap_isolation_hint(None, start));
    assert!(!should_show_ap_isolation_hint(
        Some(start),
        start + Duration::from_secs(5)
    ));
    assert!(should_show_ap_isolation_hint(
        Some(start),
        start + Duration::from_secs(6)
    ));
    assert!(should_show_ap_isolation_hint(
        Some(start),
        start + Duration::from_secs(12)
    ));
}

#[test]
fn test_shutdown_app_restore_plan_preserves_deferred_null_sink_module() {
    let mut app = AudioShareApp::test_instance();
    app.app_route_task_in_flight = true;
    app.dispatch_restore_all_apps_then_unload(None, Some("77".into()));
    assert!(app.pending_restore_all_apps);
    assert_eq!(app.pending_restore_deferred_module.as_deref(), Some("77"));

    let (restore_apps, deferred_module) = app.take_shutdown_app_restore_plan();
    assert!(restore_apps);
    assert_eq!(deferred_module.as_deref(), Some("77"));
    assert!(!app.app_route_task_in_flight);
    assert!(!app.pending_restore_all_apps);
    assert_eq!(app.pending_restore_deferred_module, None);

    // Second call is idempotent and returns no further work.
    assert_eq!(app.take_shutdown_app_restore_plan(), (false, None));
}

#[test]
fn test_gaming_hard_lock_off_prevents_gaming_preset_override_on_reconnect() {
    let mut app = AudioShareApp::test_instance();
    app.apply_stream_preset(StreamPreset::Gaming);
    assert!(app.gaming_hard_lock);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);

    // User toggles Gaming Hard Lock OFF in Listen tab.
    app.gaming_hard_lock = false;
    let opts = app.build_client_startup_options();
    assert!(!opts.gaming_mode_hard_lock);
    assert!(
        !opts.latency_preset.enables_gaming_lock(),
        "latency_preset {:?} would silently re-enable gaming_mode_hard_lock on reconnect",
        opts.latency_preset
    );
}

#[test]
fn test_stream_preset_syncs_on_gaming_lock_off_and_quality_profile_change() {
    let mut app = AudioShareApp::test_instance();
    app.apply_stream_preset(StreamPreset::Gaming);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(app.gaming_hard_lock);
    assert!(app.usb_low_latency_pacing);

    // Toggling Gaming Hard Lock OFF demotes Gaming preset to Balanced.
    app.gaming_hard_lock = false;
    app.on_gaming_hard_lock_toggled();
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(!app.usb_low_latency_pacing);

    // Switching QualityProfile from Gaming -> StudioLossless updates preset to Audiophile.
    app.apply_stream_preset(StreamPreset::Gaming);
    app.quality_profile = QualityProfile::StudioLossless;
    app.sync_stream_preset_from_quality_profile(QualityProfile::StudioLossless);
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);
    assert!(!app.gaming_hard_lock);
    assert!(!app.usb_low_latency_pacing);

    // Switching QualityProfile to SmartAuto updates preset to Balanced.
    app.quality_profile = QualityProfile::SmartAuto;
    app.sync_stream_preset_from_quality_profile(QualityProfile::SmartAuto);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
}

#[test]
fn test_latency_debug_modal_flag_not_restored_from_config() {
    let mut app = AudioShareApp::test_instance();
    app.latency_debug = true;
    let serialized = app.format_persistent_config();
    assert!(
        !serialized.contains("\n\n"),
        "serialized config must not contain blank lines: {serialized}"
    );
    assert!(
        !serialized.contains("latency_debug="),
        "transient latency_debug modal flag must not be persisted to config"
    );

    let mut loaded = AudioShareApp::test_instance();
    loaded.parse_config_string("latency_debug=true\n");
    assert!(
        !loaded.latency_debug,
        "transient latency_debug modal flag must never be restored on startup"
    );
}

#[test]
fn test_vbcable_fallback_banner_visible_from_idle_speakers() {
    let mut app = AudioShareApp::test_instance();
    app.phone_rx_mode = PhoneRxRoutingMode::PlayOnPcSpeakers;
    app.apply_bg_task_result(BgTaskResult::PhoneMicStart {
        requested_mode: PhoneRxRoutingMode::VirtualMicForCalls,
        fallback_mode: PhoneRxRoutingMode::PlayOnPcSpeakers,
        result: Err("VB-Cable output device not found".into()),
    });
    assert_eq!(app.phone_rx_mode, PhoneRxRoutingMode::PlayOnPcSpeakers);
    assert!(
        should_show_vbcable_fallback_banner(
            app.phone_mic_receiver.is_some(),
            &app.phone_rx_status,
        ),
        "VB-Cable fallback banner must stay visible after reverting to idle PlayOnPcSpeakers"
    );
    // Must not show when receiver is already live or on non-VB-Cable errors.
    assert!(!should_show_vbcable_fallback_banner(
        true,
        &app.phone_rx_status,
    ));
    assert!(!should_show_vbcable_fallback_banner(
        false,
        "Error: Invalid pairing PIN",
    ));
}

#[test]
fn test_stale_app_route_generation_does_not_reselect_app_after_host_stop() {
    let mut app = AudioShareApp::test_instance();
    app.audio_apps = vec![AudioAppEntry {
        id: 42,
        pid: 4242,
        name: "Firefox".into(),
    }];
    let old_gen = app.app_route_session_gen;
    app.app_route_task_in_flight = true;

    // Host stops while route worker is still in flight -> generation advances.
    app.app_route_session_gen = app.app_route_session_gen.wrapping_add(1);

    // Stale completion arrives from the old generation.
    let needs_restore = app.apply_bg_task_result(BgTaskResult::AppRoute {
        session_gen: old_gen,
        app_id: 42,
        app_pid: 4242,
        result: Ok("Isolated Firefox".into()),
    });
    assert!(
        needs_restore,
        "stale successful AppRoute must trigger restore so app is not stranded"
    );
    assert!(!app.app_route_task_in_flight);
    assert_eq!(
        app.selected_app_idx, None,
        "stale AppRoute must not mark app selected on a stopped/restarted host"
    );
}

#[test]
fn test_shutdown_app_restore_plan_unloads_in_flight_deferred_module() {
    let mut app = AudioShareApp::test_instance();
    app.app_route_task_in_flight = true;
    *app.in_flight_restore_deferred_module.lock().unwrap() = Some("88".into());

    // Immediate Quit while restore worker is still running must still take
    // the detached null-sink module ID so shutdown_resources() unloads it.
    let (restore_apps, deferred_module) = app.take_shutdown_app_restore_plan();
    assert!(restore_apps);
    assert_eq!(deferred_module.as_deref(), Some("88"));
    assert_eq!(
        *app.in_flight_restore_deferred_module.lock().unwrap(),
        None,
        "shared deferred module must be taken atomically so worker does not double-unload"
    );
    assert_eq!(app.take_shutdown_app_restore_plan(), (false, None));
}

#[test]
fn test_group_sync_trim_default_is_zero_ms() {
    let app = AudioShareApp::test_instance();
    assert!(!app.enable_group_sync, "Group Sync should default to OFF");
    assert_eq!(DEFAULT_GROUP_SYNC_TRIM_MS, 0);
    assert_eq!(app.group_sync_trim_ms, DEFAULT_GROUP_SYNC_TRIM_MS);
}

#[test]
fn test_group_sync_recommendation_banner_triggers_for_two_or_more_clients() {
    assert!(!should_recommend_group_sync(0, false));
    assert!(!should_recommend_group_sync(1, false));
    assert!(should_recommend_group_sync(2, false));
    assert!(should_recommend_group_sync(3, false));
    assert!(!should_recommend_group_sync(2, true));
    assert!(!should_recommend_group_sync(3, true));
}

#[test]
fn test_client_startup_options_are_host_authoritative() {
    let mut app = AudioShareApp::test_instance();
    app.apply_stream_preset(StreamPreset::Gaming);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(app.gaming_hard_lock);

    let opts = app.build_client_startup_options();
    assert_eq!(
        opts.latency_preset,
        StreamPreset::Balanced,
        "Listen startup must stay host-authoritative (Balanced), not push stale local Gaming"
    );
    assert!(
        !opts.gaming_mode_hard_lock,
        "Listen startup must not push stale local gaming_hard_lock onto remote host"
    );
    assert_eq!(opts.initial_quality_cmd, 0);
    assert_eq!(opts.initial_bitrate_cmd, 0);
}

#[test]
fn test_gaming_hard_lock_toggle_updates_host_telemetry_in_all_presets() {
    let mut app = AudioShareApp::test_instance();
    let host_tel = audioshare_host_engine::HostTelemetry::default();

    // Start in Balanced with gaming lock OFF; toggling ON must update host_gaming_lock
    // so the next logic() frame does not snap the switch back to false.
    app.stream_preset = StreamPreset::Balanced;
    app.gaming_hard_lock = true;
    app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
    assert!(
        host_tel.host_gaming_lock.load(Ordering::Relaxed),
        "toggling Gaming Hard Lock ON in Balanced must write host.telemetry.host_gaming_lock"
    );
    assert_eq!(app.stream_preset, StreamPreset::Balanced);

    // Toggling OFF in Audiophile while host_gaming_lock is true must also clear host_gaming_lock.
    app.stream_preset = StreamPreset::Audiophile;
    host_tel.host_gaming_lock.store(true, Ordering::Relaxed);
    app.gaming_hard_lock = false;
    app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
    assert!(
        !host_tel.host_gaming_lock.load(Ordering::Relaxed),
        "toggling Gaming Hard Lock OFF in Audiophile must clear host.telemetry.host_gaming_lock"
    );
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);

    // Toggling OFF in Gaming still demotes preset to Balanced and resets pacing to 2 subframes.
    app.apply_stream_preset(StreamPreset::Gaming);
    host_tel.host_gaming_lock.store(true, Ordering::Relaxed);
    host_tel
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    host_tel
        .configured_subframes_per_packet
        .store(1, Ordering::Relaxed);
    app.gaming_hard_lock = false;
    app.apply_gaming_hard_lock_toggle_with_host(Some(&host_tel));
    assert!(!host_tel.host_gaming_lock.load(Ordering::Relaxed));
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert_eq!(
        StreamPreset::from_u8(host_tel.stream_preset.load(Ordering::Relaxed)),
        StreamPreset::Balanced
    );
    assert_eq!(
        host_tel
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        2
    );
}

#[test]
fn test_listen_host_synced_state_prevents_dsp_tweak_clobber_and_resets_on_disconnect() {
    let mut app = AudioShareApp::test_instance();
    let client_tel = audioshare_client_engine::ClientTelemetry::default();
    assert!(!app.gaming_hard_lock);

    // Remote Host switches to Gaming via ASULHST3 (rev=1).
    let packed_gaming = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
        StreamPreset::Gaming.as_u8(),
        QualityProfile::LowLatencyCompressed as u8,
        true,
        1,
    );
    assert!(app.apply_client_host_synced_state(packed_gaming));
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
    assert!(app.gaming_hard_lock);
    assert!(app.usb_low_latency_pacing);

    // Same revision is a no-op.
    assert!(!app.apply_client_host_synced_state(packed_gaming));

    // Tweaking a Listen DSP control must NOT clobber host-synced gaming_mode_hard_lock.
    app.binaural_crossfeed = true;
    app.sync_client_dsp_atomics_to_telemetry(&client_tel);
    assert!(
        client_tel.gaming_mode_hard_lock.load(Ordering::Relaxed),
        "Listen DSP tweak must preserve ASULHST3-synced gaming_mode_hard_lock"
    );
    assert!(client_tel.enable_binaural_crossfeed.load(Ordering::Relaxed));

    // Disconnecting resets last_client_host_state_rev so a fresh session's rev=1 is applied.
    app.disconnect_client();
    assert_eq!(app.last_client_host_state_rev, 0);
    let packed_balanced = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
        StreamPreset::Balanced.as_u8(),
        QualityProfile::SmartAuto as u8,
        false,
        1,
    );
    assert!(app.apply_client_host_synced_state(packed_balanced));
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert_eq!(app.quality_profile, QualityProfile::SmartAuto);
    assert!(!app.gaming_hard_lock);
    assert!(!app.usb_low_latency_pacing);
    assert_eq!(app.last_remote_mode_cmd, Some(1));
}

#[test]
fn test_listen_remote_mode_cmd_syncs_with_host_state_and_presets() {
    let mut app = AudioShareApp::test_instance();
    assert_eq!(app.last_remote_mode_cmd, None);

    // Host running 24-Bit Hi-Res (QualityProfile::StudioLossless24Bit = 4 -> mode cmd 5)
    let packed_24bit = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
        StreamPreset::Audiophile.as_u8(),
        QualityProfile::StudioLossless24Bit as u8,
        false,
        1,
    );
    assert!(app.apply_client_host_synced_state(packed_24bit));
    assert_eq!(app.last_remote_mode_cmd, Some(5));

    // Host switches to Max Range (QualityProfile::MaxStability24Ghz = 3 -> mode cmd 4)
    let packed_range = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
        StreamPreset::Balanced.as_u8(),
        QualityProfile::MaxStability24Ghz as u8,
        false,
        2,
    );
    assert!(app.apply_client_host_synced_state(packed_range));
    assert_eq!(app.last_remote_mode_cmd, Some(4));

    // Transitioning from an active synced rev (rev=2) back to packed == 0 clears synced pill highlight
    assert!(!app.apply_client_host_synced_state(0));
    assert_eq!(app.last_client_host_state_rev, 0);
    assert_eq!(app.last_remote_mode_cmd, None);

    // Legacy/v2 host or pre-beacon state (last_client_host_state_rev == 0):
    // manual remote-mode pill selection must NOT be wiped by per-frame packed == 0 polls
    app.last_remote_mode_cmd = Some(5);
    assert!(!app.apply_client_host_synced_state(0));
    assert_eq!(app.last_remote_mode_cmd, Some(5));
    assert_eq!(app.last_client_host_state_rev, 0);

    // StreamPreset default profiles map directly into the 1..=5 Listen remote-mode pills
    assert_eq!(
        AudioShareApp::quality_profile_to_remote_mode_cmd(
            StreamPreset::Balanced.default_quality_profile()
        ),
        1
    );
    assert_eq!(
        AudioShareApp::quality_profile_to_remote_mode_cmd(
            StreamPreset::Gaming.default_quality_profile()
        ),
        3
    );
    assert_eq!(
        AudioShareApp::quality_profile_to_remote_mode_cmd(
            StreamPreset::Audiophile.default_quality_profile()
        ),
        2
    );
}

#[test]
fn test_tray_actions_drive_app_state_transitions() {
    let mut app = AudioShareApp::test_instance();
    assert!(app.window_visible);
    assert_eq!(app.host_master_volume, 100);
    assert!(!app.enable_virtual_speaker);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(!app.force_quit);

    app.apply_tray_action(TrayAction::HideWindow, None);
    assert!(!app.window_visible);
    app.apply_tray_action(TrayAction::ShowWindow, None);
    assert!(app.window_visible);

    app.host_master_volume = 72;
    app.apply_tray_action(TrayAction::ToggleMute, None);
    assert_eq!(app.host_master_volume, 0);
    assert!(app.current_tray_snapshot().muted);
    app.apply_tray_action(TrayAction::ToggleMute, None);
    assert_eq!(app.host_master_volume, 72);
    assert!(!app.current_tray_snapshot().muted);

    app.apply_tray_action(TrayAction::ToggleVirtualSpeaker, None);
    assert!(app.enable_virtual_speaker);
    assert!(app.current_tray_snapshot().virtual_speaker_active);

    app.apply_tray_action(TrayAction::SetPreset(StreamPreset::Gaming), None);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(app.current_tray_snapshot().active_preset, StreamPreset::Gaming);

    app.apply_tray_action(TrayAction::Quit, None);
    assert!(app.force_quit);
}

#[test]
fn test_vbcable_onboarding_selection_and_rescan_state_transitions() {
    let mut app = AudioShareApp::test_instance();
    assert_eq!(
        app.current_vbcable_status().state,
        VbCableOnboardingState::NotDetected
    );

    // Background scan discovers VB-Cable while Virtual Speaker is OFF
    app.vbcable_scan_in_flight = true;
    app.apply_bg_task_result(BgTaskResult::VbCableScan {
        detected_device: Some("CABLE Input (VB-Audio Virtual Cable)".to_string()),
    });
    assert!(!app.vbcable_scan_in_flight);
    assert_eq!(
        app.current_vbcable_status().state,
        VbCableOnboardingState::InstalledNotSelected {
            device_name: "CABLE Input (VB-Audio Virtual Cable)".to_string(),
        }
    );

    // 1-click "Select VB-Cable Output" enables Virtual Speaker and marks ready
    app.select_vbcable_output("CABLE Input (VB-Audio Virtual Cable)".to_string(), None);
    assert!(app.enable_virtual_speaker);
    assert_eq!(
        app.current_vbcable_status().state,
        VbCableOnboardingState::InstalledAndSelected
    );

    // Subsequent scan when VB-Cable is uninstalled resets to NotDetected
    app.apply_bg_task_result(BgTaskResult::VbCableScan {
        detected_device: None,
    });
    assert_eq!(
        app.current_vbcable_status().state,
        VbCableOnboardingState::NotDetected
    );
    assert_eq!(app.selected_vbcable_output, None);
}

#[test]
fn test_settings_v1_2_roundtrip_and_v1_1_1_backward_compat_defaults() {
    // Legacy v1.1.1 config without v1.2 keys must keep safe defaults (all false).
    let mut legacy = AudioShareApp::test_instance();
    legacy.parse_config_string(
        "dark_mode=true\n             enable_virtual_speaker=true\n             phone_rx_mode=0\n",
    );
    assert!(!legacy.enable_volume_mirror);
    assert!(!legacy.phone_rx_rnnoise);
    assert!(!legacy.phone_rx_speaker_bleed_ducking);
    assert!(!legacy.phone_rx_ptt_mode);
    assert!(!legacy.phone_rx_ptt_active);

    // Enabling v1.2 flags must serialize and roundtrip cleanly, while transient
    // phone_rx_ptt_active is never persisted or restored.
    legacy.enable_volume_mirror = true;
    legacy.phone_rx_rnnoise = true;
    legacy.phone_rx_speaker_bleed_ducking = true;
    legacy.phone_rx_ptt_mode = true;
    legacy.phone_rx_ptt_active = true;
    let serialized = legacy.format_persistent_config();
    assert!(serialized.contains("enable_volume_mirror=true"));
    assert!(serialized.contains("phone_rx_rnnoise=true"));
    assert!(serialized.contains("phone_rx_speaker_bleed_ducking=true"));
    assert!(serialized.contains("phone_rx_ptt_mode=true"));
    assert!(!serialized.contains("phone_rx_ptt_active"));

    let mut restored = AudioShareApp::test_instance();
    restored.parse_config_string(&serialized);
    assert!(restored.enable_volume_mirror);
    assert!(restored.phone_rx_rnnoise);
    assert!(restored.phone_rx_speaker_bleed_ducking);
    assert!(restored.phone_rx_ptt_mode);
    assert!(!restored.phone_rx_ptt_active);
}

#[test]
fn test_hidden_to_tray_window_throttles_repaint_and_scanner() {
    let mut app = AudioShareApp::test_instance();
    app.tab = WorkspaceTab::Listen;
    assert!(app.window_visible);
    assert!(!app.is_hidden_or_minimized(false));
    assert!(app.is_hidden_or_minimized(true));

    // Visible idle Listen tab repaints at 1 Hz (1000 ms) for LAN scan.
    assert_eq!(app.current_repaint_interval_ms(false), Some(1000));

    // Hiding to tray (window_visible = false, is_minimized = false) must
    // throttle idle Listen tab to 0 Hz (None) instead of waking at 1 Hz.
    app.apply_tray_action(TrayAction::HideWindow, None);
    assert!(!app.window_visible);
    assert!(app.is_hidden_or_minimized(false));
    assert_eq!(app.current_repaint_interval_ms(false), None);

    // With active VU motion while hidden to tray, repaint must throttle to 500 ms (2 Hz),
    // not 60 ms (~16.7 Hz).
    app.tab = WorkspaceTab::Broadcast;
    app.host_ppm.update(80, true, 0.05);
    assert!(app.host_ppm.has_motion());
    assert_eq!(
        adaptive_repaint_interval_ms(
            app.tab,
            app.is_hidden_or_minimized(false),
            true,
            false,
            false,
            app.host_ppm.has_motion(),
            false,
            false,
            false,
        ),
        Some(500)
    );
}

#[test]
fn test_tray_set_preset_and_quit_persist_config() {
    let mut app = AudioShareApp::test_instance();
    assert_eq!(app.config_save_count.get(), 0);

    app.apply_tray_action(TrayAction::SetPreset(StreamPreset::Gaming), None);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(
        app.config_save_count.get(),
        1,
        "TrayAction::SetPreset must persist config immediately"
    );

    app.apply_tray_action(TrayAction::Quit, None);
    assert!(app.force_quit);
    assert_eq!(
        app.config_save_count.get(),
        2,
        "TrayAction::Quit must persist config before closing"
    );
}

#[test]
fn test_vbcable_phone_to_pc_status_no_virtual_speaker_conflict_and_scan_pending() {
    let dev = Some("CABLE Input (VB-Audio Virtual Cable)");

    // Active PhoneMicReceiver in VirtualMicForCalls mode on Phone -> PC tab
    // must classify as InstalledAndSelected even when enable_virtual_speaker is false.
    let active_phone_mic = AudioShareApp::vbcable_status_for_state(
        WorkspaceTab::PhoneToPc,
        dev,
        None,
        false,
        true,
        PhoneRxRoutingMode::VirtualMicForCalls,
    );
    assert_eq!(
        active_phone_mic.state,
        VbCableOnboardingState::InstalledAndSelected
    );

    // Phone -> PC tab must never expose the conflicting "Select VB-Cable Output"
    // (Virtual Speaker) button, whereas Broadcast tab does.
    assert!(!AudioShareApp::vbcable_card_allows_virtual_speaker_select(
        WorkspaceTab::PhoneToPc
    ));
    assert!(AudioShareApp::vbcable_card_allows_virtual_speaker_select(
        WorkspaceTab::Broadcast
    ));

    // Initial cold-start scan pending state avoids flashing "VB-Cable Not Detected".
    let mut app = AudioShareApp::test_instance();
    app.vbcable_scan_in_flight = true;
    app.vbcable_detected_device = None;
    assert!(app.is_vbcable_initial_scan_pending());

    app.apply_bg_task_result(BgTaskResult::VbCableScan {
        detected_device: Some("CABLE Input (VB-Audio Virtual Cable)".to_string()),
    });
    assert!(!app.is_vbcable_initial_scan_pending());
}

#[test]
fn test_host_telemetry_profile_change_preserves_usb_low_latency_pacing() {
    let mut app = AudioShareApp::test_instance();
    let telemetry = audioshare_host_engine::HostTelemetry::default();
    app.stream_preset = StreamPreset::Balanced;
    app.quality_profile = QualityProfile::SmartAuto;
    app.usb_low_latency_pacing = true;
    telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    telemetry
        .quality_profile
        .store(QualityProfile::StudioLossless as u8, Ordering::Relaxed);
    telemetry
        .configured_subframes_per_packet
        .store(1, Ordering::Relaxed);

    // Remote client changing quality_profile on the same Balanced preset must NOT
    // clobber usb_low_latency_pacing or configured_subframes_per_packet.
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.quality_profile, QualityProfile::StudioLossless);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(
        app.usb_low_latency_pacing,
        "quality_profile update alone must preserve usb_low_latency_pacing"
    );
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1
    );

    // Transitioning preset Balanced -> Gaming -> Balanced updates pacing as expected.
    telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(app.usb_low_latency_pacing);
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1
    );

    telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(!app.usb_low_latency_pacing);
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        2
    );
}

#[test]
fn test_client_host_synced_state_guarded_when_local_host_active() {
    let mut app = AudioShareApp::test_instance();
    app.stream_preset = StreamPreset::Audiophile;
    app.quality_profile = QualityProfile::StudioLossless24Bit;
    app.gaming_hard_lock = false;
    app.usb_low_latency_pacing = true;

    let packed_gaming = audioshare_client_engine::ClientTelemetry::pack_host_synced_state(
        StreamPreset::Gaming.as_u8(),
        QualityProfile::LowLatencyCompressed as u8,
        true,
        1,
    );

    // When local host_engine is active, remote client host state must not clobber local controls.
    assert!(!app.apply_client_host_synced_state_with_host_active(packed_gaming, true));
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);
    assert_eq!(app.quality_profile, QualityProfile::StudioLossless24Bit);
    assert!(!app.gaming_hard_lock);
    assert!(app.usb_low_latency_pacing);
    assert_eq!(app.last_client_host_state_rev, 0);

    // Once local host_engine is inactive, remote host sync applies normally.
    assert!(app.apply_client_host_synced_state_with_host_active(packed_gaming, false));
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert_eq!(app.quality_profile, QualityProfile::LowLatencyCompressed);
    assert!(app.gaming_hard_lock);
}

#[test]
fn test_idle_footer_repaint_label_matches_adaptive_interval() {
    let mut app = AudioShareApp::test_instance();

    // Broadcast tab idle with no toast/bg task -> None -> 0 Hz repaint.
    app.tab = WorkspaceTab::Broadcast;
    assert_eq!(app.current_repaint_interval_ms(false), None);
    assert_eq!(
        format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
        "IDLE · 0 Hz repaint"
    );

    // Listen tab idle -> Some(1000) -> 1 Hz scan.
    app.tab = WorkspaceTab::Listen;
    assert_eq!(app.current_repaint_interval_ms(false), Some(1000));
    assert_eq!(
        format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
        "IDLE · 1 Hz scan"
    );

    // Non-Listen tab with active background task -> Some(250) -> 4 Hz.
    app.tab = WorkspaceTab::Broadcast;
    app.vbcable_scan_in_flight = true;
    assert_eq!(app.current_repaint_interval_ms(false), Some(250));
    assert_eq!(
        format_idle_footer_repaint_label(app.current_repaint_interval_ms(false)),
        "IDLE · 4 Hz"
    );

    // Generic fallback for any other interval.
    assert_eq!(format_idle_footer_repaint_label(Some(500)), "IDLE · 2 Hz");
}

#[test]
fn test_hotspot_config_defers_disk_writes_until_commit_or_shutdown() {
    let mut app = AudioShareApp::test_instance();
    assert!(!app.hotspot_config_dirty);
    assert_eq!(app.config_save_count.get(), 0);

    // Keystrokes mark dirty without triggering synchronous disk writes.
    for ch in "Studio_5G".chars() {
        app.hotspot_ssid.push(ch);
        assert!(
            !app.apply_hotspot_input_events(true, false, false),
            "typing must defer disk persistence"
        );
    }
    assert!(app.hotspot_config_dirty);
    assert_eq!(
        app.config_save_count.get(),
        0,
        "zero disk writes allowed during keystrokes"
    );

    // Focus loss flushes exactly once and clears dirty flag.
    assert!(app.apply_hotspot_input_events(false, true, false));
    assert!(!app.hotspot_config_dirty);
    assert_eq!(app.config_save_count.get(), 1);

    // Subsequent focus loss when clean must not write again.
    assert!(!app.apply_hotspot_input_events(false, true, false));
    assert_eq!(app.config_save_count.get(), 1);

    // Editing password + pressing Enter commits once.
    app.hotspot_pass = "newpass99".into();
    assert!(!app.apply_hotspot_input_events(true, false, false));
    assert_eq!(app.config_save_count.get(), 1);
    assert!(app.apply_hotspot_input_events(false, false, true));
    assert!(!app.hotspot_config_dirty);
    assert_eq!(app.config_save_count.get(), 2);

    // Switching tabs while dirty flushes once.
    app.hotspot_ssid = "Studio_Direct".into();
    app.apply_hotspot_input_events(true, false, false);
    app.switch_tab(WorkspaceTab::Listen);
    assert!(!app.hotspot_config_dirty);
    assert_eq!(app.config_save_count.get(), 3);

    // Shutdown flushes any remaining dirty hotspot edit once.
    app.hotspot_pass = "shutdown_pass".into();
    app.apply_hotspot_input_events(true, false, false);
    assert_eq!(app.config_save_count.get(), 3);
    app.shutdown_resources();
    assert!(!app.hotspot_config_dirty);
    assert_eq!(app.config_save_count.get(), 4);
}

#[test]
fn test_startup_icon_single_pass_sharing_and_linux_skip() {
    let shared = Arc::new(build_studio_window_icon());

    // When native tray icon is needed and a shared startup icon is provided,
    // the fallback rasterizer must NOT run and RGBA/dimensions must match exactly.
    let mut fallback_calls = 0usize;
    let reused = resolve_tray_icon_bytes(true, Some(&shared), || {
        fallback_calls += 1;
        build_studio_window_icon()
    })
    .expect("tray icon bytes must be returned when needs_tray_icon is true");
    assert_eq!(fallback_calls, 0, "must reuse startup icon without re-rasterizing");
    assert_eq!(reused.0, shared.rgba);
    assert_eq!(reused.1, shared.width);
    assert_eq!(reused.2, shared.height);

    // When native tray icon is disabled (e.g. Linux without `linux-tray`),
    // neither cloning nor fallback rasterization should happen.
    let skipped = resolve_tray_icon_bytes(false, Some(&shared), || {
        fallback_calls += 1;
        build_studio_window_icon()
    });
    assert!(skipped.is_none());
    assert_eq!(fallback_calls, 0);

    // Fallback rasterizer is only invoked when needed and no shared icon was passed.
    let fallback = resolve_tray_icon_bytes(true, None, || {
        fallback_calls += 1;
        build_studio_window_icon()
    })
    .expect("fallback must rasterize when no shared icon is supplied");
    assert_eq!(fallback_calls, 1);
    assert_eq!(fallback.0, shared.rgba);

    assert_eq!(
        TrayController::needs_native_icon(),
        cfg!(any(target_os = "windows", target_os = "macos"))
    );
}

#[test]
fn test_close_to_background_not_swallowed_when_hidden_in_tray() {
    let mut app = AudioShareApp::test_instance();
    app.minimize_on_close = true;
    app.window_visible = true;
    app.force_quit = false;

    // Without any active stream, close is never intercepted.
    assert!(!app.should_intercept_close_to_background(false));

    // With an active stream and a visible window, close intercepts to background.
    assert!(app.should_intercept_close_to_background_for_state(false, true));
    // When minimized, taskbar "Close window" is allowed through.
    assert!(!app.should_intercept_close_to_background_for_state(true, true));

    // When hidden in the system tray (window_visible == false, is_minimized == false),
    // OS/session close requests must NOT be swallowed.
    app.apply_tray_action(TrayAction::HideWindow, None);
    assert!(!app.window_visible);
    assert!(!app.should_intercept_close_to_background_for_state(false, true));

    // Restoring the window re-enables close-to-background interception.
    app.apply_tray_action(TrayAction::ShowWindow, None);
    assert!(app.should_intercept_close_to_background_for_state(false, true));

    // force_quit and minimize_on_close = false both disable interception.
    app.force_quit = true;
    assert!(!app.should_intercept_close_to_background_for_state(false, true));
    app.force_quit = false;
    app.minimize_on_close = false;
    assert!(!app.should_intercept_close_to_background_for_state(false, true));
}

#[test]
fn test_ptt_releases_on_tab_switch_modal_tray_hide_and_focus_loss() {
    let mut app = AudioShareApp::test_instance();
    app.tab = WorkspaceTab::PhoneToPc;
    app.phone_rx_ptt_mode = true;

    // Switching tabs clears an active PTT latch.
    app.phone_rx_ptt_active = true;
    app.switch_tab(WorkspaceTab::Broadcast);
    assert!(!app.phone_rx_ptt_active);

    // Opening an exclusive modal clears an active PTT latch.
    app.tab = WorkspaceTab::PhoneToPc;
    app.phone_rx_ptt_active = true;
    app.open_exclusive_modal(ActiveModal::Settings);
    assert!(!app.phone_rx_ptt_active);

    // Hiding to tray clears an active PTT latch.
    app.phone_rx_ptt_active = true;
    app.apply_tray_action(TrayAction::HideWindow, None);
    assert!(!app.phone_rx_ptt_active);

    // logic() guard: only stays active when on PhoneToPc, visible, and focused.
    app.apply_tray_action(TrayAction::ShowWindow, None);
    app.tab = WorkspaceTab::PhoneToPc;
    app.phone_rx_ptt_active = true;
    assert!(!app.should_release_ptt_in_logic(false, true));
    assert!(
        app.should_release_ptt_in_logic(false, false),
        "losing window focus (e.g. Alt-Tab) must release PTT"
    );
    assert!(
        app.should_release_ptt_in_logic(true, true),
        "hiding or minimizing must release PTT"
    );
    app.tab = WorkspaceTab::Listen;
    assert!(
        app.should_release_ptt_in_logic(false, true),
        "leaving PhoneToPc tab must release PTT"
    );
}

#[test]
fn test_parse_manual_server_addr_rejects_port_zero() {
    assert_eq!(
        parse_manual_server_addr("192.168.1.5"),
        Ok(SocketAddr::from(([192, 168, 1, 5], DEFAULT_PORT)))
    );
    assert_eq!(
        parse_manual_server_addr("192.168.1.5:5000"),
        Ok(SocketAddr::from(([192, 168, 1, 5], 5000)))
    );
    assert_eq!(
        parse_manual_server_addr("[::1]:5000"),
        Ok(SocketAddr::new("::1".parse().unwrap(), 5000))
    );
    assert!(parse_manual_server_addr("192.168.1.5:0").is_err());
    assert!(parse_manual_server_addr("127.0.0.1:0").is_err());
    assert!(parse_manual_server_addr("[::1]:0").is_err());
    assert!(parse_manual_server_addr("[fe80::1]:0").is_err());
}

#[test]
fn test_virtual_speaker_paused_blocks_activation_while_tasks_in_flight() {
    // Direct predicate check: passing in-flight flags into is_virtual_speaker_paused
    // must block activation on Windows (Phone Virtual Mic in flight) and Linux (App Route in flight).
    assert!(is_virtual_speaker_paused(
        true,
        false,
        true,
        true, // phone_mic_receiver.is_some() || phone_mic_task_in_flight
        PhoneRxRoutingMode::VirtualMicForCalls,
        false,
    ));
    assert!(is_virtual_speaker_paused(
        false,
        true,
        true,
        false,
        PhoneRxRoutingMode::PlayOnPcSpeakers,
        true, // selected_app_idx.is_some() || app_route_task_in_flight
    ));

    // App-level helper check on AudioShareApp state machine.
    let mut app = AudioShareApp::test_instance();
    app.enable_virtual_speaker = true;
    app.phone_mic_receiver = None;
    app.selected_app_idx = None;
    app.phone_rx_mode = PhoneRxRoutingMode::VirtualMicForCalls;

    #[cfg(target_os = "linux")]
    {
        assert!(!app.virtual_speaker_paused_now());
        app.app_route_task_in_flight = true;
        assert!(
            app.virtual_speaker_paused_now(),
            "Linux virtual speaker must stay paused while app_route_task_in_flight is true"
        );
        app.app_route_task_in_flight = false;
        assert!(!app.virtual_speaker_paused_now());
    }
    #[cfg(target_os = "windows")]
    {
        assert!(!app.virtual_speaker_paused_now());
        app.phone_mic_task_in_flight = true;
        assert!(
            app.virtual_speaker_paused_now(),
            "Windows virtual speaker must stay paused while phone_mic_task_in_flight is true"
        );
        app.phone_mic_task_in_flight = false;
        assert!(!app.virtual_speaker_paused_now());
    }
}

#[test]
fn test_low_latency_compressed_with_manual_usb_pacing_does_not_promote_or_clobber() {
    let mut app = AudioShareApp::test_instance();
    app.stream_preset = StreamPreset::Balanced;
    app.gaming_hard_lock = false;
    app.usb_low_latency_pacing = true;

    // Manual 2.5 ms USB pacing without gaming_hard_lock must NOT promote
    // LowLatencyCompressed into StreamPreset::Gaming.
    app.quality_profile = QualityProfile::LowLatencyCompressed;
    app.sync_stream_preset_from_quality_profile(QualityProfile::LowLatencyCompressed);
    assert_eq!(
        app.stream_preset,
        StreamPreset::Balanced,
        "manual USB pacing alone must not promote LowLatencyCompressed to Gaming"
    );
    assert!(!app.gaming_hard_lock);
    assert!(
        app.usb_low_latency_pacing,
        "manual USB pacing must remain intact"
    );

    // Switching away to SmartAuto afterwards must also preserve manual USB pacing.
    app.quality_profile = QualityProfile::SmartAuto;
    app.sync_stream_preset_from_quality_profile(QualityProfile::SmartAuto);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(
        app.usb_low_latency_pacing,
        "switching from LowLatencyCompressed to SmartAuto must not clobber manual USB pacing"
    );

    // With gaming_hard_lock = true, LowLatencyCompressed still classifies as Gaming.
    app.gaming_hard_lock = true;
    app.quality_profile = QualityProfile::LowLatencyCompressed;
    app.sync_stream_preset_from_quality_profile(QualityProfile::LowLatencyCompressed);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
}

#[test]
fn test_vbcable_scan_refreshes_selected_output_on_device_rename_when_virtual_speaker_enabled() {
    let mut app = AudioShareApp::test_instance();
    app.select_vbcable_output("CABLE Input (Old)".to_string(), None);
    assert!(app.enable_virtual_speaker);
    assert_eq!(
        app.selected_vbcable_output.as_deref(),
        Some("CABLE Input (Old)")
    );

    // Rescan discovers renamed VB-Cable endpoint while Virtual Speaker is enabled.
    app.apply_bg_task_result(BgTaskResult::VbCableScan {
        detected_device: Some("CABLE Input (2- VB-Audio Virtual Cable)".to_string()),
    });
    assert_eq!(
        app.vbcable_detected_device.as_deref(),
        Some("CABLE Input (2- VB-Audio Virtual Cable)")
    );
    assert_eq!(
        app.selected_vbcable_output.as_deref(),
        Some("CABLE Input (2- VB-Audio Virtual Cable)")
    );
}

#[test]
fn test_format_firewall_status_pill_and_app_state() {
    use crate::state::{format_firewall_status_pill, FirewallCheckStatus};

    assert_eq!(
        format_firewall_status_pill(FirewallCheckStatus::Checking),
        "Checking…"
    );
    assert_eq!(
        format_firewall_status_pill(FirewallCheckStatus::Ok),
        "Firewall OK (UDP 65530–65532)"
    );
    assert_eq!(
        format_firewall_status_pill(FirewallCheckStatus::Blocked),
        "Needs Setup / Blocked"
    );

    let mut app = AudioShareApp::test_instance();
    app.firewall_probe_in_flight = true;
    assert_eq!(app.firewall_check_status(), FirewallCheckStatus::Checking);
    app.firewall_probe_in_flight = false;
    assert_eq!(app.firewall_check_status(), FirewallCheckStatus::Ok);
}

#[test]
fn test_format_web_listener_url_and_client_count() {
    use crate::state::{format_web_listener_client_count, format_web_listener_url};

    assert_eq!(
        format_web_listener_url("192.168.1.42", 8080),
        "http://192.168.1.42:8080/"
    );
    assert_eq!(
        format_web_listener_url("  10.0.0.5 ", 54321),
        "http://10.0.0.5:54321/"
    );
    assert_eq!(
        format_web_listener_url("::1", 8080),
        "http://[::1]:8080/"
    );
    assert_eq!(
        format_web_listener_url("[fe80::1]", 9000),
        "http://[fe80::1]:9000/"
    );

    assert_eq!(format_web_listener_client_count(0), "0 browsers");
    assert_eq!(format_web_listener_client_count(1), "1 browser");
    assert_eq!(format_web_listener_client_count(4), "4 browsers");
}


#[test]
fn test_linux_tray_capability_detection_and_safe_fallback() {
    use crate::tray::{
        detect_linux_tray_capability_from_env, LinuxTrayCapability, TrayAction, TrayController,
        TraySnapshot,
    };

    let headless = detect_linux_tray_capability_from_env(None, None, None);
    assert_eq!(headless, LinuxTrayCapability::HeadlessNoSession);
    assert!(!headless.supports_gtk_tray());
    assert!(headless.reason().contains("headless"));

    let display_only = detect_linux_tray_capability_from_env(Some("   "), Some(":0"), None);
    assert_eq!(display_only, LinuxTrayCapability::DisplayNoDbusBus);
    assert!(!display_only.supports_gtk_tray());
    assert!(display_only.reason().contains("D-Bus"));

    let with_dbus = detect_linux_tray_capability_from_env(
        Some("unix:path=/run/user/1000/bus"),
        None,
        Some("wayland-0"),
    );
    assert_eq!(with_dbus, LinuxTrayCapability::SessionBusNoGtkMainLoop);
    assert!(!with_dbus.supports_gtk_tray());
    assert!(with_dbus.reason().contains("GTK main loop"));

    let mut ctrl = TrayController::noop();
    assert!(!ctrl.is_native_active());
    let snap = TraySnapshot::default();
    assert!(ctrl.sync_snapshot(snap));
    assert!(!ctrl.sync_snapshot(snap));
    ctrl.inject_action_for_test(TrayAction::ToggleMute);
    assert_eq!(ctrl.poll_actions(), vec![TrayAction::ToggleMute]);
}

#[test]
fn test_copy_diagnostics_report_uses_client_msg_label() {
    let mut app = AudioShareApp::test_instance();
    app.host_status_msg = "Host Ready".into();
    app.client_status_msg = "Client Connected".into();

    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ctx| {
        app.copy_diagnostics_report(ctx);
    });
    output.textures_delta.clear();
    let copied = output
        .platform_output
        .commands
        .iter()
        .find_map(|cmd| match cmd {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
        .expect("copy_diagnostics_report must emit CopyText command");

    assert!(
        copied.contains("ClientMsg: Client Connected"),
        "expected 'ClientMsg: Client Connected' in diagnostics report, got:\n{copied}"
    );
    assert!(
        !copied.contains("ClientMg:"),
        "diagnostics report must not contain typo 'ClientMg:', got:\n{copied}"
    );
    assert!(
        copied.contains("HostMsg : Host Ready"),
        "expected 'HostMsg : Host Ready' in diagnostics report, got:\n{copied}"
    );
}

#[test]
fn test_sync_host_telemetry_controls_preserves_usb_ll_across_balanced_audiophile() {
    let mut app = AudioShareApp::test_instance();
    let telemetry = audioshare_host_engine::HostTelemetry::default();

    // Start in Balanced with USB low-latency pacing enabled (subframes = 1).
    app.stream_preset = StreamPreset::Balanced;
    app.usb_low_latency_pacing = true;
    telemetry
        .stream_preset
        .store(StreamPreset::Audiophile.as_u8(), Ordering::Relaxed);
    telemetry
        .configured_subframes_per_packet
        .store(1, Ordering::Relaxed);

    // Balanced -> Audiophile must preserve usb_low_latency_pacing and subframes == 1.
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);
    assert!(
        app.usb_low_latency_pacing,
        "Balanced -> Audiophile must preserve usb_low_latency_pacing"
    );
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1,
        "Balanced -> Audiophile must preserve configured_subframes_per_packet"
    );

    // Audiophile -> Balanced with pacing still enabled must also preserve it.
    telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(
        app.usb_low_latency_pacing,
        "Audiophile -> Balanced must preserve usb_low_latency_pacing"
    );
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1
    );

    // Balanced (with pacing disabled) -> Gaming sets pacing true and subframes == 1.
    app.usb_low_latency_pacing = false;
    telemetry
        .configured_subframes_per_packet
        .store(2, Ordering::Relaxed);
    telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(app.usb_low_latency_pacing);
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        1
    );

    // Gaming -> Balanced reverts pacing to false and subframes == 2.
    telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Balanced);
    assert!(!app.usb_low_latency_pacing);
    assert_eq!(
        telemetry
            .configured_subframes_per_packet
            .load(Ordering::Relaxed),
        2
    );
}

#[test]
fn test_updater_sha256_nist_vectors() {
    assert_eq!(
        updater::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        updater::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        updater::sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        updater::sha256_hex(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
        ),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );
    assert_eq!(
        updater::sha256_hex(&vec![b'a'; 1000]),
        "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
    );

    let tmp_path = std::env::temp_dir().join(format!(
        "audioshare-updater-sha256-test-{}.bin",
        std::process::id()
    ));
    let payload = b"audioshare-ultra-sha256-file-test-payload";
    std::fs::write(&tmp_path, payload).expect("write temp payload");
    let file_hash = updater::sha256_file_hex(&tmp_path).expect("hash temp file");
    let _ = std::fs::remove_file(&tmp_path);
    assert_eq!(file_hash, updater::sha256_hex(payload));
}

#[test]
fn test_updater_semver_and_comparison() {
    assert_eq!(updater::parse_semver("1.2.3"), Some((1, 2, 3)));
    assert_eq!(updater::parse_semver("v1.2.3"), Some((1, 2, 3)));
    assert_eq!(updater::parse_semver("V10.0.4-rc1"), Some((10, 0, 4)));
    assert_eq!(updater::parse_semver("1.2.3+build.99"), Some((1, 2, 3)));
    assert_eq!(updater::parse_semver("  v2.0.1-beta.2  "), Some((2, 0, 1)));
    assert_eq!(updater::parse_semver("1.2"), None);
    assert_eq!(updater::parse_semver("1.2.3.4"), None);
    assert_eq!(updater::parse_semver("v1.x.3"), None);
    assert_eq!(updater::parse_semver(""), None);

    assert!(updater::is_newer_version("1.3.0", "1.2.9"));
    assert!(updater::is_newer_version("v2.0.0", "1.99.99"));
    assert!(updater::is_newer_version("1.2.4-rc1", "1.2.3"));
    assert!(!updater::is_newer_version("1.2.3", "1.2.3"));
    assert!(!updater::is_newer_version("1.2.2", "1.2.3"));
    assert!(!updater::is_newer_version("invalid", "1.2.3"));

    // Malformed prerelease / build metadata suffixes must be rejected.
    assert_eq!(updater::parse_semver("1.3.0-"), None);
    assert_eq!(updater::parse_semver("1.3.0-beta."), None);
    assert_eq!(updater::parse_semver("1.3.0-beta..1"), None);
    assert_eq!(updater::parse_semver("1.3.0+"), None);
    assert_eq!(updater::parse_semver("1.3.0+$$$"), None);
    assert_eq!(updater::parse_semver("1.3.0-alpha+$$$"), None);

    // SemVer 2.0.0 prerelease precedence and build metadata invariance.
    assert!(updater::is_newer_version("1.3.0-beta.2", "1.3.0-beta.1"));
    assert!(updater::is_newer_version("1.3.0-beta.10", "1.3.0-beta.2"));
    assert!(updater::is_newer_version("1.3.0-alpha.beta", "1.3.0-alpha.1"));
    assert!(updater::is_newer_version("1.3.0-alpha.1", "1.3.0-alpha"));
    assert!(updater::is_newer_version("1.3.0", "1.3.0-beta.2"));
    assert!(!updater::is_newer_version("1.3.0-beta.2", "1.3.0"));
    assert!(!updater::is_newer_version("1.3.0-beta.1", "1.3.0-beta.2"));
    assert!(!updater::is_newer_version("1.3.0+build.2", "1.3.0+build.1"));
    assert!(!updater::is_newer_version("1.3.0+build.1", "1.3.0"));
    assert!(!updater::is_newer_version("1.3.0-rc.1+build.9", "1.3.0-rc.1+build.1"));
    assert!(!updater::is_newer_version("1.3.0-", "1.2.9"));
    assert!(!updater::is_newer_version("1.3.0+$$$", "1.2.9"));

    // SemVer 2.0.0 §2 & §9: reject leading zeros in core and numeric prerelease identifiers.
    assert_eq!(updater::parse_semver("01.02.03"), None);
    assert_eq!(updater::parse_semver("1.02.3"), None);
    assert_eq!(updater::parse_semver("1.2.03"), None);
    assert_eq!(updater::parse_semver("1.0.0-01"), None);
    assert!(!updater::is_newer_version("1.0.0-01", "1.0.0-0"));
    assert_eq!(updater::parse_semver("1.0.0-0"), Some((1, 0, 0)));
    assert_eq!(updater::parse_semver("0.0.0"), Some((0, 0, 0)));
}

#[test]
fn test_updater_url_pinning() {
    assert!(updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/latest/download/latest.json"
    ));
    assert!(updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/download/v1.4.0/audioshare-ultra-x86_64.AppImage"
    ));
    assert!(updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0"
    ));

    // Reject HTTP, wrong host, empty suffix, traversal, whitespace, query, fragment, backslash.
    assert!(!updater::is_pinned_release_url(
        "http://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://evil.example.com/esconer/audioshare-ultra/releases/tag/v1.4.0"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/other/audioshare-ultra/releases/tag/v1.4.0"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/../../other/repo"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0?redirect=1"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0#frag"
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0 "
    ));
    assert!(!updater::is_pinned_release_url(
        "https://github.com/esconer/audioshare-ultra/releases/tag\\v1.4.0"
    ));
    for bad in [
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0&calc",
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0|dir",
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0^",
        "https://github.com/esconer/audioshare-ultra/releases/tag/%PATH%",
        "https://github.com/esconer/audioshare-ultra/releases/tag/\"v1.4.0\"",
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0<x>",
        "https://github.com/esconer/audioshare-ultra/releases/tag/(v1.4.0)",
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0!",
    ] {
        assert!(
            !updater::is_pinned_release_url(bad),
            "expected URL to be rejected: {bad}"
        );
    }
}

#[test]
fn test_updater_manifest_parsing() {
    let valid = r#"{
  "schema_version": 1,
  "version": "1.4.0",
  "tag": "v1.4.0",
  "published_at": "2026-12-20T00:00:00Z",
  "release_url": "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0",
  "assets": {
    "windows_x64": {
      "name": "audioshare-ultra-windows-x64.exe",
      "url": "https://github.com/esconer/audioshare-ultra/releases/download/v1.4.0/audioshare-ultra-windows-x64.exe",
      "sha256": "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
      "size": 123456
    },
    "linux_appimage_x64": {
      "name": "audioshare-ultra-x86_64.AppImage",
      "url": "https://github.com/esconer/audioshare-ultra/releases/download/v1.4.0/audioshare-ultra-x86_64.AppImage",
      "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
      "size": 654321
    },
    "android_apk": null
  }
}"#;
    let m = updater::parse_latest_manifest(valid).expect("valid manifest must parse");
    assert_eq!(m.version, "1.4.0");
    assert_eq!(m.tag, "v1.4.0");
    let win = m.windows_x64.expect("windows asset present");
    assert_eq!(win.size, 123456);
    assert_eq!(
        win.sha256,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert!(m.linux_appimage_x64.is_some());
    assert!(m.android_apk.is_none());

    // Reject unpinned release_url
    let bad_release_url = valid.replace(
        "https://github.com/esconer/audioshare-ultra/releases/tag/v1.4.0",
        "https://evil.example.com/tag/v1.4.0",
    );
    assert!(updater::parse_latest_manifest(&bad_release_url).is_err());

    // Reject unpinned asset url
    let bad_asset_url = valid.replace(
        "https://github.com/esconer/audioshare-ultra/releases/download/v1.4.0/audioshare-ultra-windows-x64.exe",
        "http://github.com/esconer/audioshare-ultra/releases/download/v1.4.0/audioshare-ultra-windows-x64.exe",
    );
    assert!(updater::parse_latest_manifest(&bad_asset_url).is_err());

    // Reject short / non-hex sha256
    let bad_sha = valid.replace(
        "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
        "not-a-valid-sha256",
    );
    assert!(updater::parse_latest_manifest(&bad_sha).is_err());

    // Reject malformed JSON
    assert!(updater::parse_latest_manifest("{bad json").is_err());
    // Reject wrong or missing schema_version
    assert!(updater::parse_latest_manifest(&valid.replace("\"schema_version\": 1", "\"schema_version\": 2")).is_err());
    assert!(updater::parse_latest_manifest(&valid.replace("\"schema_version\": 1,\n", "")).is_err());
}

#[test]
fn test_updater_auto_check_24h_throttle() {
    let day = updater::UPDATE_CHECK_INTERVAL_SECS;
    // Disabled -> never check even on first launch or after 10 days.
    assert!(!updater::should_auto_check(false, true, 0, 1_000_000));
    assert!(!updater::should_auto_check(false, true, 100, 100 + day * 10));
    // Active stream -> never auto-check.
    assert!(!updater::should_auto_check(true, false, 0, 1_000_000));
    // Enabled + idle + never checked -> check.
    assert!(updater::should_auto_check(true, true, 0, 1_000_000));
    // Enabled + idle + checked recently -> skip.
    assert!(!updater::should_auto_check(true, true, 1_000_000, 1_000_000 + day - 1));
    // Enabled + idle + 24h elapsed -> check.
    assert!(updater::should_auto_check(true, true, 1_000_000, 1_000_000 + day));
    // Clock skew backward -> do not lock out auto-checks indefinitely.
    assert!(updater::should_auto_check(true, true, 1_000_000, 999_000));
}

#[test]
fn test_updater_settings_round_trip_and_defaults() {
    let mut app = AudioShareApp::test_instance();
    assert!(!app.auto_check_updates);
    assert_eq!(app.last_update_check_epoch_secs, 0);

    // Legacy config without updater keys keeps strict opt-in default OFF.
    app.parse_config_string("dark_mode=true\n");
    assert!(!app.auto_check_updates);
    assert_eq!(app.last_update_check_epoch_secs, 0);

    // Round-trip serialize -> parse.
    app.auto_check_updates = true;
    app.last_update_check_epoch_secs = 1_766_200_000;
    let serialized = app.format_persistent_config();

    let mut reloaded = AudioShareApp::test_instance();
    reloaded.parse_config_string(&serialized);
    assert!(reloaded.auto_check_updates);
    assert_eq!(reloaded.last_update_check_epoch_secs, 1_766_200_000);
}

#[test]
fn test_updater_sha256_block_boundaries_and_large_file() {
    // 55-byte boundary (1-block pad: 55 + 1 + 8 = 64)
    let b55 = vec![b'a'; 55];
    assert_eq!(
        updater::sha256_hex(&b55),
        "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"
    );
    // 56-byte length-spill boundary (2-block pad: 56 + 1 + 8 > 64)
    let b56 = vec![b'a'; 56];
    assert_eq!(
        updater::sha256_hex(&b56),
        "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"
    );
    // 64-byte exact block boundary (2-block pad)
    let b64 = vec![b'a'; 64];
    assert_eq!(
        updater::sha256_hex(&b64),
        "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
    );
    // >64 KiB file streaming boundary (70 KiB)
    let big = vec![0x5Au8; 70 * 1024 + 13];
    let expected = updater::sha256_hex(&big);
    let tmp = std::env::temp_dir().join(format!(
        "as_ultra_sha256_big_{}.bin",
        std::process::id()
    ));
    std::fs::write(&tmp, &big).expect("write big temp file");
    let file_hash = updater::sha256_file_hex(&tmp).expect("hash big temp file");
    let _ = std::fs::remove_file(&tmp);
    assert_eq!(file_hash, expected);
}

#[test]
fn test_updater_json_parser_strict_rfc8259_and_size_guard() {
    let sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let base = format!(
        r#"{{
            "schema_version": 1,
            "version": "1.5.0",
            "tag": "v1.5.0",
            "release_url": "https://github.com/esconer/audioshare-ultra/releases/tag/v1.5.0",
            "assets": {{
                "windows_x64": {{
                    "name": "app.exe",
                    "url": "https://github.com/esconer/audioshare-ultra/releases/download/v1.5.0/app.exe",
                    "sha256": "{sha}",
                    "size": 1024
                }}
            }}
        }}"#
    );
    assert!(updater::parse_latest_manifest(&base).is_ok());

    // Reject \u+041 (non-hex leading '+')
    let bad_hex = base.replace("app.exe", r"\u+041pp.exe");
    assert!(updater::parse_latest_manifest(&bad_hex).is_err());

    // Reject leading-zero JSON numbers, trailing decimal dot, float schema_version, and size == 0
    assert!(updater::parse_latest_manifest(&base.replace("\"size\": 1024", "\"size\": 01024")).is_err());
    assert!(updater::parse_latest_manifest(&base.replace("\"size\": 1024", "\"size\": 1024.")).is_err());
    assert!(updater::parse_latest_manifest(&base.replace("\"schema_version\": 1", "\"schema_version\": 1.0")).is_err());
    assert!(updater::parse_latest_manifest(&base.replace("\"size\": 1024", "\"size\": 0")).is_err());
    assert!(updater::parse_latest_manifest(&base.replace("\"size\": 1024", "\"size\": -1")).is_err());
    assert!(updater::parse_latest_manifest(&base.replace(
        "\"size\": 1024",
        &format!("\"size\": {}", updater::MAX_BINARY_BYTES + 1)
    )).is_err());

    // Valid escaped characters & UTF-16 surrogate pair in non-URL metadata field
    let escaped = base.replace("\"tag\": \"v1.5.0\"", "\"tag\": \"v1.5.0\\u0020\\uD83D\\uDE00\"");
    let parsed = updater::parse_latest_manifest(&escaped).expect("escaped manifest");
    assert_eq!(parsed.tag, "v1.5.0 \u{1F600}");

    // Oversized manifest > 64 KiB rejected
    let huge = format!("{}{}", " ".repeat(updater::MAX_MANIFEST_BYTES + 1), base);
    assert!(updater::parse_latest_manifest(&huge).is_err());

    // Excess nesting depth > 16 rejected
    let deep = format!("{}1{}", "{\"a\":".repeat(20), "}".repeat(20));
    assert!(updater::parse_latest_manifest(&deep).is_err());
}

#[test]
fn test_updater_os_worker_state_transitions() {
    let mut app = AudioShareApp::test_instance();
    app.update_check_in_flight = true;
    app.last_update_check_epoch_secs = 500;

    // Error must clear busy flag and NOT overwrite last_update_check_epoch_secs.
    app.apply_bg_task_result(BgTaskResult::UpdateCheckDone {
        result: Err("network timeout".into()),
        checked_at_epoch_secs: 999,
    });
    assert!(!app.update_check_in_flight);
    assert_eq!(app.last_update_check_epoch_secs, 500);
    assert!(matches!(app.update_status, updater::UpdateUiStatus::Error(_)));

    // UpToDate updates timestamp and status.
    app.update_check_in_flight = true;
    app.apply_bg_task_result(BgTaskResult::UpdateCheckDone {
        result: Ok(updater::UpdateCheckOutcome::UpToDate {
            checked_version: "1.2.0".into(),
        }),
        checked_at_epoch_secs: 1234,
    });
    assert!(!app.update_check_in_flight);
    assert_eq!(app.last_update_check_epoch_secs, 1234);
    assert!(matches!(
        app.update_status,
        updater::UpdateUiStatus::UpToDate { .. }
    ));

    // Install error clears busy flag and keeps force_quit false.
    app.update_install_in_flight = true;
    app.apply_bg_task_result(BgTaskResult::UpdateInstallDone {
        result: Err("SHA-256 mismatch".into()),
    });
    assert!(!app.update_install_in_flight);
    assert!(!app.force_quit);
    assert!(matches!(app.update_status, updater::UpdateUiStatus::Error(_)));
}

#[test]
fn test_updater_stream_guards_and_manual_restart_status() {
    let mut app = AudioShareApp::test_instance();
    let ctx = egui::Context::default();

    // While update_install_in_flight is true, all stream/hotspot start entrypoints are blocked.
    app.update_install_in_flight = true;
    assert!(app.update_blocks_new_starts());
    assert!(app.block_start_for_update());
    app.toggle_host(Some(&ctx));
    assert!(app.host_engine.is_none());
    app.connect_client("127.0.0.1:65530".parse().unwrap(), false);
    assert!(app.client_engine.is_none());
    app.toggle_phone_rx_mode(PhoneRxRoutingMode::PlayOnPcSpeakers, &ctx);
    assert!(!app.phone_mic_task_in_flight);
    app.dispatch_hotspot_start(&ctx);
    assert!(!app.hotspot_task_in_flight);
    app.update_install_in_flight = false;

    // On relaunch failure (using a non-existent path), resources must be shut down,
    // force_quit set true, status set to InstalledManualRestartRequired (NOT InstalledPendingExit),
    // and new starts remain blocked.
    app.update_install_in_flight = true;
    app.apply_bg_task_result(BgTaskResult::UpdateInstallDone {
        result: Ok((
            "Update installed".into(),
            std::path::PathBuf::from("/nonexistent/audioshare-relaunch-missing-bin"),
        )),
    });
    assert!(!app.update_install_in_flight);
    assert!(app.force_quit);
    assert!(app.shutdown_requested.load(Ordering::Acquire));
    assert!(matches!(
        app.update_status,
        updater::UpdateUiStatus::InstalledManualRestartRequired(_)
    ));
    assert!(app.update_blocks_new_starts());
    assert!(app.block_start_for_update());
}

#[test]
fn test_r2_t03_dispatch_update_check_noop_when_manual_restart_or_pending_exit() {
    let ctx = egui::Context::default();

    // InstalledManualRestartRequired must block dispatch_update_check and preserve status.
    let mut app = AudioShareApp::test_instance();
    app.update_status =
        updater::UpdateUiStatus::InstalledManualRestartRequired("exec failed".into());
    app.dispatch_update_check(&ctx);
    assert!(!app.update_check_in_flight);
    assert!(matches!(
        app.update_status,
        updater::UpdateUiStatus::InstalledManualRestartRequired(_)
    ));
    assert!(app.update_blocks_new_starts());

    // InstalledPendingExit must also block dispatch_update_check and preserve status.
    let mut app2 = AudioShareApp::test_instance();
    app2.update_status = updater::UpdateUiStatus::InstalledPendingExit;
    app2.dispatch_update_check(&ctx);
    assert!(!app2.update_check_in_flight);
    assert!(matches!(
        app2.update_status,
        updater::UpdateUiStatus::InstalledPendingExit
    ));
    assert!(app2.update_blocks_new_starts());
}

#[test]
fn test_r3_t03_sync_phone_mic_runtime_state_applies_latest_pin_and_dsp() {
    use super::os_worker::PhoneMicRuntimeTarget;
    use audioshare_protocol::crypto::SessionKey;
    use std::cell::RefCell;

    struct FakePhoneMicTarget {
        rnnoise: RefCell<bool>,
        speaker_bleed_ducking: RefCell<bool>,
        ptt_mode: RefCell<bool>,
        ptt_active: RefCell<bool>,
        pickup_mode: RefCell<audioshare_host_engine::virtual_mic::MicPickupMode>,
        gate_threshold_db: RefCell<i8>,
        session_key: RefCell<Option<SessionKey>>,
        session_key_updates: RefCell<usize>,
        input_gain_db: RefCell<i8>,
    }

    impl PhoneMicRuntimeTarget for FakePhoneMicTarget {
        fn set_rnnoise_enabled(&self, enabled: bool) {
            *self.rnnoise.borrow_mut() = enabled;
        }
        fn set_speaker_bleed_ducking(&self, enabled: bool) {
            *self.speaker_bleed_ducking.borrow_mut() = enabled;
        }
        fn set_ptt_mode(&self, enabled: bool) {
            *self.ptt_mode.borrow_mut() = enabled;
        }
        fn set_ptt_active(&self, active: bool) {
            *self.ptt_active.borrow_mut() = active;
        }
        fn set_pickup_mode(&self, mode: audioshare_host_engine::virtual_mic::MicPickupMode) {
            *self.pickup_mode.borrow_mut() = mode;
        }
        fn set_gate_threshold_db(&self, db: i8) {
            *self.gate_threshold_db.borrow_mut() = db;
        }
        fn set_input_gain_db(&self, db: i8) {
            *self.input_gain_db.borrow_mut() = db;
        }
        fn set_session_key(&self, key: Option<SessionKey>) {
            *self.session_key.borrow_mut() = key;
            *self.session_key_updates.borrow_mut() += 1;
        }
    }

    let mut app = AudioShareApp::test_instance();
    app.enable_pin_encryption = true;
    app.pairing_pin = " 4829 ".into();
    app.phone_rx_rnnoise = true;
    app.phone_rx_speaker_bleed_ducking = true;
    app.phone_rx_ptt_mode = true;
    app.phone_rx_ptt_active = true;

    let target = FakePhoneMicTarget {
        rnnoise: RefCell::new(false),
        speaker_bleed_ducking: RefCell::new(false),
        ptt_mode: RefCell::new(false),
        ptt_active: RefCell::new(false),
        pickup_mode: RefCell::new(audioshare_host_engine::virtual_mic::MicPickupMode::Close),
        gate_threshold_db: RefCell::new(-45),
        session_key: RefCell::new(None),
        session_key_updates: RefCell::new(0),
        input_gain_db: RefCell::new(0),
    };

    app.phone_rx_pickup_mode = audioshare_host_engine::virtual_mic::MicPickupMode::Far;
    app.phone_rx_gate_threshold_db = -52;
    app.phone_rx_input_gain_db = 18;
    app.sync_phone_mic_runtime_state(&target);
    assert!(*target.rnnoise.borrow());
    assert!(*target.speaker_bleed_ducking.borrow());
    assert!(*target.ptt_mode.borrow());
    assert!(*target.ptt_active.borrow());
    assert_eq!(
        *target.pickup_mode.borrow(),
        audioshare_host_engine::virtual_mic::MicPickupMode::Far
    );
    assert_eq!(*target.gate_threshold_db.borrow(), -52);
    assert_eq!(*target.input_gain_db.borrow(), 18);
    assert_eq!(*target.session_key_updates.borrow(), 1);
    assert!(target.session_key.borrow().is_some());
    assert!(
        target.session_key.borrow().as_ref() == Some(&SessionKey::from_pin("4829")),
        "expected trimmed PIN session key to match"
    );

    // Turning off encryption while a start/restart is in flight must clear the key.
    app.enable_pin_encryption = false;
    app.phone_rx_rnnoise = false;
    app.phone_rx_speaker_bleed_ducking = false;
    app.phone_rx_ptt_active = false;
    app.sync_phone_mic_runtime_state(&target);
    assert!(!*target.rnnoise.borrow());
    assert!(!*target.speaker_bleed_ducking.borrow());
    assert!(*target.ptt_mode.borrow());
    assert!(!*target.ptt_active.borrow());
    assert_eq!(*target.session_key_updates.borrow(), 2);
    assert!(target.session_key.borrow().is_none());

    // Blank/whitespace PIN with encryption enabled must also yield None.
    app.enable_pin_encryption = true;
    app.pairing_pin = "   ".into();
    assert!(app.current_phone_mic_session_key().is_none());
}

#[test]
fn test_update_install_blocked_by_in_flight_start_tasks_and_guards_hotspot() {
    let ctx = egui::Context::default();
    let offer_asset = updater::UpdateAsset {
        name: "audioshare-ultra-gui-linux-x86_64.AppImage".into(),
        url: "https://github.com/esconer/audioshare-ultra/releases/download/v9.9.9/app.AppImage"
            .into(),
        sha256: "0".repeat(64),
        size: 1024,
    };
    let cap = updater::InstallCapability::LinuxAppImage(std::path::PathBuf::from(
        "/tmp/does-not-exist.AppImage",
    ));

    for flag in 0..5 {
        let mut app = AudioShareApp::test_instance();
        match flag {
            0 => app.phone_mic_task_in_flight = true,
            1 => app.hotspot_task_in_flight = true,
            2 => app.app_route_task_in_flight = true,
            3 => app.firewall_task_in_flight = true,
            _ => app.snapshot_export_in_flight = true,
        }
        app.dispatch_update_install(offer_asset.clone(), cap.clone(), &ctx);
        assert!(
            !app.update_install_in_flight,
            "dispatch_update_install must stay blocked for in-flight flag {flag}"
        );
        assert!(app.update_install_handle.is_none());
    }

    // HotspotStart completing after InstalledManualRestartRequired must be discarded.
    let mut app = AudioShareApp::test_instance();
    app.hotspot_task_in_flight = true;
    app.direct_hotspot_active = true;
    app.hotspot_status = "unchanged".into();
    app.update_status =
        updater::UpdateUiStatus::InstalledManualRestartRequired("relaunch failed".into());
    app.apply_bg_task_result(os_worker::BgTaskResult::HotspotStart {
        result: Err("late failure".into()),
    });
    assert!(!app.hotspot_task_in_flight);
    assert!(!app.direct_hotspot_active);
    assert_eq!(app.hotspot_status, "unchanged");

    // HotspotStart completing after shutdown_requested must be discarded.
    let mut app2 = AudioShareApp::test_instance();
    app2.hotspot_task_in_flight = true;
    app2.direct_hotspot_active = true;
    app2.hotspot_status = "unchanged".into();
    app2.shutdown_requested.store(true, Ordering::Release);
    app2.apply_bg_task_result(os_worker::BgTaskResult::HotspotStart {
        result: Err("late failure".into()),
    });
    assert!(!app2.hotspot_task_in_flight);
    assert!(!app2.direct_hotspot_active);
    assert_eq!(app2.hotspot_status, "unchanged");
}

#[test]
fn test_updater_create_exclusive_temp_file_rejects_existing_path() {
    let dir = std::env::temp_dir().join(format!(
        "audioshare_updater_excl_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("update.tmp");
    std::fs::write(&path, b"preexisting").unwrap();
    assert!(
        updater::create_exclusive_temp_file_for_test(&path).is_err(),
        "exclusive temp file creation must refuse pre-existing paths"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_windows_bt_vlc_sync_card_helpers() {
    assert_eq!(format_windows_bt_vlc_sync_steps(0), None);
    let steps = format_windows_bt_vlc_sync_steps(300).expect("non-zero delay produces steps");
    assert!(steps.contains("VLC"), "missing VLC mention: {steps}");
    assert!(
        steps.contains("Tools → Track Synchronization → Audio track synchronization"),
        "missing VLC menu path: {steps}"
    );
    assert!(steps.contains("-300 ms"), "missing negative offset: {steps}");

    assert!(!should_show_windows_bt_sync_card(0, false));
    assert!(!should_show_windows_bt_sync_card(40, false));
    assert!(should_show_windows_bt_sync_card(41, false));
    assert!(should_show_windows_bt_sync_card(300, false));
    assert!(!should_show_windows_bt_sync_card(300, true));
}

#[test]
fn test_vbcable_onboarding_card_gating_and_dismiss() {
    // Hidden on unrelated mode with no VB-Cable error.
    assert!(!should_show_vbcable_onboarding_card(
        false,
        "Idle — ready",
        false
    ));
    // Shown when user is trying Virtual Mic mode.
    assert!(should_show_vbcable_onboarding_card(
        true,
        "Idle — ready",
        false
    ));
    // Shown on VB-Cable missing/open error even outside Virtual Mic mode.
    assert!(should_show_vbcable_onboarding_card(
        false,
        "Error: VB-Cable output device not found",
        false
    ));
    // Always hidden once user clicks close/dismiss.
    assert!(!should_show_vbcable_onboarding_card(
        true,
        "Error: VB-Cable output device not found",
        true
    ));
}

#[test]
fn test_no_audio_output_and_muted_banner_gating_and_dismiss() {
    // No-audio-output banner: shown only when live, not test tone, missing endpoint, and not dismissed.
    assert!(!should_show_no_audio_output_banner(false, false, true, false));
    assert!(!should_show_no_audio_output_banner(true, true, true, false));
    assert!(!should_show_no_audio_output_banner(true, false, false, false));
    assert!(should_show_no_audio_output_banner(true, false, true, false));
    assert!(!should_show_no_audio_output_banner(true, false, true, true));

    let win_no_out = format_no_audio_output_banner(true);
    assert!(win_no_out.contains("CABLE Input"));
    let lin_no_out = format_no_audio_output_banner(false);
    assert!(lin_no_out.contains("Virtual Speaker"));

    // Muted-output banner: only when live, endpoint exists, muted, silent VU, and not dismissed.
    assert!(!should_show_os_output_muted_banner(false, false, false, true, 0, false));
    assert!(!should_show_os_output_muted_banner(true, true, false, true, 0, false));
    assert!(!should_show_os_output_muted_banner(true, false, true, true, 0, false));
    assert!(!should_show_os_output_muted_banner(true, false, false, false, 0, false));
    assert!(!should_show_os_output_muted_banner(true, false, false, true, 12, false));
    assert!(should_show_os_output_muted_banner(true, false, false, true, 0, false));
    assert!(!should_show_os_output_muted_banner(true, false, false, true, 0, true));

    let win_muted = format_os_output_muted_banner(true);
    assert!(win_muted.contains("CABLE Input"));
    let lin_muted = format_os_output_muted_banner(false);
    assert!(lin_muted.contains("Virtual Speaker"));
}

#[test]
fn test_cinematic_lipsync_opt_in_default_off_and_persistence_round_trip() {
    let mut app = AudioShareApp::test_instance();
    assert!(!app.enable_media_lipsync_server);
    assert!(!app.cinematic_mode);
    assert!(!app.vlc_auto_sync);
    assert!(app.lipsync_server.is_none());
    assert!(app.vlc_bridge.is_none());

    // Legacy config without cinema keys keeps strict opt-in default OFF.
    app.parse_config_string("dark_mode=true\n");
    assert!(!app.enable_media_lipsync_server);
    assert!(!app.cinematic_mode);

    // Safety invariant: cinematic_mode=true with enable_media_lipsync_server=false forces OFF.
    app.parse_config_string("enable_media_lipsync_server=false\ncinematic_mode=true\n");
    assert!(!app.enable_media_lipsync_server);
    assert!(!app.cinematic_mode);

    // Full round-trip when opt-in is enabled.
    app.enable_media_lipsync_server = true;
    app.cinematic_mode = true;
    app.vlc_auto_sync = true;
    app.vlc_http_password = "cinema_pass".to_string();
    let serialized = app.format_persistent_config();
    let mut reloaded = AudioShareApp::test_instance();
    reloaded.parse_config_string(&serialized);
    assert!(reloaded.enable_media_lipsync_server);
    assert!(reloaded.cinematic_mode);
    assert!(reloaded.vlc_auto_sync);
    assert_eq!(reloaded.vlc_http_password, "cinema_pass");
}

#[test]
fn test_cinematic_mode_switching_preset_or_disabling_opt_in_resets_delay() {
    let mut app = AudioShareApp::test_instance();
    app.enable_media_lipsync_server = true;
    app.cinematic_mode = true;
    app.lipsync_state.publish(LipsyncSnapshot {
        total_latency_ms: 280,
        rtt_half_ms: 15,
        jitter_ms: 65,
        hw_output_ms: 200,
        bt_active: true,
        scan_shield_active: false,
        active_peers: 1,
        streaming: true,
    });
    assert_eq!(app.lipsync_state.load().recommended_audio_delay_ms(), -280);

    // Switching back to Balanced exits Cinematic Mode and resets published delay to 0.
    app.apply_stream_preset(StreamPreset::Balanced);
    assert!(!app.cinematic_mode);
    assert!(app.lipsync_server.is_none());
    assert!(app.vlc_bridge.is_none());
    assert_eq!(app.lipsync_state.load().recommended_audio_delay_ms(), 0);

    // Disabling opt-in also guarantees cinematic_mode is cleared.
    app.cinematic_mode = true;
    app.set_media_lipsync_server_enabled(false);
    assert!(!app.enable_media_lipsync_server);
    assert!(!app.cinematic_mode);
    assert!(app.lipsync_server.is_none());
    assert!(app.vlc_bridge.is_none());
    assert_eq!(app.lipsync_state.load().recommended_audio_delay_ms(), 0);
}

#[test]
fn test_quality_profile_change_to_lossless_exits_cinematic_mode() {
    let mut app = AudioShareApp::test_instance();
    app.enable_media_lipsync_server = true;
    app.cinematic_mode = true;
    app.lipsync_state.publish(LipsyncSnapshot {
        total_latency_ms: 210,
        rtt_half_ms: 10,
        jitter_ms: 20,
        hw_output_ms: 180,
        bt_active: true,
        scan_shield_active: false,
        active_peers: 1,
        streaming: true,
    });
    assert_eq!(app.lipsync_state.load().recommended_audio_delay_ms(), -210);

    app.sync_stream_preset_from_quality_profile(QualityProfile::StudioLossless);
    assert_eq!(app.stream_preset, StreamPreset::Audiophile);
    assert!(!app.cinematic_mode);
    assert!(app.lipsync_server.is_none());
    assert!(app.vlc_bridge.is_none());
    assert_eq!(app.lipsync_state.load().recommended_audio_delay_ms(), 0);
}

#[test]
fn test_phone_rx_pickup_mode_and_gate_threshold_persistence_and_clamping() {
    use audioshare_host_engine::virtual_mic::{
        MicPickupMode, MIC_GATE_THRESHOLD_DEFAULT_DB, MIC_GATE_THRESHOLD_MAX_DB,
        MIC_GATE_THRESHOLD_MIN_DB,
    };

    let mut app = AudioShareApp::test_instance();
    assert_eq!(app.phone_rx_pickup_mode, MicPickupMode::Auto);
    assert_eq!(app.phone_rx_gate_threshold_db, MIC_GATE_THRESHOLD_DEFAULT_DB);

    for (mode, thresh) in [
        (MicPickupMode::Auto, -45),
        (MicPickupMode::Close, -35),
        (MicPickupMode::Far, -58),
        (MicPickupMode::Raw, -65),
    ] {
        app.phone_rx_pickup_mode = mode;
        app.phone_rx_gate_threshold_db = thresh;
        let serialized = app.format_persistent_config();
        let mut reloaded = AudioShareApp::test_instance();
        reloaded.parse_config_string(&serialized);
        assert_eq!(reloaded.phone_rx_pickup_mode, mode);
        assert_eq!(reloaded.phone_rx_gate_threshold_db, thresh);
    }

    // Out-of-range values clamp cleanly.
    let mut clamped_low = AudioShareApp::test_instance();
    clamped_low.parse_config_string("phone_rx_pickup_mode=99\nphone_rx_gate_threshold_db=-120\n");
    assert_eq!(clamped_low.phone_rx_pickup_mode, MicPickupMode::Auto);
    assert_eq!(clamped_low.phone_rx_gate_threshold_db, MIC_GATE_THRESHOLD_MIN_DB);

    let mut clamped_high = AudioShareApp::test_instance();
    clamped_high.parse_config_string("phone_rx_pickup_mode=250\nphone_rx_gate_threshold_db=200\n");
    assert_eq!(clamped_high.phone_rx_pickup_mode, MicPickupMode::Auto);
    assert_eq!(clamped_high.phone_rx_gate_threshold_db, MIC_GATE_THRESHOLD_MAX_DB);

    let mut overflow_low = AudioShareApp::test_instance();
    overflow_low.parse_config_string("phone_rx_pickup_mode=abc\nphone_rx_gate_threshold_db=-200\n");
    assert_eq!(overflow_low.phone_rx_pickup_mode, MicPickupMode::Auto);
    assert_eq!(overflow_low.phone_rx_gate_threshold_db, MIC_GATE_THRESHOLD_MIN_DB);

    let mut legacy = AudioShareApp::test_instance();
    legacy.parse_config_string("phone_rx_rnnoise=true\n");
    assert_eq!(legacy.phone_rx_pickup_mode, MicPickupMode::Auto);
    assert_eq!(legacy.phone_rx_gate_threshold_db, MIC_GATE_THRESHOLD_DEFAULT_DB);
    assert!(!legacy.phone_rx_speaker_bleed_ducking);
}

#[test]
fn test_phone_rx_input_gain_persistence_and_clamping() {
    use audioshare_host_engine::virtual_mic::{
        MIC_INPUT_GAIN_DEFAULT_DB, MIC_INPUT_GAIN_MAX_DB, MIC_INPUT_GAIN_MIN_DB,
    };

    let mut app = AudioShareApp::test_instance();
    assert_eq!(app.phone_rx_input_gain_db, MIC_INPUT_GAIN_DEFAULT_DB);

    for gain in [0, 6, 12, 18, 24] {
        app.phone_rx_input_gain_db = gain;
        let serialized = app.format_persistent_config();
        let mut reloaded = AudioShareApp::test_instance();
        reloaded.parse_config_string(&serialized);
        assert_eq!(reloaded.phone_rx_input_gain_db, gain);
    }

    let mut low = AudioShareApp::test_instance();
    low.parse_config_string("phone_rx_input_gain_db=-12\n");
    assert_eq!(low.phone_rx_input_gain_db, MIC_INPUT_GAIN_MIN_DB);

    let mut high = AudioShareApp::test_instance();
    high.parse_config_string("phone_rx_input_gain_db=99\n");
    assert_eq!(high.phone_rx_input_gain_db, MIC_INPUT_GAIN_MAX_DB);

    let mut invalid = AudioShareApp::test_instance();
    invalid.parse_config_string("phone_rx_input_gain_db=abc\n");
    assert_eq!(invalid.phone_rx_input_gain_db, MIC_INPUT_GAIN_DEFAULT_DB);
}

#[test]
fn test_client_transport_badge_distinguishes_adb_and_tether() {
    use crate::host_views::client_transport_badge;
    use std::net::IpAddr;

    let wifi_ip: IpAddr = "192.168.1.50".parse().unwrap();
    let adb_v4: IpAddr = "127.0.0.1".parse().unwrap();
    let adb_v6: IpAddr = "::1".parse().unwrap();
    let adb_v4_mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
    let tether_legacy: IpAddr = "192.168.42.129".parse().unwrap();
    let tether_android11: IpAddr = "10.42.0.55".parse().unwrap();

    assert_eq!(client_transport_badge(false, wifi_ip), "Wi-Fi");
    assert_eq!(client_transport_badge(true, adb_v4), "USB · ADB");
    assert_eq!(client_transport_badge(true, adb_v6), "USB · ADB");
    assert_eq!(client_transport_badge(true, adb_v4_mapped), "USB · ADB");
    assert_eq!(client_transport_badge(true, tether_legacy), "USB · Tether");
    assert_eq!(client_transport_badge(true, tether_android11), "USB · Tether");
}

#[test]
fn test_activate_cinematic_mode_bind_failure_preserves_error_and_pipewire_sync() {
    let blocker = std::net::TcpListener::bind(("127.0.0.1", DEFAULT_LIPSYNC_SYNC_PORT))
        .expect("bind blocker on DEFAULT_LIPSYNC_SYNC_PORT");

    let mut app = AudioShareApp::test_instance();
    app.enable_media_lipsync_server = true;
    app.vlc_auto_sync = false;
    app.activate_cinematic_mode();

    assert!(app.lipsync_server.is_none());
    assert!(app.vlc_bridge.is_none());
    let toast_msg = app
        .toast
        .as_ref()
        .map(|(m, _)| m.as_str())
        .expect("error toast should be set");
    assert!(
        toast_msg.contains("unavailable"),
        "expected bind error toast, got: {toast_msg}"
    );
    assert!(
        !toast_msg.contains("Cinematic Mode active"),
        "error toast must not be overwritten: {toast_msg}"
    );
    assert!(
        !app.should_suppress_pipewire_lipsync_now(),
        "PipeWire lip-sync must not be suppressed when neither lipsync_server nor vlc_bridge is active"
    );

    drop(blocker);
}

#[test]
fn test_reclaim_pending_deferred_null_sink_module_from_queued_and_in_flight() {
    let mut app = AudioShareApp::test_instance();
    app.pending_restore_deferred_module = Some("42".into());
    assert_eq!(
        app.reclaim_pending_deferred_null_sink_module().as_deref(),
        Some("42")
    );
    assert!(app.pending_restore_deferred_module.is_none());

    *app.in_flight_restore_deferred_module.lock().unwrap() = Some("99".into());
    assert_eq!(
        app.reclaim_pending_deferred_null_sink_module().as_deref(),
        Some("99")
    );
    assert!(app.in_flight_restore_deferred_module.lock().unwrap().is_none());
    assert!(app.reclaim_pending_deferred_null_sink_module().is_none());
}

#[test]
fn test_remote_preset_change_clears_cinematic_mode() {
    let mut app = AudioShareApp::test_instance();
    app.enable_media_lipsync_server = true;
    app.stream_preset = StreamPreset::Balanced;
    app.cinematic_mode = true;

    let telemetry = audioshare_host_engine::HostTelemetry::new();
    telemetry
        .stream_preset
        .store(StreamPreset::Gaming.as_u8(), Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(
        !app.cinematic_mode,
        "remote host transition to Gaming must clear cinematic_mode"
    );

    // Sibling client-side host sync path.
    app.stream_preset = StreamPreset::Balanced;
    app.cinematic_mode = true;
    let packed: u64 = (1u64 << 16) | (StreamPreset::Gaming.as_u8() as u64);
    assert!(app.apply_client_host_synced_state_with_host_active(packed, false));
    assert_eq!(app.stream_preset, StreamPreset::Gaming);
    assert!(
        !app.cinematic_mode,
        "client host-synced transition to Gaming must clear cinematic_mode"
    );

    // Direct Gaming Hard Lock toggle ON while in Cinematic Mode must clear cinematic_mode.
    app.apply_stream_preset(StreamPreset::Balanced);
    app.cinematic_mode = true;
    app.gaming_hard_lock = true;
    app.apply_gaming_hard_lock_toggle_with_host(Some(&telemetry));
    assert!(
        !app.cinematic_mode,
        "toggling gaming_hard_lock ON must clear cinematic_mode"
    );

    // Remote telemetry host_gaming_lock=true with Balanced preset must also clear cinematic_mode.
    app.apply_stream_preset(StreamPreset::Balanced);
    app.cinematic_mode = true;
    telemetry
        .stream_preset
        .store(StreamPreset::Balanced.as_u8(), Ordering::Relaxed);
    telemetry.host_gaming_lock.store(true, Ordering::Relaxed);
    app.sync_host_telemetry_controls(&telemetry);
    assert!(
        !app.cinematic_mode,
        "remote host_gaming_lock=true must clear cinematic_mode"
    );
}

#[test]
fn test_gui_cfg_missing_pairing_pin_generates_random_and_disables_encryption() {
    let mut app = AudioShareApp::test_instance();
    app.pairing_pin = "4829".into();
    app.enable_pin_encryption = true;
    app.parse_config_string("dark_mode=true\nenable_pin_encryption=true\n");
    assert!(
        !app.enable_pin_encryption,
        "omitted pairing_pin must disable enable_pin_encryption"
    );
    assert_ne!(
        app.pairing_pin, "4829",
        "omitted pairing_pin must replace static default with a fresh random PIN"
    );
    assert_eq!(app.pairing_pin.len(), 6);
    assert!(app.pairing_pin.chars().all(|c| c.is_ascii_digit()));
}

#[test]
fn test_gui_cfg_hotspot_ssid_pass_preserves_leading_trailing_whitespace_roundtrip() {
    let mut app = AudioShareApp::test_instance();
    app.hotspot_ssid = "  Studio 5G  ".into();
    app.hotspot_pass = " secret pass ".into();
    let serialized = app.format_persistent_config();

    let mut reloaded = AudioShareApp::test_instance();
    reloaded.parse_config_string(&serialized);
    assert_eq!(reloaded.hotspot_ssid, "  Studio 5G  ");
    assert_eq!(reloaded.hotspot_pass, " secret pass ");

    // Embedded CR/LF must still be stripped to prevent config-key injection.
    reloaded.parse_config_string("hotspot_ssid= MyNet\r\nhotspot_pass= pw \r\n");
    assert_eq!(reloaded.hotspot_ssid, " MyNet");
    assert_eq!(reloaded.hotspot_pass, " pw ");
}

#[test]
fn test_gui_ui_phone_mic_sync_skips_pbkdf2_when_pin_unchanged_and_applies_when_changed() {
    use super::os_worker::PhoneMicRuntimeTarget;
    use audioshare_protocol::crypto::SessionKey;
    use std::cell::RefCell;

    struct CountingTarget {
        rnnoise: RefCell<bool>,
        session_key_updates: RefCell<usize>,
        last_key: RefCell<Option<SessionKey>>,
    }
    impl PhoneMicRuntimeTarget for CountingTarget {
        fn set_rnnoise_enabled(&self, enabled: bool) {
            *self.rnnoise.borrow_mut() = enabled;
        }
        fn set_speaker_bleed_ducking(&self, _enabled: bool) {}
        fn set_ptt_mode(&self, _enabled: bool) {}
        fn set_ptt_active(&self, _active: bool) {}
        fn set_pickup_mode(&self, _mode: audioshare_host_engine::virtual_mic::MicPickupMode) {}
        fn set_gate_threshold_db(&self, _db: i8) {}
        fn set_input_gain_db(&self, _db: i8) {}
        fn set_session_key(&self, key: Option<SessionKey>) {
            *self.last_key.borrow_mut() = key;
            *self.session_key_updates.borrow_mut() += 1;
        }
    }

    let mut app = AudioShareApp::test_instance();
    app.enable_pin_encryption = true;
    app.pairing_pin = " 90210 ".into();
    app.phone_rx_rnnoise = true;
    let target = CountingTarget {
        rnnoise: RefCell::new(false),
        session_key_updates: RefCell::new(0),
        last_key: RefCell::new(None),
    };

    // Unchanged PIN snapshot -> DSP applied, PBKDF2 / set_session_key skipped.
    app.sync_phone_mic_runtime_state_if_needed(&target, true);
    assert!(*target.rnnoise.borrow());
    assert_eq!(*target.session_key_updates.borrow(), 0);

    // Changed PIN snapshot -> set_session_key IS applied.
    app.pairing_pin = "654321".into();
    let dispatched_pin = Some(Some("90210".to_string()));
    let pin_unchanged = dispatched_pin
        .as_ref()
        .is_some_and(|p| p == &app.effective_phone_mic_pin());
    assert!(!pin_unchanged);
    app.sync_phone_mic_runtime_state_if_needed(&target, pin_unchanged);
    assert_eq!(*target.session_key_updates.borrow(), 1);
    assert!(target.last_key.borrow().as_ref() == Some(&SessionKey::from_pin("654321")));
}

