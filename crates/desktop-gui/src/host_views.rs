//! Host-mode Broadcast (TX) and Phone-to-PC (RX) workspace views.

use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Instant;

use audioshare_host_engine::app_routing::AudioAppEntry;
use audioshare_host_engine::virtual_mic::PhoneRxRoutingMode;
use audioshare_host_engine::{
    ConnectedClient, DEFAULT_PORT, MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS,
};
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::sync_and_eq::build_qr_connect_uri;
use eframe::egui;

#[cfg(target_os = "windows")]
use super::state::{
    format_windows_bt_lipsync_hint, format_windows_bt_vlc_sync_steps,
    should_show_vbcable_fallback_banner, should_show_vbcable_onboarding_card,
    should_show_windows_bt_sync_card,
};
use super::state::{
    format_host_hardware_delay_banner,
    format_host_rejected_handshake_banner, format_legacy_v2_mismatch_banner,
    format_no_audio_output_banner, format_os_output_muted_banner,
    format_phone_mic_auth_banner, format_web_listener_client_count,
    is_sonar_probe_ready, should_recommend_group_sync, should_show_ap_isolation_hint,
    should_show_no_audio_output_banner, should_show_os_output_muted_banner, ActiveModal,
    WorkspaceTab, DEFAULT_GROUP_SYNC_TRIM_MS,
};
use super::ui_widgets as uw;
use super::AudioShareApp;

impl AudioShareApp {
    // =====================================================================
    // WORKSPACE 1: BROADCAST (HOST TX)
    // =====================================================================
    pub(crate) fn render_broadcast_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let host_live = self.host_engine.is_some();
        let clients = self
            .host_engine
            .as_ref()
            .map(|h| h.connected_clients())
            .unwrap_or_default();
        let peer_count = clients.len();

        let source_label: Cow<'static, str> = self
            .selected_app_idx
            .and_then(|i| self.audio_apps.get(i))
            .map(|a| Cow::Owned(format!("App: {}", a.name)))
            .unwrap_or(Cow::Borrowed("All System Audio"));

        let codec_label: Cow<'static, str> = match self.quality_profile {
            QualityProfile::SmartAuto => Cow::Borrowed("Smart Auto"),
            QualityProfile::StudioLossless => Cow::Borrowed("PCM 16-bit"),
            QualityProfile::StudioLossless24Bit => Cow::Borrowed("PCM 24-bit"),
            QualityProfile::LowLatencyCompressed => {
                Cow::Owned(format!("Smooth · {}k", self.target_bitrate_kbps))
            }
            QualityProfile::MaxStability24Ghz => {
                let eff = self.target_bitrate_kbps.clamp(96, 160);
                Cow::Owned(format!("Max Range · {eff}k"))
            }
        };

        // 1. Signal-Flow Micro-Schematic + Source Picker Trigger
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                let src_btn_lbl: Cow<'static, str> = match &source_label {
                    Cow::Borrowed("All System Audio") => Cow::Borrowed("Source: All System Audio ▾"),
                    other => Cow::Owned(format!("Source: {other} ▾")),
                };
                if uw::pill_choice_colored(
                    ui,
                    dark,
                    self.show_source_picker || self.selected_app_idx.is_some(),
                    &src_btn_lbl,
                    Some(p.sig_cyan),
                ) {
                    self.show_source_picker = !self.show_source_picker;
                    if self.show_source_picker && self.audio_apps.is_empty() {
                        self.dispatch_refresh_audio_apps(ui.ctx());
                    }
                }
                ui.add_space(6.0);
                uw::draw_signal_flow_schematic(
                    ui,
                    dark,
                    host_live,
                    &source_label,
                    &codec_label,
                    DEFAULT_PORT,
                    peer_count,
                    self.loopback_risk_now(),
                );
            });

            if self.show_source_picker {
                ui.add_space(6.0);
                ui.separator();
                let mut restore_clicked = false;
                let mut route_app_clicked: Option<AudioAppEntry> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Per-App Isolation:")
                            .size(11.5)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.add_enabled_ui(!self.app_route_task_in_flight, |ui| {
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.selected_app_idx.is_none(),
                            "All System Audio",
                        ) {
                            restore_clicked = true;
                        }
                    });
                    let refresh_lbl = if self.audio_apps_task_in_flight {
                        "Scanning…"
                    } else {
                        "Refresh Apps"
                    };
                    if ui
                        .add_enabled(
                            !self.audio_apps_task_in_flight,
                            egui::Button::new(refresh_lbl),
                        )
                        .clicked()
                    {
                        self.dispatch_refresh_audio_apps(ui.ctx());
                    }
                    if ui.small_button("Close").clicked() {
                        self.show_source_picker = false;
                    }
                });
                if !self.audio_apps.is_empty() {
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!self.app_route_task_in_flight, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for (idx, app) in self.audio_apps.iter().enumerate() {
                                let selected = self.selected_app_idx == Some(idx);
                                if uw::pill_choice(
                                    ui,
                                    dark,
                                    selected,
                                    &format!("{} ({})", app.name, app.pid),
                                ) {
                                    route_app_clicked = Some(app.clone());
                                }
                            }
                        });
                    });
                }
                if restore_clicked {
                    self.dispatch_restore_all_apps(Some(ui.ctx()));
                } else if let Some(app) = route_app_clicked {
                    self.dispatch_route_single_app(app, ui.ctx());
                }
                if !self.app_route_status.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.app_route_status)
                            .size(11.0)
                            .color(p.muted_text),
                    );
                }
            }
        });

        // 2. Real Warning & Safety Banners (Loopback Guard, BT/HW Delay, Win Firewall, V2 Mismatch)
        self.render_broadcast_banners(ui);

        ui.add_space(8.0);

        // 3. Responsive 2-column -> 1-column deck (< 860px collapses)
        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_broadcast_left_column(&mut cols[0], host_live);
                self.render_broadcast_right_column(&mut cols[1], &clients);
            });
        } else {
            self.render_broadcast_left_column(ui, host_live);
            ui.add_space(8.0);
            self.render_broadcast_right_column(ui, &clients);
        }
    }

    fn render_broadcast_banners(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // Loopback Feedback Guard (Broadcast All System Audio + Phone -> Speakers)
        if self.loopback_risk_now() {
            ui.add_space(6.0);
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "Loopback Feedback Risk: Broadcasting All System Audio while Phone → Speakers is active can create an echo loop.",
                            )
                            .size(11.5)
                            .strong()
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Stop Phone → Spk"),
                            )
                            .clicked()
                        {
                            let ctx = ui.ctx().clone();
                            self.dispatch_phone_mic_stop(&ctx);
                        }
            });
        }

        // Hardware / Bluetooth delay banner (reads host telemetry so Wi-Fi FIFO
        // and packetization match what `logic()` actually applies).
        let bt_delay = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.max_client_bt_delay_ms.load(Ordering::Relaxed))
            .unwrap_or(0);
        let downstream_delay = self
            .host_engine
            .as_ref()
            .map(|h| {
                h.telemetry
                    .max_client_downstream_delay_ms
                    .load(Ordering::Relaxed)
            })
            .unwrap_or(0);
        let total_lipsync = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.video_lipsync_offset_ms())
            .unwrap_or(0);
        let bt_10ms_gate_active = self
            .host_engine
            .as_ref()
            .map(|h| h.telemetry.bt_10ms_gate_active.load(Ordering::Relaxed))
            .unwrap_or(false);
        let usb_cable_ready = self
            .adb_watcher
            .as_ref()
            .map(|w| w.usb_device_connected.load(Ordering::Relaxed))
            .unwrap_or(false);

        if bt_10ms_gate_active || usb_cable_ready {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if bt_10ms_gate_active {
                    uw::status_pill(
                        ui,
                        "BT 10ms Gate Active — smooth 10 ms Opus framing for Bluetooth earbuds",
                        p.ok_bg,
                        p.ok_fg,
                    );
                }
                if usb_cable_ready {
                    uw::status_pill(
                        ui,
                        "USB Cable Ready (ADB) — zero-jitter USB link detected",
                        uw::with_alpha(p.sig_cyan, 30),
                        p.sig_cyan,
                    );
                }
            });
        }

        if self.host_engine.is_some()
            && should_show_ap_isolation_hint(self.broadcast_zero_peers_since, Instant::now())
        {
            ui.add_space(6.0);
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "No receivers connected after 6s — router AP Isolation or Firewall may be blocking UDP 65530-65532.",
                            )
                            .size(11.5)
                            .color(p.warn_fg),
                        );
                        if ui.small_button("Direct Hotspot").clicked() {
                            let ctx = ui.ctx().clone();
                            self.switch_tab(WorkspaceTab::Network);
                            if !self.direct_hotspot_active && !self.hotspot_task_in_flight {
                                self.dispatch_hotspot_start(&ctx);
                            }
                        }
                        if ui.small_button("USB ADB").clicked() {
                            self.usb_low_latency_pacing = true;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry
                                    .configured_subframes_per_packet
                                    .store(1, Ordering::Relaxed);
                            }
                            self.save_persistent_config();
                            self.show_toast(
                                "USB ADB ready: connect phone via USB with USB Debugging enabled and tap USB ADB in the phone app (or use USB Tethering with no ADB).",
                            );
                        }
            });
        }

        #[cfg(target_os = "windows")]
        if should_show_windows_bt_sync_card(bt_delay, self.bt_lipsync_card_dismissed) {
            let offset_ms = u32::from(if total_lipsync > 0 {
                total_lipsync
            } else {
                bt_delay
            });
            ui.add_space(6.0);
            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    let content_w = (ui.available_width() - 28.0).max(80.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(content_w, 0.0),
                        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            uw::status_pill(
                                ui,
                                &format!(
                                    "Bluetooth headset delay ({bt_delay} ms — no auto audio sync on Windows)"
                                ),
                                p.warn_bg,
                                p.warn_fg,
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Dismiss Bluetooth sync warning")
                            .clicked()
                        {
                            self.bt_lipsync_card_dismissed = true;
                        }
                    });
                });
                if let Some(steps) = format_windows_bt_vlc_sync_steps(offset_ms) {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(steps)
                            .size(11.5)
                            .color(p.ink_primary),
                    );
                }
                if let Some(hint) = format_windows_bt_lipsync_hint(offset_ms) {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(hint)
                            .size(11.0)
                            .color(p.muted_text),
                    );
                }
            });
        }
        if let Some(hw_banner) = format_host_hardware_delay_banner(
            bt_delay,
            downstream_delay,
            total_lipsync,
            self.auto_bt_video_lipsync,
            cfg!(target_os = "linux"),
        ) {
            #[cfg(target_os = "windows")]
            let show_hw_pill = bt_delay <= 40;
            #[cfg(not(target_os = "windows"))]
            let show_hw_pill = true;
            if show_hw_pill {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    uw::status_pill(ui, &hw_banner, p.warn_bg, p.warn_fg);
                    #[cfg(target_os = "linux")]
                    if bt_delay > 40
                        && !self.auto_bt_video_lipsync
                        && ui.small_button("Enable Video Lip-Sync").clicked()
                    {
                        self.auto_bt_video_lipsync = true;
                        self.save_persistent_config();
                    }
                });
            }
        }

        // Closeable No-Audio-Output & PC-Muted banners
        let (capture_endpoint_missing, os_output_muted, host_vu_peak) = self
            .host_engine
            .as_ref()
            .map(|h| {
                (
                    h.telemetry.capture_endpoint_missing.load(Ordering::Relaxed),
                    h.telemetry.os_output_muted.load(Ordering::Relaxed),
                    h.telemetry.host_vu_peak_pct.load(Ordering::Relaxed),
                )
            })
            .unwrap_or((false, false, 0));
        let host_live = self.host_engine.is_some();
        if !capture_endpoint_missing {
            self.no_audio_output_banner_dismissed = false;
        }
        if !os_output_muted {
            self.os_output_muted_banner_dismissed = false;
        }
        if should_show_no_audio_output_banner(
            host_live,
            self.use_test_tone,
            capture_endpoint_missing,
            self.no_audio_output_banner_dismissed,
        ) {
            ui.add_space(6.0);
            let msg = format_no_audio_output_banner(cfg!(target_os = "windows"));
            if uw::dismissible_warning_banner(ui, dark, msg) {
                self.no_audio_output_banner_dismissed = true;
            }
        } else if should_show_os_output_muted_banner(
            host_live,
            self.use_test_tone,
            capture_endpoint_missing,
            os_output_muted,
            host_vu_peak,
            self.os_output_muted_banner_dismissed,
        ) {
            ui.add_space(6.0);
            let msg = format_os_output_muted_banner(cfg!(target_os = "windows"));
            if uw::dismissible_warning_banner(ui, dark, msg) {
                self.os_output_muted_banner_dismissed = true;
            }
        }

        // Windows Firewall banner (closeable with ×)
        #[cfg(target_os = "windows")]
        {
            if !self.windows_firewall_ok && !self.firewall_banner_dismissed {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    uw::status_pill(
                        ui,
                        "Windows Firewall may block phone connections (especially on Public/Hotspot)",
                        p.warn_bg,
                        p.warn_fg,
                    );
                    let fw_lbl = if self.firewall_task_in_flight {
                        "Opening Firewall…"
                    } else {
                        "Allow Through Firewall (UAC)"
                    };
                    if ui
                        .add_enabled(!self.firewall_task_in_flight, egui::Button::new(fw_lbl))
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.dispatch_open_firewall(&ctx);
                    }
                    if ui
                        .small_button("×")
                        .on_hover_text("Dismiss firewall warning")
                        .clicked()
                    {
                        self.firewall_banner_dismissed = true;
                    }
                });
            }
        }

        // Rejected Handshakes & Legacy v2 mismatch banner
        let (rejected, v2_mismatch) = self
            .host_engine
            .as_ref()
            .map(|h| {
                (
                    h.telemetry.rejected_handshakes.load(Ordering::Relaxed),
                    h.legacy_v2_mismatch_count(),
                )
            })
            .unwrap_or((0, 0));
        let pin_active = self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
        if v2_mismatch == 0 || rejected > v2_mismatch {
            if let Some(rej_banner) =
                format_host_rejected_handshake_banner(rejected.saturating_sub(v2_mismatch), pin_active)
            {
                ui.add_space(6.0);
                uw::status_pill(ui, &rej_banner, p.warn_bg, p.warn_fg);
            }
        }
        if let Some(v2_banner) = format_legacy_v2_mismatch_banner(v2_mismatch) {
            ui.add_space(6.0);
            if uw::dismissible_warning_banner(ui, dark, &v2_banner) {
                if let Some(ref host) = self.host_engine {
                    host.clear_legacy_v2_mismatch();
                }
            }
        }
    }

    fn render_broadcast_left_column(&mut self, ui: &mut egui::Ui, host_live: bool) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Hero Broadcast Stage: Macro 30px dBFS + Tactile Switch + PPM Meter + Master Fader
        let host_dbfs = self.host_ppm.formatted_dbfs(host_live);
        uw::hero_stage_card(ui, dark, host_live, 0, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("BROADCAST OUTPUT LEVEL")
                            .size(10.0)
                            .strong()
                            .color(p.ink_meta),
                    );
                    ui.label(
                        egui::RichText::new(host_dbfs.as_ref())
                            .size(30.0)
                            .strong()
                            .monospace()
                            .color(if host_live {
                                p.ink_primary
                            } else {
                                p.ink_meta
                            }),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if uw::hardware_on_air_switch(
                        ui,
                        dark,
                        host_live,
                        "START BROADCAST",
                        "STOP BROADCAST",
                    ) {
                        let ctx = ui.ctx().clone();
                        self.toggle_host(Some(&ctx));
                    }
                });
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                // Explicit 440 Hz Diagnostic Tone button next to PPM meter
                let tone_btn = egui::Button::new(
                    egui::RichText::new(if self.use_test_tone {
                        "440 Hz Tone · ON"
                    } else {
                        "440 Hz Tone"
                    })
                    .size(10.5)
                    .strong()
                    .color(if self.use_test_tone {
                        p.sig_amber
                    } else {
                        p.muted_text
                    }),
                )
                .fill(if self.use_test_tone {
                    p.warn_bg
                } else {
                    p.ctrl_fill
                })
                .stroke(egui::Stroke::new(
                    1.0,
                    if self.use_test_tone {
                        p.sig_amber
                    } else {
                        p.seam_strong
                    },
                ))
                .corner_radius(egui::CornerRadius::same(4));
                if ui
                    .add(tone_btn)
                    .on_hover_text("Inject a 440 Hz sine diagnostic test tone into the broadcast")
                    .clicked()
                {
                    self.use_test_tone = !self.use_test_tone;
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .use_test_tone
                            .store(self.use_test_tone, Ordering::Relaxed);
                    }
                }
                ui.label(
                    egui::RichText::new(&self.host_status_msg)
                        .size(11.0)
                        .color(if host_live { p.ok_fg } else { p.muted_text }),
                );
            });

            ui.add_space(6.0);
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.host_ppm, host_live, &host_dbfs);

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Master Gain")
                        .size(11.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{}%", self.host_master_volume))
                            .size(11.5)
                            .monospace()
                            .strong()
                            .color(p.sig_emerald),
                    );
                });
            });
            let mut vol_f = f32::from(self.host_master_volume);
            let vol_resp =
                uw::machined_fader(ui, dark, &mut vol_f, 0.0..=100.0, 100.0, p.sig_emerald);
            if vol_resp.changed {
                self.host_master_volume = vol_f.round().clamp(0.0, 100.0) as u8;
                if let Some(ref host) = self.host_engine {
                    host.telemetry
                        .host_volume
                        .store(self.host_master_volume, Ordering::Relaxed);
                }
            }
            if vol_resp.committed {
                self.save_persistent_config();
            }
        });

        ui.add_space(8.0);

        // 2. Quality Engine Card
        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("Quality Engine")
                    .size(13.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(4.0);
            self.render_stream_preset_strip(ui, "broadcast_stream_presets");
            ui.add_space(6.0);

            let mode_idx = match self.quality_profile {
                QualityProfile::SmartAuto => 0,
                QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => 1,
                QualityProfile::LowLatencyCompressed => 2,
                QualityProfile::MaxStability24Ghz => 3,
            };
            let modes = [
                ("Smart Auto", "Adaptive"),
                ("Lossless", "PCM"),
                ("Smooth Wi-Fi", "Opus"),
                ("Max Range", "2.4G FEC"),
            ];
            if let Some(chosen) = uw::segmented_mode_bar(
                ui,
                dark,
                mode_idx,
                &modes,
                egui::Id::unique("broadcast_quality_modes"),
            ) {
                let next_profile = match chosen {
                    0 => QualityProfile::SmartAuto,
                    1 => {
                        if self.quality_profile == QualityProfile::StudioLossless24Bit {
                            QualityProfile::StudioLossless24Bit
                        } else {
                            QualityProfile::StudioLossless
                        }
                    }
                    2 => QualityProfile::LowLatencyCompressed,
                    _ => QualityProfile::MaxStability24Ghz,
                };
                self.quality_profile = next_profile;
                self.sync_stream_preset_from_quality_profile(next_profile);
                if let Some(ref host) = self.host_engine {
                    host.telemetry
                        .quality_profile
                        .store(next_profile as u8, Ordering::Relaxed);
                }
                self.save_persistent_config();
            }

            // Profile-specific sub-controls (hide bitrate sub-chips in Smart Auto!)
            match self.quality_profile {
                QualityProfile::SmartAuto => {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Automatically adapts codec & bitrate to real-time Wi-Fi/USB telemetry.",
                        )
                        .size(11.0)
                        .color(p.muted_text),
                    );
                }
                QualityProfile::StudioLossless | QualityProfile::StudioLossless24Bit => {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("PCM Bit Depth:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.quality_profile == QualityProfile::StudioLossless,
                            "16-bit (1.54 Mbps)",
                        ) {
                            self.quality_profile = QualityProfile::StudioLossless;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.quality_profile.store(
                                    QualityProfile::StudioLossless as u8,
                                    Ordering::Relaxed,
                                );
                            }
                            self.save_persistent_config();
                        }
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.quality_profile == QualityProfile::StudioLossless24Bit,
                            "24-bit Hi-Res (2.30 Mbps)",
                        ) {
                            self.quality_profile = QualityProfile::StudioLossless24Bit;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.quality_profile.store(
                                    QualityProfile::StudioLossless24Bit as u8,
                                    Ordering::Relaxed,
                                );
                            }
                            self.save_persistent_config();
                        }
                    });
                }
                QualityProfile::LowLatencyCompressed => {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new("Opus Bitrate:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        for kbps in [128u16, 192, 256, 320, 510] {
                            if uw::pill_choice(
                                ui,
                                dark,
                                self.target_bitrate_kbps == kbps,
                                &format!("{kbps} kbps"),
                            ) {
                                self.target_bitrate_kbps = kbps;
                                if let Some(ref host) = self.host_engine {
                                    host.telemetry
                                        .target_bitrate_kbps
                                        .store(kbps, Ordering::Relaxed);
                                }
                                self.save_persistent_config();
                            }
                        }
                    });
                }
                QualityProfile::MaxStability24Ghz => {
                    ui.add_space(6.0);
                    let eff = self.target_bitrate_kbps.clamp(96, 160);
                    ui.label(
                        egui::RichText::new(format!(
                            "Max Range active: effective Opus bitrate clamped to {eff} kbps (saved {} kbps preserved) with 200‰ redundant FEC for congested 2.4 GHz Wi-Fi.",
                            self.target_bitrate_kbps
                        ))
                        .size(11.0)
                        .color(p.muted_text),
                    );
                }
            }
        });

        ui.add_space(8.0);

        // 3. Collapsible Pro Studio Switches Drawer (closed by default)
        uw::studio_card(ui, dark, |ui| {
            let mut summary = [""; 4];
            let mut summary_len = 0usize;
            if self.enable_smart_dtx {
                summary[summary_len] = "DTX";
                summary_len += 1;
            }
            if self.usb_low_latency_pacing {
                summary[summary_len] = "USB-LL";
                summary_len += 1;
            }
            if self.enable_group_sync {
                summary[summary_len] = "Group";
                summary_len += 1;
            }
            #[cfg(target_os = "windows")]
            if self.enable_volume_mirror {
                summary[summary_len] = "Vol-Mirror";
                summary_len += 1;
            }
            uw::drawer_header(
                ui,
                dark,
                &mut self.host_pro_codec_open,
                "Pro Studio Switches",
                &summary[..summary_len],
            );
            if self.host_pro_codec_open {
                ui.add_space(6.0);
                ui.separator();
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Smart DTX Silence Suppression",
                    "Pause Wi-Fi packets during pure digital silence to save phone battery",
                    &mut self.enable_smart_dtx,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .enable_smart_dtx
                            .store(self.enable_smart_dtx, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "USB Ultra-Low-Latency Pacing",
                    "Use 1-subframe USB pacing (~2.5 ms) when Android is tethered via USB",
                    &mut self.usb_low_latency_pacing,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .configured_subframes_per_packet
                            .store(if self.usb_low_latency_pacing { 1 } else { 2 }, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                #[cfg(target_os = "linux")]
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Auto Video Lip-Sync (PipeWire)",
                    "Offset desktop video for Bluetooth delay or high-latency Wi-Fi (>=120 ms)",
                    &mut self.auto_bt_video_lipsync,
                ) {
                    self.save_persistent_config();
                }
                #[cfg(target_os = "windows")]
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Windows OS Volume Mirror (Virtual Speaker)",
                    "Opt-in: mirror Windows master volume slider to receivers while Virtual Speaker is active",
                    &mut self.enable_volume_mirror,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .set_volume_mirror_enabled(self.enable_volume_mirror);
                    }
                    self.save_persistent_config();
                }
                {
                    let mut trim_f = f32::from(self.manual_lipsync_trim_ms);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Manual Lip-Sync Trim:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        ui.label(
                            egui::RichText::new(format!("{:+} ms", self.manual_lipsync_trim_ms))
                                .size(11.5)
                                .monospace()
                                .color(p.sig_cyan),
                        );
                        if self.manual_lipsync_trim_ms != 0 && ui.small_button("Reset 0").clicked() {
                            self.manual_lipsync_trim_ms = 0;
                            if let Some(ref host) = self.host_engine {
                                host.telemetry.set_manual_lipsync_trim_ms(0);
                            }
                            self.save_persistent_config();
                        }
                    });
                    let lipsync_resp = uw::machined_fader(
                        ui,
                        dark,
                        &mut trim_f,
                        f32::from(MANUAL_LIPSYNC_TRIM_MIN_MS)..=f32::from(MANUAL_LIPSYNC_TRIM_MAX_MS),
                        0.0,
                        p.sig_cyan,
                    );
                    if lipsync_resp.changed {
                        self.manual_lipsync_trim_ms = (trim_f.round() as i16)
                            .clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);
                        if let Some(ref host) = self.host_engine {
                            host.telemetry
                                .set_manual_lipsync_trim_ms(self.manual_lipsync_trim_ms);
                        }
                    }
                    if lipsync_resp.committed {
                        self.save_persistent_config();
                    }
                }
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Cinematic Media Lip-Sync (mpv / VLC)",
                    "Opt-in (off by default): unlocks Cinematic preset in Quality Engine for mpv & VLC auto lip-sync",
                    &mut self.enable_media_lipsync_server,
                ) {
                    let enabled = self.enable_media_lipsync_server;
                    self.set_media_lipsync_server_enabled(enabled);
                }
                if uw::setting_switch_row(
                    ui,
                    dark,
                    "Multi-Room Group Sync",
                    "Add shared jitter alignment window so multiple phones stay phase-locked",
                    &mut self.enable_group_sync,
                ) {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .enable_group_sync
                            .store(self.enable_group_sync, Ordering::Relaxed);
                    }
                    self.save_persistent_config();
                }
                if self.enable_group_sync {
                    let mut trim_f = f32::from(self.group_sync_trim_ms);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Group Sync Trim:")
                                .size(11.5)
                                .color(p.muted_text),
                        );
                        ui.label(
                            egui::RichText::new(format!("{} ms", self.group_sync_trim_ms))
                                .size(11.5)
                                .monospace()
                                .color(p.sig_cyan),
                        );
                    });
                    let trim_resp = uw::machined_fader(
                        ui,
                        dark,
                        &mut trim_f,
                        0.0..=120.0,
                        f32::from(DEFAULT_GROUP_SYNC_TRIM_MS),
                        p.sig_cyan,
                    );
                    if trim_resp.changed {
                        self.group_sync_trim_ms = trim_f.round().clamp(0.0, 120.0) as u16;
                        if let Some(ref host) = self.host_engine {
                            host.telemetry
                                .manual_group_sync_trim_ms
                                .store(self.group_sync_trim_ms, Ordering::Relaxed);
                        }
                    }
                    if trim_resp.committed {
                        self.save_persistent_config();
                    }
                }
            }
        });
    }

    fn render_broadcast_right_column(&mut self, ui: &mut egui::Ui, clients: &[ConnectedClient]) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Per-Receiver Channel Strips
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Connected Receivers")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                uw::status_pill(
                    ui,
                    &format!("{}", clients.len()),
                    if clients.is_empty() {
                        p.ctrl_fill
                    } else {
                        p.ok_bg
                    },
                    if clients.is_empty() {
                        p.muted_text
                    } else {
                        p.ok_fg
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(egui::RichText::new("+ Pair Phone").color(p.sig_cyan))
                        .on_hover_text("Open Quick Pair QR code to add a phone")
                        .clicked()
                    {
                        self.open_exclusive_modal(ActiveModal::Qr);
                    }
                });
            });
            ui.add_space(4.0);

            if clients.is_empty() {
                ui.label(
                    egui::RichText::new(if self.host_engine.is_some() {
                        "Waiting for receivers on UDP 65530. Scan the QR code below or tap this PC in the Android app."
                    } else {
                        "Press START BROADCAST to advertise this PC on LAN & USB."
                    })
                    .size(11.5)
                    .color(p.muted_text),
                );
            } else {
                let mut mute_toggle: Option<(SocketAddr, bool)> = None;
                let mut kick_addr: Option<SocketAddr> = None;

                for c in clients {
                    ui.push_id(c.addr, |ui| {
                        egui::Frame::new()
                            .fill(p.bg_deck)
                            .stroke(egui::Stroke::new(1.0, p.card_stroke))
                            .corner_radius(egui::CornerRadius::same(5))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                let eff_loss = c.fec_rate_permille.max(
                                    c.true_loss_permille
                                        .saturating_add(c.late_drop_permille),
                                );
                                let health_col = if eff_loss < 10 {
                                    egui::Color32::from_rgb(16, 185, 129)
                                } else if eff_loss < 50 {
                                    egui::Color32::from_rgb(245, 158, 11)
                                } else {
                                    egui::Color32::from_rgb(239, 68, 68)
                                };
                                let badge = client_transport_badge(c.is_usb, c.addr.ip());
                                let badge_bg = uw::with_alpha(p.sig_cyan, 30);
                                let m_lbl = if c.muted { "M · MUTED" } else { "M" };
                                let tight_strip = ui.available_width() < 360.0;

                                if tight_strip {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(10.0, 10.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter()
                                            .circle_filled(dot_rect.center(), 4.0, health_col);
                                        uw::status_pill(ui, badge, badge_bg, p.sig_cyan);
                                        ui.label(
                                            egui::RichText::new(c.addr.to_string())
                                                .size(11.5)
                                                .monospace()
                                                .strong()
                                                .color(p.ink_primary),
                                        );
                                    });
                                    ui.add_space(3.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Vol {}%",
                                                c.client_volume
                                            ))
                                            .size(10.5)
                                            .monospace()
                                            .color(p.muted_text),
                                        );
                                        if uw::pill_choice_colored(
                                            ui,
                                            dark,
                                            c.muted,
                                            m_lbl,
                                            Some(p.sig_amber),
                                        ) {
                                            mute_toggle = Some((c.addr, !c.muted));
                                        }
                                        if ui
                                            .small_button(
                                                egui::RichText::new("×").color(p.danger),
                                            )
                                            .on_hover_text("Disconnect receiver")
                                            .clicked()
                                        {
                                            kick_addr = Some(c.addr);
                                        }
                                    });
                                } else {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        // Link-health dot: green (<1% loss), amber (1-5%), red (>5%).
                                        let (dot_rect, _) = ui.allocate_exact_size(
                                            egui::vec2(10.0, 10.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter()
                                            .circle_filled(dot_rect.center(), 4.0, health_col);
                                        uw::status_pill(ui, badge, badge_bg, p.sig_cyan);
                                        ui.label(
                                            egui::RichText::new(c.addr.to_string())
                                                .size(12.0)
                                                .monospace()
                                                .strong()
                                                .color(p.ink_primary),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .small_button(
                                                        egui::RichText::new("×").color(p.danger),
                                                    )
                                                    .on_hover_text("Disconnect receiver")
                                                    .clicked()
                                                {
                                                    kick_addr = Some(c.addr);
                                                }
                                                if uw::pill_choice_colored(
                                                    ui,
                                                    dark,
                                                    c.muted,
                                                    m_lbl,
                                                    Some(p.sig_amber),
                                                ) {
                                                    mute_toggle = Some((c.addr, !c.muted));
                                                }
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "Vol {}%",
                                                        c.client_volume
                                                    ))
                                                    .size(10.5)
                                                    .monospace()
                                                    .color(p.muted_text),
                                                );
                                            },
                                        );
                                    });
                                }
                                ui.add_space(3.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let loss_pct = f32::from(c.fec_rate_permille) / 10.0;
                                    let (loss_bg, loss_fg) = if eff_loss < 10 {
                                        (p.ok_bg, p.ok_fg)
                                    } else if eff_loss < 50 {
                                        (p.warn_bg, p.warn_fg)
                                    } else {
                                        (uw::with_alpha(p.danger, 34), p.danger)
                                    };
                                    uw::micro_badge(ui, &format!("Loss {loss_pct:.1}%"), loss_bg, loss_fg);
                                    if c.bluetooth_delay_ms > 0 {
                                        uw::micro_badge(
                                            ui,
                                            &format!("BT {}ms", c.bluetooth_delay_ms),
                                            p.warn_bg,
                                            p.warn_fg,
                                        );
                                    }
                                    let jit_ms = f32::from(c.jitter_p95_us) / 1000.0;
                                    let (j_bg, j_fg) = if jit_ms < 8.0 {
                                        (p.ok_bg, p.ok_fg)
                                    } else {
                                        (p.warn_bg, p.warn_fg)
                                    };
                                    uw::micro_badge(ui, &format!("Jit p95 {jit_ms:.1}ms"), j_bg, j_fg);
                                    uw::micro_badge(
                                        ui,
                                        &format!(
                                            "True {:.1}% • Late {:.1}% • OWD {:+.1}ms",
                                            f32::from(c.true_loss_permille) / 10.0,
                                            f32::from(c.late_drop_permille) / 10.0,
                                            f32::from(c.owd_gradient_ms_x10) / 10.0,
                                        ),
                                        p.ctrl_fill,
                                        p.muted_text,
                                    );
                                });
                            });
                    });
                    ui.add_space(4.0);
                }

                if let Some(ref host) = self.host_engine {
                    if let Some((addr, muted)) = mute_toggle {
                        host.set_client_muted(addr, muted);
                    }
                    if let Some(addr) = kick_addr {
                        host.kick_client(addr);
                    }
                }

                if should_recommend_group_sync(clients.len(), self.enable_group_sync) {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(p.warn_bg)
                        .stroke(egui::Stroke::new(1.0, p.sig_amber))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    egui::RichText::new(
                                        "2+ receivers connected — turn on Multi-Room Group Sync to keep playback in sync.",
                                    )
                                    .size(11.0)
                                    .color(p.warn_fg),
                                );
                                if ui
                                    .small_button(
                                        egui::RichText::new("Enable Group Sync")
                                            .size(11.0)
                                            .strong()
                                            .color(p.ink_primary),
                                    )
                                    .clicked()
                                {
                                    self.enable_group_sync = true;
                                    if let Some(ref host) = self.host_engine {
                                        host.telemetry
                                            .enable_group_sync
                                            .store(true, Ordering::Relaxed);
                                    }
                                    self.save_persistent_config();
                                    self.show_toast("Multi-Room Group Sync enabled".to_string());
                                }
                            });
                        });
                }
            }
        });

        // 2. Empty-state-only inline QR card (0 peers)
        if clients.is_empty() {
            ui.add_space(8.0);
            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Quick Pair Android Phone")
                            .size(13.0)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Enlarge QR").clicked() {
                            self.open_exclusive_modal(ActiveModal::Qr);
                        }
                    });
                });
                ui.add_space(6.0);
                let pin = self.pairing_pin.trim();
                let pin_opt = if self.enable_pin_encryption && !pin.is_empty() {
                    Some(pin)
                } else {
                    None
                };
                if let Some(primary_ip) = self
                    .interfaces
                    .get(self.selected_qr_iface_idx)
                    .or_else(|| self.interfaces.first())
                    .map(|i| i.ip.to_string())
                {
                    let uri = build_qr_connect_uri(&primary_ip, DEFAULT_PORT, pin_opt);
                    ui.horizontal(|ui| {
                        uw::draw_qr_code(ui, &uri, &mut self.qr_cache, 136.0);
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Scan with AudioShare Ultra on Android")
                                    .size(12.0)
                                    .strong()
                                    .color(p.ink_primary),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(format!("{primary_ip}:{DEFAULT_PORT}"))
                                    .size(11.5)
                                    .monospace()
                                    .color(p.sig_cyan),
                            );
                            ui.add_space(4.0);
                            if ui.small_button("Copy URI").clicked() {
                                ui.ctx().copy_text(uri.clone());
                                self.toast =
                                    Some(("Copied Connection URI".into(), Instant::now()));
                            }
                        });
                    });
                } else {
                    ui.label(
                        egui::RichText::new("No active LAN/USB interface detected.")
                            .size(11.5)
                            .color(p.warn_fg),
                    );
                }
            });
        }

        ui.add_space(8.0);
        self.render_web_listener_card(ui);
    }

    fn render_web_listener_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let host_live = self.host_engine.is_some();
        let active_port = self.web_listener_port;
        let web_clients = self
            .host_engine
            .as_ref()
            .map(|h| h.web_listener_client_count())
            .unwrap_or(0);
        let primary_ip = self
            .interfaces
            .get(self.selected_qr_iface_idx)
            .or_else(|| self.interfaces.first())
            .map(|i| i.ip.to_string());

        let mut start_clicked = false;
        let mut stop_clicked = false;
        let mut copied_url: Option<String> = None;

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Browser Party Listener (QR / Zero-Install)")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let count_label = format_web_listener_client_count(web_clients);
                    let (bg, fg) = if active_port.is_some() && web_clients > 0 {
                        (p.ok_bg, p.ok_fg)
                    } else if active_port.is_some() {
                        (uw::with_alpha(p.sig_cyan, 30), p.sig_cyan)
                    } else {
                        (p.ctrl_fill, p.muted_text)
                    };
                    uw::status_pill(ui, &count_label, bg, fg);
                });
            });
            ui.add_space(6.0);

            if !host_live {
                ui.label(
                    egui::RichText::new("Start Broadcast to share audio directly to any browser.")
                        .size(11.5)
                        .color(p.muted_text),
                );
                return;
            }

            ui.horizontal(|ui| {
                if active_port.is_some() {
                    if ui.small_button("Stop Web Listener").clicked() {
                        stop_clicked = true;
                    }
                } else if ui.small_button("Start Web Listener").clicked() {
                    start_clicked = true;
                }
            });

            if let Some(port) = active_port {
                let url = primary_ip.as_deref().and_then(|ip| {
                    self.host_engine
                        .as_ref()
                        .and_then(|h| h.web_listener_url(ip))
                });

                if let Some(url) = url {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        uw::draw_qr_code(ui, &url, &mut self.web_qr_cache, 128.0);
                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("Scan with any phone camera — no app needed")
                                    .size(11.5)
                                    .strong()
                                    .color(p.ink_primary),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(&url)
                                    .size(11.0)
                                    .monospace()
                                    .color(p.sig_cyan),
                            );
                            ui.add_space(4.0);
                            if ui.small_button("Copy URL").clicked() {
                                ui.ctx().copy_text(url.clone());
                                copied_url = Some(url);
                            }
                        });
                    });
                } else {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(format!("Listening on port {port} (no LAN IP found)."))
                            .size(11.5)
                            .color(p.warn_fg),
                    );
                }
            } else {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("Streams 48 kHz stereo PCM over local HTTP + WebSocket.")
                        .size(11.0)
                        .color(p.muted_text),
                );
            }
        });

        if start_clicked {
            let res = self
                .host_engine
                .as_ref()
                .map(|h| h.start_web_listener(0));
            match res {
                Some(Ok(port)) => {
                    self.web_listener_port = Some(port);
                    self.show_toast(format!("Browser Party Listener started on port {port}"));
                }
                Some(Err(err)) => {
                    self.web_listener_port = None;
                    self.show_toast(format!("Web Listener failed to start: {err}"));
                }
                None => {}
            }
        } else if stop_clicked {
            if let Some(ref host) = self.host_engine {
                host.stop_web_listener();
            }
            self.web_listener_port = None;
            self.show_toast("Browser Party Listener stopped");
        }
        if let Some(url) = copied_url {
            self.show_toast(format!("Copied {url}"));
        }
    }

    // =====================================================================
    // WORKSPACE 3: PHONE -> PC (STRICTLY INBOUND)
    // =====================================================================
    pub(crate) fn render_phone_to_pc_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();
        let phone_live = self.phone_mic_receiver.is_some();

        // Stacked non-mutually-exclusive warnings
        if self.loopback_risk_now() {
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "Loopback Feedback Risk: Broadcast (All System Audio) + Phone → Speakers are both active.",
                            )
                            .size(11.5)
                            .strong()
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Stop Phone → Spk"),
                            )
                            .clicked()
                        {
                            self.dispatch_phone_mic_stop(&ctx);
                        }
            });
            ui.add_space(6.0);
        }

        if let Some(ref mic) = self.phone_mic_receiver {
            let auth_fails = mic.auth_failures.load(Ordering::Relaxed);
            let pin_active = self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
            if let Some(auth_banner) = format_phone_mic_auth_banner(auth_fails, pin_active) {
                uw::status_pill(ui, &auth_banner, p.warn_bg, p.warn_fg);
                ui.add_space(6.0);
            }
        }

        #[cfg(target_os = "windows")]
        if phone_live && !self.windows_firewall_ok {
            ui.horizontal_wrapped(|ui| {
                uw::status_pill(
                    ui,
                    "Firewall not open for Wi-Fi mic (UDP 65532) — allow firewall or use USB",
                    p.warn_bg,
                    p.warn_fg,
                );
                if ui
                    .add_enabled(
                        !self.firewall_task_in_flight,
                        egui::Button::new("Allow Firewall (UAC)"),
                    )
                    .clicked()
                {
                    self.dispatch_open_firewall(&ctx);
                }
            });
            ui.add_space(6.0);
        }

        // Windows VB-Cable status & onboarding helper (only when actively using Virtual Mic or on VB-Cable error)
        #[cfg(target_os = "windows")]
        if should_show_vbcable_onboarding_card(
            self.phone_mic_receiver.is_some()
                && self.phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls,
            &self.phone_rx_status,
            self.vbcable_card_dismissed,
        ) {
            self.render_vbcable_onboarding_card(ui, WorkspaceTab::PhoneToPc);
            ui.add_space(6.0);
        }

        // Windows VB-Cable missing CTA to switch to Phone -> Speakers
        #[cfg(target_os = "windows")]
        if should_show_vbcable_fallback_banner(
            self.phone_mic_receiver.is_some(),
            &self.phone_rx_status,
        ) {
            uw::warn_banner(ui, &p, |ui| {
                        ui.label(
                            egui::RichText::new(
                                "VB-Cable not detected for Virtual Mic — you can still play phone audio on PC speakers.",
                            )
                            .size(11.5)
                            .color(p.warn_fg),
                        );
                        if ui
                            .add_enabled(
                                !self.phone_mic_task_in_flight,
                                egui::Button::new("Switch to Phone → Speakers"),
                            )
                            .clicked()
                        {
                            self.toggle_phone_rx_mode(PhoneRxRoutingMode::PlayOnPcSpeakers, &ctx);
                        }
            });
            ui.add_space(6.0);
        }

        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_phone_mode_card(
                    &mut cols[0],
                    PhoneRxRoutingMode::VirtualMicForCalls,
                    "Phone Mic (Calls)",
                    "Route phone microphone into PC Virtual Mic for Zoom, Discord & Meet (UDP 65532).",
                    &ctx,
                );
                self.render_phone_mode_card(
                    &mut cols[1],
                    PhoneRxRoutingMode::PlayOnPcSpeakers,
                    "Phone → PC Speakers",
                    "Play phone music, podcasts, or calls directly through your PC speakers (UDP 65532).",
                    &ctx,
                );
            });
        } else {
            self.render_phone_mode_card(
                ui,
                PhoneRxRoutingMode::VirtualMicForCalls,
                "Phone Mic (Calls)",
                "Route phone microphone into PC Virtual Mic for Zoom, Discord & Meet (UDP 65532).",
                &ctx,
            );
            ui.add_space(8.0);
            self.render_phone_mode_card(
                ui,
                PhoneRxRoutingMode::PlayOnPcSpeakers,
                "Phone → PC Speakers",
                "Play phone music, podcasts, or calls directly through your PC speakers (UDP 65532).",
                &ctx,
            );
        }

        ui.add_space(8.0);

        // Live Inbound Meter + Status + Acoustic Sonar Card
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Inbound Phone Audio Level")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(ref mic) = self.phone_mic_receiver {
                        let pkts = mic.mic_packets_received.load(Ordering::Relaxed);
                        uw::status_pill(ui, &format!("RX {pkts} pkts"), p.ok_bg, p.ok_fg);
                    } else {
                        uw::status_pill(ui, "STANDBY", p.ctrl_fill, p.muted_text);
                    }
                });
            });
            let phone_dbfs = self.phone_ppm.formatted_dbfs(phone_live);
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(phone_dbfs.as_ref())
                    .size(22.0)
                    .strong()
                    .monospace()
                    .color(if phone_live { p.ink_primary } else { p.ink_meta }),
            );
            ui.add_space(4.0);
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.phone_ppm, phone_live, &phone_dbfs);
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(&self.phone_rx_status)
                    .size(11.5)
                    .color(if self.phone_rx_status.starts_with("Error:") {
                        p.warn_fg
                    } else {
                        p.muted_text
                    }),
            );

            #[cfg(target_os = "windows")]
            {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Windows Virtual Mic tip: select 'CABLE Output (VB-Audio Virtual Cable)' as your microphone in Discord/Zoom/Windows.",
                    )
                    .size(11.0)
                    .color(p.ink_meta),
                );
            }

            ui.add_space(8.0);
            ui.separator();

            // Compact 1-line Mic Pickup selector (Auto | Close | Far | Raw) in VirtualMicForCalls mode.
            // Advanced controls (Noise Gate slider, RNNoise, PTT switch) live inside the collapsible drawer below.
            if self.phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls {
                // Pull any verified Phone -> PC mic config changes so Desktop GUI stays in sync.
                if let Some(ref mic) = self.phone_mic_receiver {
                    let gen = mic.remote_config_gen();
                    if gen != self.phone_rx_last_remote_cfg_gen {
                        self.phone_rx_last_remote_cfg_gen = gen;
                        self.phone_rx_pickup_mode = mic.pickup_mode();
                        self.phone_rx_gate_threshold_db = mic.gate_threshold_db();
                        self.phone_rx_rnnoise = mic.is_rnnoise_enabled();
                        self.save_persistent_config();
                    }
                }
                use audioshare_host_engine::virtual_mic::MicPickupMode;
                ui.add_space(4.0);
                let mut mode_changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Pickup")
                            .size(12.0)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.add_space(4.0);
                    for (candidate, short_label, tip) in [
                        (
                            MicPickupMode::Auto,
                            "Auto",
                            "Adapts gate to room noise floor (+8 dB) with gentle speech-only AGC (+12 dB max, 0 ms latency)",
                        ),
                        (
                            MicPickupMode::Close,
                            "Close",
                            "Strict desk gate to block nearby voices; adjust Noise Gate threshold in Advanced",
                        ),
                        (
                            MicPickupMode::Far,
                            "Far",
                            "Relaxed -62 dBFS gate + gentle speech-only AGC (+15 dB max) for leaning back 1-2m",
                        ),
                        (
                            MicPickupMode::Raw,
                            "Raw",
                            "Gate & AGC bypassed (80 Hz rumble filter only) for Discord/OBS chains",
                        ),
                    ] {
                        let selected = self.phone_rx_pickup_mode == candidate;
                        let sel_fg = if dark { p.ok_fg } else { p.ink_primary };
                        let btn = egui::Button::new(
                            egui::RichText::new(short_label)
                                .size(11.5)
                                .color(if selected { sel_fg } else { p.ink_meta }),
                        )
                        .fill(if selected { p.ok_bg } else { p.ctrl_fill })
                        .stroke(if selected {
                            egui::Stroke::new(1.0, p.ok_fg)
                        } else {
                            egui::Stroke::NONE
                        });
                        if ui.add(btn).on_hover_text(tip).clicked() && !selected {
                            self.phone_rx_pickup_mode = candidate;
                            mode_changed = true;
                        }
                    }
                });
                if mode_changed {
                    if let Some(ref mic) = self.phone_mic_receiver {
                        mic.set_pickup_mode(self.phone_rx_pickup_mode);
                    }
                    self.save_persistent_config();
                }
            }

            // Keep Hold-to-Talk directly reachable on the main card whenever PTT is armed.
            if self.phone_rx_ptt_mode {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let ptt_fg = if self.phone_rx_ptt_active {
                        if dark { p.ok_fg } else { p.ink_primary }
                    } else {
                        p.ink_primary
                    };
                    let ptt_btn = egui::Button::new(
                        egui::RichText::new(if self.phone_rx_ptt_active {
                            "PTT LIVE — Release to Mute"
                        } else {
                            "Hold to Talk (PTT)"
                        })
                        .size(12.0)
                        .strong()
                        .color(ptt_fg),
                    )
                    .fill(if self.phone_rx_ptt_active {
                        p.ok_bg
                    } else {
                        p.ctrl_fill
                    })
                    .stroke(if self.phone_rx_ptt_active {
                        egui::Stroke::new(1.0, p.ok_fg)
                    } else {
                        egui::Stroke::NONE
                    });
                    let resp = ui.add_enabled(phone_live, ptt_btn);
                    let next_active = phone_live && resp.is_pointer_button_down_on();
                    if next_active != self.phone_rx_ptt_active {
                        self.phone_rx_ptt_active = next_active;
                        if let Some(ref mic) = self.phone_mic_receiver {
                            mic.set_ptt_active(next_active);
                        }
                    }
                    if !phone_live {
                        ui.label(
                            egui::RichText::new("Start Phone Receiver to use Push-To-Talk.")
                                .size(11.0)
                                .color(p.muted_text),
                        );
                    }
                });
            }

            // Collapsible Advanced Mic drawer (closed by default) with live status summary
            ui.add_space(6.0);
            {
                use audioshare_host_engine::virtual_mic::{
                    MicPickupMode, MIC_GATE_THRESHOLD_DEFAULT_DB, MIC_GATE_THRESHOLD_MAX_DB, MIC_GATE_THRESHOLD_MIN_DB,
                    MIC_INPUT_GAIN_MAX_DB, MIC_INPUT_GAIN_MIN_DB,
                };
                let is_virtual_mic = self.phone_rx_mode == PhoneRxRoutingMode::VirtualMicForCalls;
                let mut summary_parts: Vec<String> = Vec::with_capacity(5);
                if self.phone_rx_rnnoise {
                    summary_parts.push("RNNoise".to_string());
                }
                if is_virtual_mic && self.phone_rx_input_gain_db > 0 {
                    summary_parts.push(format!("Boost +{} dB", self.phone_rx_input_gain_db));
                }
                if is_virtual_mic && self.phone_rx_speaker_bleed_ducking {
                    summary_parts.push("Bleed Duck".to_string());
                }
                if is_virtual_mic && self.phone_rx_pickup_mode == MicPickupMode::Close {
                    summary_parts.push(format!("Gate {} dB", self.phone_rx_gate_threshold_db));
                }
                if self.phone_rx_ptt_mode {
                    summary_parts.push("PTT".to_string());
                }
                let summary_text = if summary_parts.is_empty() {
                    "Default".to_string()
                } else {
                    summary_parts.join(" · ")
                };

                let arrow = if self.phone_rx_advanced_open { "▾" } else { "▸" };
                ui.horizontal(|ui| {
                    let toggle_btn = egui::Button::new(
                        egui::RichText::new(format!("{arrow} Advanced Mic Processing"))
                            .size(11.5)
                            .strong()
                            .color(p.muted_text),
                    )
                    .frame(false);
                    if ui.add(toggle_btn).clicked() {
                        self.phone_rx_advanced_open = !self.phone_rx_advanced_open;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        uw::status_pill(ui, &summary_text, p.ctrl_fill, p.ink_meta);
                    });
                });

                if self.phone_rx_advanced_open {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(p.bg_deck)
                        .stroke(egui::Stroke::new(1.0, p.card_stroke))
                        .corner_radius(egui::CornerRadius::same(7))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            if is_virtual_mic {
                                let mode_hint = match self.phone_rx_pickup_mode {
                                    MicPickupMode::Auto => {
                                        "Auto: adapts gate to room noise floor (+8 dB) with gentle speech-only AGC (+12 dB max, 0 ms latency)."
                                    }
                                    MicPickupMode::Close => {
                                        "Close: strict desk gate to block nearby voices; tune threshold below."
                                    }
                                    MicPickupMode::Far => {
                                        "Far: relaxed -62 dBFS gate + speech-only AGC (+15 dB max) for leaning back 1-2m."
                                    }
                                    MicPickupMode::Raw => {
                                        "Raw: gate & AGC bypassed (80 Hz rumble filter only) for Discord/OBS chains."
                                    }
                                };
                                ui.label(egui::RichText::new(mode_hint).size(11.0).color(p.ink_meta));
                                ui.add_space(6.0);
                                let mut boost = self.phone_rx_input_gain_db as i32;
                                let boost_slider = egui::Slider::new(
                                    &mut boost,
                                    (MIC_INPUT_GAIN_MIN_DB as i32)
                                        ..=(MIC_INPUT_GAIN_MAX_DB as i32),
                                )
                                .prefix("+")
                                .suffix(" dB")
                                .text("Input Boost");
                                let boost_resp = ui
                                    .add(boost_slider)
                                    .on_hover_text("Pre-RNNoise gain for quiet Android mics (0 = bypass). Lifts speech above the denoiser floor without clipping.");
                                if boost_resp.double_clicked() {
                                    self.phone_rx_input_gain_db = 0;
                                    if let Some(ref mic) = self.phone_mic_receiver {
                                        mic.set_input_gain_db(0);
                                    }
                                    self.save_persistent_config();
                                } else if boost_resp.changed() {
                                    self.phone_rx_input_gain_db = boost.clamp(
                                        MIC_INPUT_GAIN_MIN_DB as i32,
                                        MIC_INPUT_GAIN_MAX_DB as i32,
                                    ) as i8;
                                    if let Some(ref mic) = self.phone_mic_receiver {
                                        mic.set_input_gain_db(self.phone_rx_input_gain_db);
                                    }
                                }
                                if boost_resp.drag_stopped()
                                    || (boost_resp.changed() && !boost_resp.dragged())
                                {
                                    self.save_persistent_config();
                                }
                                if self.phone_rx_pickup_mode == MicPickupMode::Close {
                                    ui.add_space(6.0);
                                    let mut thresh = self.phone_rx_gate_threshold_db as i32;
                                    let slider = egui::Slider::new(
                                        &mut thresh,
                                        (MIC_GATE_THRESHOLD_MIN_DB as i32)
                                            ..=(MIC_GATE_THRESHOLD_MAX_DB as i32),
                                    )
                                    .suffix(" dBFS")
                                    .text("Noise Gate");
                                    let resp = ui.add(slider);
                                    if resp.double_clicked() {
                                        self.phone_rx_gate_threshold_db =
                                            MIC_GATE_THRESHOLD_DEFAULT_DB;
                                        if let Some(ref mic) = self.phone_mic_receiver {
                                            mic.set_gate_threshold_db(
                                                MIC_GATE_THRESHOLD_DEFAULT_DB,
                                            );
                                        }
                                        self.save_persistent_config();
                                    } else if resp.changed() {
                                        self.phone_rx_gate_threshold_db = thresh.clamp(
                                            MIC_GATE_THRESHOLD_MIN_DB as i32,
                                            MIC_GATE_THRESHOLD_MAX_DB as i32,
                                        ) as i8;
                                        if let Some(ref mic) = self.phone_mic_receiver {
                                            mic.set_gate_threshold_db(
                                                self.phone_rx_gate_threshold_db,
                                            );
                                        }
                                    }
                                    if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                                        self.save_persistent_config();
                                    }
                                }
                                ui.add_space(6.0);
                                ui.separator();
                            }

                            if uw::setting_switch_row(
                                ui,
                                dark,
                                "RNNoise AI Voice Denoiser",
                                "Suppress fan, keyboard, and room noise on inbound Phone Mic audio",
                                &mut self.phone_rx_rnnoise,
                            ) {
                                if let Some(ref mic) = self.phone_mic_receiver {
                                    mic.set_rnnoise_enabled(self.phone_rx_rnnoise);
                                }
                                self.save_persistent_config();
                            }
                            if is_virtual_mic
                                && uw::setting_switch_row(
                                    ui,
                                    dark,
                                    "Speaker-Bleed Ducking",
                                    "Gently duck PC speaker bleed picked up by the Phone Mic during speech pauses",
                                    &mut self.phone_rx_speaker_bleed_ducking,
                                )
                            {
                                if let Some(ref mic) = self.phone_mic_receiver {
                                    mic.set_speaker_bleed_ducking(
                                        self.phone_rx_speaker_bleed_ducking,
                                    );
                                }
                                self.save_persistent_config();
                            }
                            if uw::setting_switch_row(
                                ui,
                                dark,
                                "Push-To-Talk (PTT) Gate",
                                "Mute inbound Phone Mic until the Hold-to-Talk button is pressed",
                                &mut self.phone_rx_ptt_mode,
                            ) {
                                if !self.phone_rx_ptt_mode {
                                    self.phone_rx_ptt_active = false;
                                }
                                if let Some(ref mic) = self.phone_mic_receiver {
                                    mic.set_ptt_mode(self.phone_rx_ptt_mode);
                                    mic.set_ptt_active(self.phone_rx_ptt_active);
                                }
                                self.save_persistent_config();
                            }
                        });
                }
            }

            ui.add_space(8.0);
            ui.separator();

            // One-Way Acoustic Sonar (gated on Host TX + Phone Virtual Mic RX)
            let sonar_ready = is_sonar_probe_ready(
                self.host_engine.is_some(),
                phone_live,
                self.phone_rx_mode,
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("One-Way Acoustic Sonar")
                        .size(12.5)
                        .strong()
                        .color(p.ink_primary),
                );
                if ui
                    .add_enabled(
                        sonar_ready,
                        egui::Button::new("Ping Acoustic Latency (Sonar)"),
                    )
                    .on_hover_text(
                        "Requires Broadcast TX + Phone Mic (Calls) both active. Hold phone near speakers to measure true acoustic one-way latency.",
                    )
                    .clicked()
                {
                    if let Some(ref host) = self.host_engine {
                        host.telemetry
                            .trigger_sonar_ping
                            .store(true, Ordering::Relaxed);
                    }
                }
                if let Some(ms) = self.measured_sonar_ms {
                    let age_s = self
                        .measured_sonar_at
                        .map(|t| t.elapsed().as_secs())
                        .unwrap_or(0);
                    uw::status_pill(
                        ui,
                        &format!("Measured One-Way: {:.1} ms ({}s ago)", ms, age_s),
                        p.ok_bg,
                        p.ok_fg,
                    );
                } else if !sonar_ready {
                    ui.label(
                        egui::RichText::new("Start Broadcast TX + Phone Mic to enable Sonar.")
                            .size(11.0)
                            .color(p.muted_text),
                    );
                }
            });
        });
    }

    fn render_phone_mode_card(
        &mut self,
        ui: &mut egui::Ui,
        mode: PhoneRxRoutingMode,
        title: &str,
        desc: &str,
        ctx: &egui::Context,
    ) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let active = self.phone_mic_receiver.is_some() && self.phone_rx_mode == mode;

        egui::Frame::new()
            .fill(p.card_fill)
            .stroke(egui::Stroke::new(
                1.0,
                if active { p.sig_violet } else { p.card_stroke },
            ))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(title)
                            .size(13.5)
                            .strong()
                            .color(p.ink_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_lbl = if self.phone_mic_task_in_flight {
                            "Working…"
                        } else if active {
                            "Stop"
                        } else {
                            "Start"
                        };
                        let btn = egui::Button::new(
                            egui::RichText::new(btn_lbl)
                                .size(11.5)
                                .strong()
                                .color(if active {
                                    egui::Color32::WHITE
                                } else {
                                    p.sig_violet
                                }),
                        )
                        .fill(if active { p.sig_violet } else { p.ctrl_fill })
                        .stroke(egui::Stroke::new(1.0, p.sig_violet))
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui
                            .add_enabled(!self.phone_mic_task_in_flight, btn)
                            .clicked()
                        {
                            self.toggle_phone_rx_mode(mode, ctx);
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label(egui::RichText::new(desc).size(11.5).color(p.muted_text));
            });
    }
}

pub(crate) fn client_transport_badge(is_usb: bool, ip: std::net::IpAddr) -> &'static str {
    if !is_usb {
        "Wi-Fi"
    } else if ip.to_canonical().is_loopback() {
        "USB · ADB"
    } else {
        "USB · Tether"
    }
}
