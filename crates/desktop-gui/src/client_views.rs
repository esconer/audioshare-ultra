//! Client/Listen-mode (RX) workspace, Studio DSP controls, and Latency HUD diagnostics views.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use audioshare_host_engine::{is_usb_subnet_ip, DEFAULT_PORT};
use audioshare_protocol::dsp::AudioSnapshotRing;
use audioshare_protocol::latency::{DESKTOP_OUTPUT_BUFFER_MS, SUBFRAME_MS};
use audioshare_protocol::sync_and_eq::ChannelRole;
use eframe::egui;

use super::state::{
    blend_aura_tint, format_client_auth_or_idle_banner, format_client_hardware_delay_banner,
    format_client_v3_telemetry, format_host_peer_diagnostics_line, format_host_peer_hud_line,
    host_codec_display_name, should_show_ap_isolation_hint, WorkspaceTab,
};
use super::ui_widgets as uw;
use super::{parse_manual_server_addr, AudioShareApp};

impl AudioShareApp {
    // =====================================================================
    // WORKSPACE 2: LISTEN & STUDIO DSP (CLIENT RX)
    // =====================================================================
    pub(crate) fn render_listen_workspace(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let client_live = self.client_engine.is_some();
        let active_aura_rgb: Option<[u8; 3]> = self.scanner.as_ref().and_then(|s| {
            let target_addr = self.client_connected_addr.or_else(|| {
                s.discovered_hosts().first().map(|h| h.addr)
            })?;
            s.discovered_host_now_playing(target_addr)?.aura_rgb
        });
        let header_title_color = blend_aura_tint(p.ink_primary, active_aura_rgb, 0.28);
        let header_status_color = if client_live {
            blend_aura_tint(p.ok_fg, active_aura_rgb, 0.35)
        } else {
            blend_aura_tint(p.muted_text, active_aura_rgb, 0.20)
        };

        // 1. Header Strip: Connection status, Disconnect / Reconnect, PPM Meter & Client Tools
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Listen Receiver & Studio DSP")
                        .size(14.0)
                        .strong()
                        .color(header_title_color),
                );
                if let Some([r, g, b]) = active_aura_rgb {
                    let swatch = egui::Color32::from_rgb(r, g, b);
                    uw::status_pill(
                        ui,
                        "Aura",
                        uw::with_alpha(swatch, 38),
                        blend_aura_tint(p.ink_primary, active_aura_rgb, 0.45),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if client_live {
                        let disc_btn = egui::Button::new(
                            egui::RichText::new("Disconnect")
                                .size(11.5)
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(p.danger)
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui.add(disc_btn).clicked() {
                            self.disconnect_client();
                            self.drift_history = VecDeque::from(vec![0.0; 120]);
                            self.client_status_msg = "Disconnected.".into();
                        }
                    } else if let Some((addr, use_pin)) = self.last_client_addr {
                        let rec_btn = egui::Button::new(
                            egui::RichText::new(format!("Reconnect {addr}"))
                                .size(11.5)
                                .strong()
                                .color(p.sig_cyan),
                        )
                        .fill(p.ctrl_fill)
                        .stroke(egui::Stroke::new(1.0, p.sig_cyan))
                        .corner_radius(egui::CornerRadius::same(4));
                        if ui.add(rec_btn).clicked() {
                            self.usb_buffer_mode = is_usb_subnet_ip(addr.ip());
                            self.connect_client(addr, use_pin);
                        }
                    }
                });
            });

            ui.label(
                egui::RichText::new(&self.client_status_msg)
                    .size(11.5)
                    .color(header_status_color),
            );

            // Real Client Auth/Idle (>= 3s) & Hardware Delay Banners
            if let Some(ref client) = self.client_engine {
                let auth_err = client.telemetry.auth_failures.load(Ordering::Relaxed);
                let idle_secs = client
                    .telemetry
                    .seconds_since_last_packet
                    .load(Ordering::Relaxed);
                let pin_active =
                    self.enable_pin_encryption && !self.pairing_pin.trim().is_empty();
                if let Some(banner) =
                    format_client_auth_or_idle_banner(auth_err, idle_secs, pin_active)
                {
                    ui.add_space(4.0);
                    uw::status_pill(ui, &banner, p.warn_bg, p.warn_fg);
                }
                let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);
                if let Some(hw_banner) = format_client_hardware_delay_banner(
                    snap.bluetooth_delay_ms,
                    snap.hardware_delay_ms,
                ) {
                    ui.add_space(4.0);
                    uw::status_pill(ui, &hw_banner, p.warn_bg, p.warn_fg);
                }
            }

            let client_dbfs = self.client_ppm.formatted_dbfs(client_live);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("RECEIVE OUTPUT LEVEL")
                        .size(10.0)
                        .strong()
                        .color(p.ink_meta),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(client_dbfs.as_ref())
                            .size(13.0)
                            .strong()
                            .monospace()
                            .color(if client_live { p.ink_primary } else { p.ink_meta }),
                    );
                });
            });
            uw::draw_calibrated_ppm_meter(ui, dark, &mut self.client_ppm, client_live, &client_dbfs);

            ui.add_space(6.0);
            let mut ping_clicked = false;
            let mut channel_check_clicked = false;
            let mut snapshot_ring: Option<Arc<Mutex<AudioSnapshotRing>>> = None;

            ui.add_enabled_ui(client_live, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("Remote Host:")
                            .size(11.5)
                            .strong()
                            .color(p.muted_text),
                    );
                    if ui.small_button("Prev").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(12, Ordering::Relaxed);
                        }
                    }
                    if ui.small_button("Play / Pause").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(10, Ordering::Relaxed);
                        }
                    }
                    if ui.small_button("Next").clicked() {
                        if let Some(ref c) = self.client_engine {
                            c.telemetry
                                .pending_media_command
                                .store(11, Ordering::Relaxed);
                        }
                    }
                    ui.separator();
                    for (cmd, lbl) in [
                        (1u8, "Auto"),
                        (2, "16-Bit"),
                        (5, "24-Bit"),
                        (3, "Smooth"),
                        (4, "Max Range"),
                    ] {
                        if uw::pill_choice(ui, dark, self.last_remote_mode_cmd == Some(cmd), lbl) {
                            if let Some(ref c) = self.client_engine {
                                c.telemetry
                                    .pending_media_command
                                    .store(cmd, Ordering::Relaxed);
                            }
                            self.last_remote_mode_cmd = Some(cmd);
                            self.toast =
                                Some((format!("Requested host mode: {lbl}"), Instant::now()));
                        }
                    }
                    ui.separator();
                    let tools_lbl = if self.show_listen_tools { "Tools ▴" } else { "Tools ▾" };
                    if ui.small_button(tools_lbl).clicked() {
                        self.show_listen_tools = !self.show_listen_tools;
                    }
                });
                if self.show_listen_tools {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                    if ui
                        .small_button("Ping 1 kHz")
                        .on_hover_text("Play 180 ms 1 kHz chime on active speaker role")
                        .clicked()
                    {
                        ping_clicked = true;
                    }
                    if ui
                        .small_button("Channel Check")
                        .on_hover_text(
                            "Play per-role room calibration tonal cadence on active speaker role",
                        )
                        .clicked()
                    {
                        channel_check_clicked = true;
                    }
                    let save_lbl = if self.snapshot_export_in_flight {
                        "Saving WAV…"
                    } else {
                        "Save 30s WAV"
                    };
                    if ui
                        .add_enabled(
                            client_live && !self.snapshot_export_in_flight,
                            egui::Button::new(save_lbl).small(),
                        )
                        .clicked()
                    {
                        if let Some(ref c) = self.client_engine {
                            snapshot_ring = Some(c.snapshot_ring_handle());
                        }
                    }
                });
                }
            });

            if ping_clicked {
                self.trigger_client_ping_chime();
            }
            if channel_check_clicked {
                self.trigger_client_channel_check();
            }
            if let Some(ring) = snapshot_ring {
                self.dispatch_snapshot_wav_export(ring, ui.ctx());
            }
        });

        ui.add_space(8.0);

        // 2. Responsive 2-col -> 1-col (< 860px collapses on Listen)
        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_listen_left_column(&mut cols[0]);
                self.render_listen_right_column(&mut cols[1]);
            });
        } else {
            self.render_listen_left_column(ui);
            ui.add_space(8.0);
            self.render_listen_right_column(ui);
        }
    }

    fn render_listen_left_column(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Discovered Hosts + Manual IP / USB
        uw::studio_card(ui, dark, |ui| {
            let discovered = self
                .scanner
                .as_ref()
                .map(|s| s.discovered_hosts())
                .unwrap_or_default();

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Discovered Hosts")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if self.client_manual_ip_open {
                        "Hide Manual IP"
                    } else {
                        "Manual IP / USB"
                    };
                    if uw::pill_choice(ui, dark, self.client_manual_ip_open, lbl) {
                        self.client_manual_ip_open = !self.client_manual_ip_open;
                    }
                });
            });

            ui.add_space(4.0);
            self.render_stream_preset_strip(ui, "listen_stream_presets");
            ui.add_space(4.0);

            if discovered.is_empty() {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Scanning LAN & USB for AudioShare Ultra beacons… Use 'Manual IP / USB' to connect directly.",
                    )
                    .size(11.5)
                    .color(p.muted_text),
                );
                if self.client_engine.is_none()
                    && should_show_ap_isolation_hint(self.listen_zero_hosts_since, Instant::now())
                {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(p.warn_bg)
                        .stroke(egui::Stroke::new(1.0, p.sig_amber))
                        .corner_radius(egui::CornerRadius::same(5))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    egui::RichText::new(
                                        "No hosts found after 6s — router AP Isolation or Firewall may block discovery.",
                                    )
                                    .size(11.0)
                                    .color(p.warn_fg),
                                );
                                if ui.small_button("Direct Hotspot").clicked() {
                                    self.switch_tab(WorkspaceTab::Network);
                                }
                                if ui.small_button("USB ADB").clicked() {
                                    self.client_manual_ip_open = true;
                                    self.usb_buffer_mode = true;
                                    self.manual_server_ip = format!("127.0.0.1:{}", DEFAULT_PORT);
                                    self.show_toast(
                                        "USB ADB target pre-filled (127.0.0.1) — click Connect.",
                                    );
                                }
                            });
                        });
                }
            } else {
                ui.add_space(4.0);
                for host in &discovered {
                    let is_current = self.client_connected_addr == Some(host.addr)
                        && self.client_engine.is_some();
                    ui.horizontal(|ui| {
                        let badge = if host.is_usb { "USB" } else { "Wi-Fi" };
                        uw::status_pill(
                            ui,
                            badge,
                            uw::with_alpha(p.sig_cyan, 30),
                            p.sig_cyan,
                        );
                        if host.encrypted {
                            let (lock_rect, _) = ui.allocate_exact_size(
                                egui::vec2(10.0, 12.0),
                                egui::Sense::hover(),
                            );
                            uw::paint_lock_icon(ui.painter(), lock_rect.center(), p.ok_fg);
                        }
                        ui.label(
                            egui::RichText::new(format!("{} ({})", host.hostname, host.addr))
                                .size(11.5)
                                .monospace()
                                .color(p.ink_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if is_current {
                                uw::status_pill(ui, "Connected", p.ctrl_fill, p.muted_text);
                            } else if ui.small_button("Connect").clicked() {
                                // Encrypted Host pre-connect PIN guard
                                if host.encrypted
                                    && !(self.enable_pin_encryption
                                        && !self.pairing_pin.trim().is_empty())
                                {
                                    self.show_toast(
                                        "Encrypted host — enable PIN encryption in Network and enter the host's PIN",
                                    );
                                    self.client_status_msg =
                                        "PIN required: enable PIN encryption in Network to connect to this host."
                                            .into();
                                    self.switch_tab(WorkspaceTab::Network);
                                    return;
                                }
                                self.usb_buffer_mode = host.is_usb;
                                self.connect_client(host.addr, host.encrypted);
                            }
                        });
                    });
                    ui.add_space(3.0);
                }
            }

            if self.client_manual_ip_open {
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new("Host IP:Port").size(11.5).color(p.muted_text));
                    let ip_resp = ui.add_sized(
                        [180.0, 24.0],
                        egui::TextEdit::singleline(&mut self.manual_server_ip),
                    );
                    let enter_connect = ip_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.small_button("Connect").clicked() || enter_connect {
                        match parse_manual_server_addr(&self.manual_server_ip) {
                            Ok(addr) => {
                                self.usb_buffer_mode = is_usb_subnet_ip(addr.ip());
                                self.save_persistent_config();
                                self.connect_client(addr, self.enable_pin_encryption);
                            }
                            Err(msg) => {
                                self.client_status_msg = msg;
                            }
                        }
                    }
                    if ui.small_button("USB Localhost").clicked() {
                        self.manual_server_ip = format!("127.0.0.1:{DEFAULT_PORT}");
                    }
                });
            }
        });

        ui.add_space(8.0);

        // 2. FabFilter-Grade Calibrated Parametric EQ + DSP Switches
        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("3-Band Parametric EQ")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let fader_lbl = if self.show_eq_faders { "Faders ▴" } else { "Faders ▾" };
                    if ui.small_button(fader_lbl).clicked() {
                        self.show_eq_faders = !self.show_eq_faders;
                    }
                    if ui.small_button("Reset Flat").clicked() {
                        self.eq_bass_db = 0.0;
                        self.eq_presence_db = 0.0;
                        self.eq_treble_db = 0.0;
                        self.preamp_gain_db = 0.0;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                        self.save_persistent_config();
                    }
                    if uw::pill_choice_colored(
                        ui,
                        dark,
                        self.dsp_bypass,
                        if self.dsp_bypass {
                            "DSP Bypass · ON"
                        } else {
                            "DSP Bypass"
                        },
                        Some(p.sig_amber),
                    ) {
                        self.dsp_bypass = !self.dsp_bypass;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                    }
                });
            });

            ui.add_space(6.0);
            let eq_resp = uw::draw_parametric_eq(
                ui,
                dark,
                &mut self.eq_bass_db,
                &mut self.eq_presence_db,
                &mut self.eq_treble_db,
                self.preamp_gain_db,
                self.dsp_bypass,
                &mut self.eq_drag_band,
            );
            if eq_resp.changed {
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
            }
            if eq_resp.committed {
                self.save_persistent_config();
            }

            ui.add_space(6.0);
            let mut dsp_changed = false;
            let mut dsp_committed = false;
            // 5 Sound Profile presets (100% parity with v1.1 Studio DSP)
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new("Sound Profile:")
                        .size(11.5)
                        .strong()
                        .color(p.muted_text),
                );
                for (name, b, pr, t) in [
                    ("Flat (Studio)", 0.0_f32, 0.0_f32, 0.0_f32),
                    ("Bass Boost", 6.5, 0.0, 1.5),
                    ("Vocal / Podcast", -2.0, 5.5, 2.0),
                    ("FPS Footsteps", -3.0, 6.0, 4.5),
                    ("Harman Target", 4.5, 1.5, 3.0),
                ] {
                    let is_preset = (self.eq_bass_db - b).abs() < 0.05
                        && (self.eq_presence_db - pr).abs() < 0.05
                        && (self.eq_treble_db - t).abs() < 0.05;
                    if uw::pill_choice(ui, dark, is_preset, name) {
                        self.eq_bass_db = b;
                        self.eq_presence_db = pr;
                        self.eq_treble_db = t;
                        dsp_changed = true;
                        dsp_committed = true;
                    }
                }
            });

            ui.add_space(6.0);
            if self.preamp_gain_db > 6.0 {
                uw::status_pill(
                    ui,
                    "True-Peak Limiter active (> +6 dB Pre-Amp prevents digital clipping)",
                    p.warn_bg,
                    p.warn_fg,
                );
                ui.add_space(4.0);
            }
            if self.show_eq_faders {
                let preamp_resp = uw::studio_fader_row(
                    ui,
                    dark,
                    "Pre-Amp Gain",
                    "True-Peak Limited",
                    &mut self.preamp_gain_db,
                    -12.0..=24.0,
                );
                dsp_changed |= preamp_resp.changed;
                dsp_committed |= preamp_resp.committed;
                let bass_resp = uw::studio_fader_row(
                    ui,
                    dark,
                    "Sub-Bass",
                    "90 Hz",
                    &mut self.eq_bass_db,
                    -12.0..=12.0,
                );
                dsp_changed |= bass_resp.changed;
                dsp_committed |= bass_resp.committed;
                let pres_resp = uw::studio_fader_row(
                    ui,
                    dark,
                    "Vocal Presence",
                    "2.5 kHz",
                    &mut self.eq_presence_db,
                    -12.0..=12.0,
                );
                dsp_changed |= pres_resp.changed;
                dsp_committed |= pres_resp.committed;
                let treb_resp = uw::studio_fader_row(
                    ui,
                    dark,
                    "Treble Air",
                    "10 kHz",
                    &mut self.eq_treble_db,
                    -12.0..=12.0,
                );
                dsp_changed |= treb_resp.changed;
                dsp_committed |= treb_resp.committed;
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Binaural Crossfeed",
                "Natural speaker-like stereo imaging on headphones",
                &mut self.binaural_crossfeed,
            ) {
                dsp_changed = true;
                dsp_committed = true;
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Night Mode DRC",
                "Compress loud peaks so quiet dialogue stays clear late at night",
                &mut self.night_mode_drc,
            ) {
                dsp_changed = true;
                dsp_committed = true;
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Gaming Hard Lock",
                "Pin jitter cushion to minimum for competitive play (requires clean Wi-Fi/USB)",
                &mut self.gaming_hard_lock,
            ) {
                self.on_gaming_hard_lock_toggled();
                dsp_changed = true;
                dsp_committed = true;
            }
            if dsp_changed {
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
            }
            if dsp_committed {
                self.save_persistent_config();
            }
        });
    }

    fn render_listen_right_column(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        // 1. Speaker Channel Role Diagram + 5 Accessible Role Buttons
        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("Speaker Channel Role")
                    .size(13.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(6.0);
            if let Some(new_role) =
                uw::draw_speaker_role_diagram(ui, dark, self.channel_role, self.binaural_crossfeed)
            {
                self.channel_role = new_role;
                if let Some(ref c) = self.client_engine {
                    self.sync_client_dsp_atomics(c);
                }
                self.save_persistent_config();
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                for (role, lbl) in [
                    (ChannelRole::Stereo, "Stereo"),
                    (ChannelRole::LeftMono, "Left"),
                    (ChannelRole::RightMono, "Right"),
                    (ChannelRole::CenterDialogue, "Center"),
                    (ChannelRole::SurroundAmbient, "Surround"),
                ] {
                    if uw::pill_choice(ui, dark, self.channel_role == role, lbl) {
                        self.channel_role = role;
                        if let Some(ref c) = self.client_engine {
                            self.sync_client_dsp_atomics(c);
                        }
                        self.save_persistent_config();
                    }
                }
            });
        });

        ui.add_space(8.0);

        // 2. Real-Time WSOLA Sequencer Telemetry (4 Tiles) & ASRC Drift Scope (±500 ppm)
        let (pkts, prim, fec, plc, auth_err, drift, dtx, host_vol, group_ms) =
            if let Some(ref client) = self.client_engine {
                (
                    client.telemetry.packets_received.load(Ordering::Relaxed),
                    client
                        .telemetry
                        .primary_frames_played
                        .load(Ordering::Relaxed),
                    client.telemetry.fec_healed_frames.load(Ordering::Relaxed),
                    client
                        .telemetry
                        .plc_extrapolated_frames
                        .load(Ordering::Relaxed),
                    client.telemetry.auth_failures.load(Ordering::Relaxed),
                    client.telemetry.clock_drift_ppm.load(Ordering::Relaxed),
                    client.telemetry.server_dtx_silent.load(Ordering::Relaxed),
                    client.telemetry.host_volume.load(Ordering::Relaxed),
                    client.telemetry.max_group_delay_ms.load(Ordering::Relaxed),
                )
            } else {
                (0, 0, 0, 0, 0, 0, false, 100, 0)
            };

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("WSOLA Sequencer & ASRC Drift Scope")
                        .size(13.0)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{:+} ppm", drift))
                            .size(11.5)
                            .monospace()
                            .color(p.sig_cyan),
                    );
                });
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                uw::metric_tile(
                    &mut cols[0],
                    dark,
                    "RX Packets / Lossless",
                    &format!("{pkts} / {prim}"),
                );
                uw::metric_tile(
                    &mut cols[1],
                    dark,
                    "FEC Healed / WSOLA PLC",
                    &format!("{fec} / {plc}"),
                );
            });
            ui.add_space(4.0);
            let state_str = if self.client_engine.is_none() {
                "STANDBY"
            } else if dtx {
                "DTX SLEEP"
            } else {
                "LIVE"
            };
            ui.columns(2, |cols| {
                uw::metric_tile(
                    &mut cols[0],
                    dark,
                    "Clock Lock / Auth Err",
                    &format!("{drift:+4} ppm / {auth_err}"),
                );
                uw::metric_tile(
                    &mut cols[1],
                    dark,
                    "Host Vol / Group Sync",
                    &format!("{host_vol}% / +{group_ms} ms ({state_str})"),
                );
            });
            ui.add_space(6.0);
            uw::draw_drift_oscilloscope(ui, dark, &self.drift_history);
        });
    }

    pub(crate) fn copy_diagnostics_report(&mut self, ctx: &egui::Context) {
        let mut summary = format!(
            "HostMsg : {}\nClientMsg: {}",
            self.host_status_msg, self.client_status_msg
        );
        if let Some(ref host) = self.host_engine {
            summary.push('\n');
            summary.push_str(&host.telemetry.diagnostics_summary());
            for c in host.connected_clients() {
                summary.push_str(&format_host_peer_diagnostics_line(&c));
            }
        }
        if let Some(ref client) = self.client_engine {
            summary.push('\n');
            summary.push_str(
                &client
                    .telemetry
                    .diagnostics_summary(DESKTOP_OUTPUT_BUFFER_MS),
            );
        }
        if let Some(ref mic) = self.phone_mic_receiver {
            summary.push_str(&format!(
                "\nPhoneRx : mode={:?} out={} rx_pkts={} peak={}% auth_fail={}",
                self.phone_rx_mode,
                mic.output_device_name,
                mic.mic_packets_received.load(Ordering::Relaxed),
                mic.mic_peak_level_pct.load(Ordering::Relaxed),
                mic.auth_failures.load(Ordering::Relaxed),
            ));
        }
        #[cfg(target_os = "windows")]
        summary.push_str(&format!(
            "\nWinFW   : configured={}",
            self.windows_firewall_ok
        ));
        ctx.copy_text(audioshare_protocol::diagnostics::export_report(&summary));
        self.show_toast("Diagnostics copied to clipboard");
    }

    pub(crate) fn copy_wifi_trace_csv(&mut self, ctx: &egui::Context) {
        if let Some(ref client) = self.client_engine {
            let csv = client.export_trace_csv();
            ctx.copy_text(csv);
            self.show_toast("Packet trace CSV copied");
        }
    }

    pub(crate) fn render_latency_hud_modal(&mut self, ctx: &egui::Context) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let max_h = (ctx.content_rect().height() - 80.0).max(260.0);

        let modal = egui::Modal::new(egui::Id::unique("studio_latency_hud_modal")).show(ctx, |ui| {
            ui.set_width(640.0_f32.min(ctx.content_rect().width() - 48.0));
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Latency Breakdown HUD (F12)")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.latency_debug = false;
                    }
                    if self.client_engine.is_some()
                        && ui.small_button("Copy Wi-Fi Trace CSV").clicked()
                    {
                        self.copy_wifi_trace_csv(ctx);
                    }
                    if ui.small_button("Copy Diagnostics").clicked() {
                        self.copy_diagnostics_report(ctx);
                    }
                });
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(max_h)
                .show(ui, |ui| {
                    self.render_latency_debug(ui);
                });
        });

        if modal.should_close() {
            self.latency_debug = false;
        }
    }

    fn render_latency_debug(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let mut any_engine = false;

        if let Some(ref host) = self.host_engine {
            any_engine = true;
            let cap_ms = host.telemetry.capture_buffer_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let pkt_ms =
                host.telemetry.tx_packet_interval_us.load(Ordering::Relaxed) as f32 / 1000.0;
            let subframes = host
                .telemetry
                .tx_subframes_per_packet
                .load(Ordering::Relaxed);
            let codec_mode = host.telemetry.active_codec_mode.load(Ordering::Relaxed);
            let codec_name = host_codec_display_name(codec_mode, self.quality_profile);
            let bt_max = host
                .telemetry
                .max_client_bt_delay_ms
                .load(Ordering::Relaxed);
            let downstream_max = host
                .telemetry
                .max_client_downstream_delay_ms
                .load(Ordering::Relaxed);
            let room_trim = host
                .telemetry
                .manual_group_sync_trim_ms
                .load(Ordering::Relaxed);
            let rebinds = host.telemetry.hotplug_rebinds.load(Ordering::Relaxed);
            let max_true_loss = host
                .telemetry
                .max_client_true_loss_permille
                .load(Ordering::Relaxed);
            let max_late_drop = host
                .telemetry
                .max_client_late_drop_permille
                .load(Ordering::Relaxed);
            let max_jitter_p95 = host
                .telemetry
                .max_client_jitter_p95_us
                .load(Ordering::Relaxed);
            let max_owd_grad = host
                .telemetry
                .max_client_owd_gradient_ms_x10
                .load(Ordering::Relaxed);
            let sonar_label = match (
                self.measured_sonar_ms,
                self.measured_sonar_at.map(|t| t.elapsed().as_secs()),
            ) {
                (Some(ms), Some(age)) => format!("{ms:.1} ms ({age}s ago)"),
                (Some(ms), None) => format!("{ms:.1} ms"),
                _ => "not measured".to_string(),
            };

            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Host Pipeline: Capture -> UDP TX")
                            .size(13.5)
                            .strong(),
                    );
                    uw::status_pill(ui, "wire v3 (0xA5)", p.ok_bg, p.ok_fg);
                    uw::status_pill(ui, codec_name, p.ok_bg, p.ok_fg);
                    if host.telemetry.bt_10ms_gate_active.load(Ordering::Relaxed) {
                        uw::status_pill(ui, "BT 10ms Gate", p.warn_bg, p.warn_fg);
                    }
                });
                ui.add_space(4.0);
                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Packetization",
                        &format!("{pkt_ms:.1} ms ({subframes} x {SUBFRAME_MS:.1} ms)"),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Capture Backlog",
                        &format!("{cap_ms:.1} ms"),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Host Pipeline Total",
                        &format!("{:.1} ms ({codec_name})", cap_ms + pkt_ms),
                    );
                });
                ui.add_space(4.0);
                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Downstream Max",
                        &format!("{downstream_max} ms (BT max {bt_max} ms)"),
                    );
                    uw::metric_tile(&mut cols[1], dark, "Room Trim", &format!("+{room_trim} ms"));
                    uw::metric_tile(&mut cols[2], dark, "Acoustic Sonar", &sonar_label);
                    uw::metric_tile(&mut cols[3], dark, "Hotplug Rebinds", &format!("{rebinds}"));
                });
                ui.add_space(4.0);
                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "True Loss (Max)",
                        &format!("{:.1}%", f32::from(max_true_loss) / 10.0),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Late Drop (Max)",
                        &format!("{:.1}%", f32::from(max_late_drop) / 10.0),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Jitter p95 (Max)",
                        &format!("{:.1} ms", f32::from(max_jitter_p95) / 1000.0),
                    );
                    uw::metric_tile(
                        &mut cols[3],
                        dark,
                        "OWD Gradient",
                        &format!("{:+.1} ms", f32::from(max_owd_grad) / 10.0),
                    );
                });
                let clients = host.connected_clients();
                if clients.is_empty() {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new("No receivers connected.")
                            .size(11.0)
                            .color(p.muted_text),
                    );
                } else {
                    ui.add_space(6.0);
                    ui.separator();
                    for c in &clients {
                        ui.label(
                            egui::RichText::new(format_host_peer_hud_line(c))
                                .monospace()
                                .size(10.5)
                                .color(p.ink_primary),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "    ASULCTR3: {}",
                                format_client_v3_telemetry(
                                    c.true_loss_permille,
                                    c.late_drop_permille,
                                    c.jitter_p95_us,
                                    c.owd_gradient_ms_x10,
                                )
                            ))
                            .monospace()
                            .size(10.5)
                            .color(p.muted_text),
                        );
                    }
                }
            });
        }

        if any_engine {
            ui.add_space(6.0);
        }

        if let Some(ref client) = self.client_engine {
            any_engine = true;
            let snap = client.telemetry.latency_snapshot(DESKTOP_OUTPUT_BUFFER_MS);

            uw::studio_card(ui, dark, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Client Pipeline: Ingress -> Speaker")
                            .size(13.5)
                            .strong(),
                    );
                    uw::status_pill(
                        ui,
                        &format!("Estimated One-Way: {:.1} ms", snap.estimated_one_way_ms()),
                        p.ok_bg,
                        p.ok_fg,
                    );
                    uw::status_pill(
                        ui,
                        if snap.prebuffer_ready {
                            "READY"
                        } else {
                            "FILLING"
                        },
                        p.ctrl_fill,
                        p.ink_primary,
                    );
                });
                ui.separator();

                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Sender Packetization",
                        &format!("{:.1} ms ({})", snap.packet_interval_ms, snap.codec_name()),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Network Jitter",
                        &format!("{:.1} ms", snap.network_jitter_ms),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Adaptive Cushion",
                        &format!("{:.1} ms", snap.adaptive_buffer_ms),
                    );
                });

                ui.columns(3, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "Target FIFO",
                        &format!(
                            "{:.1} ms (Group +{:.1} ms)",
                            snap.target_buffer_ms, snap.group_sync_extra_ms
                        ),
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Buffered Now",
                        &format!("{:.1} ms", snap.buffered_audio_ms),
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Downstream + Lookahead",
                        &format!(
                            "{:.1} ms + {:.1} ms",
                            snap.downstream_stage_ms(),
                            snap.codec_lookahead_ms
                        ),
                    );
                });

                ui.columns(4, |cols| {
                    uw::metric_tile(
                        &mut cols[0],
                        dark,
                        "DAC Queue",
                        &if snap.hardware_delay_ms > 0 {
                            format!("{} ms (measured)", snap.hardware_delay_ms)
                        } else {
                            "not measured".to_string()
                        },
                    );
                    uw::metric_tile(
                        &mut cols[1],
                        dark,
                        "Bluetooth Estimate",
                        &if snap.bluetooth_delay_ms > 0 {
                            format!("{} ms (A2DP)", snap.bluetooth_delay_ms)
                        } else {
                            "not routed".to_string()
                        },
                    );
                    uw::metric_tile(
                        &mut cols[2],
                        dark,
                        "Desktop Output Buffer",
                        &format!("{:.1} ms", snap.output_buffer_ms),
                    );
                    uw::metric_tile(
                        &mut cols[3],
                        dark,
                        "Prebuffer / Codec",
                        &format!(
                            "{} • {}",
                            if snap.prebuffer_ready {
                                "READY"
                            } else {
                                "FILLING"
                            },
                            snap.codec_name()
                        ),
                    );
                });

                let fill = if snap.target_buffer_ms > 0.0 {
                    (snap.buffered_audio_ms / snap.target_buffer_ms).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(fill)
                        .fill(p.sig_cyan)
                        .text(format!(
                            "FIFO Fill: {:.1} / {:.1} ms ({:.0}%)",
                            snap.buffered_audio_ms,
                            snap.target_buffer_ms,
                            fill * 100.0
                        )),
                );

                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Estimate = packetization + target FIFO + max(DAC, BT, desktop output) + codec lookahead. \
                         Group sync is already inside the target FIFO. Excludes one-way network transit and the acoustic air path; use the sonar for end-to-end.",
                    )
                    .size(11.0)
                    .color(p.muted_text),
                );
            });
        }

        if !any_engine {
            uw::studio_card(ui, dark, |ui| {
                ui.label("Start the Host Server or connect to a Client to see live latency.");
            });
        }
    }
}
