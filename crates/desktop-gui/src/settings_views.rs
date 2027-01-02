//! Network/PIN security workspace, VB-Cable onboarding card, and non-stacking modal dialogs.

use std::time::Instant;

use audioshare_host_engine::discovery_and_os::set_os_boot_autostart;
use audioshare_host_engine::DEFAULT_PORT;
use audioshare_protocol::sync_and_eq::build_qr_connect_uri;
use eframe::egui;

use super::state::{format_firewall_status_pill, ActiveModal, FirewallCheckStatus};
#[cfg(target_os = "windows")]
use super::state::WorkspaceTab;
use super::ui_widgets as uw;
#[cfg(target_os = "windows")]
use super::vbcable::{VbCableOnboardingState, VbCableStatus, VBCABLE_DOWNLOAD_URL};
use super::AudioShareApp;

impl AudioShareApp {
    #[cfg(target_os = "windows")]
    pub(crate) fn render_vbcable_onboarding_card(&mut self, ui: &mut egui::Ui, tab: WorkspaceTab) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        ui.add_space(6.0);
        if self.is_vbcable_initial_scan_pending() {
            ui.horizontal(|ui| {
                let content_w = (ui.available_width() - 28.0).max(80.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(content_w, 0.0),
                    egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                    |ui| {
                        uw::status_pill(
                            ui,
                            "Scanning for VB-Cable…",
                            uw::with_alpha(p.sig_cyan, 28),
                            p.sig_cyan,
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("×")
                        .on_hover_text("Dismiss VB-Cable card")
                        .clicked()
                    {
                        self.vbcable_card_dismissed = true;
                    }
                });
            });
            return;
        }

        let status = self.vbcable_status_for_tab(tab);
        let pill_label = status.status_pill_label();

        match status.state {
            VbCableOnboardingState::InstalledAndSelected => {
                ui.horizontal(|ui| {
                    let content_w = (ui.available_width() - 28.0).max(80.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(content_w, 0.0),
                        egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                        |ui| {
                            uw::status_pill(ui, &pill_label, p.ok_bg, p.ok_fg);
                            let scan_lbl = if self.vbcable_scan_in_flight {
                                "Scanning…"
                            } else {
                                "Re-scan Audio Devices"
                            };
                            if ui
                                .add_enabled(
                                    !self.vbcable_scan_in_flight,
                                    egui::Button::new(egui::RichText::new(scan_lbl).size(11.0)),
                                )
                                .clicked()
                            {
                                self.dispatch_vbcable_scan(&ctx);
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .small_button("×")
                            .on_hover_text("Dismiss VB-Cable card")
                            .clicked()
                        {
                            self.vbcable_card_dismissed = true;
                        }
                    });
                });
            }
            VbCableOnboardingState::InstalledNotSelected { device_name } => {
                uw::studio_card(ui, dark, |ui| {
                    ui.horizontal(|ui| {
                        let content_w = (ui.available_width() - 28.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(content_w, 0.0),
                            egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                            |ui| {
                                let allow_vs_select =
                                    Self::vbcable_card_allows_virtual_speaker_select(tab);
                                let (badge_label, badge_bg, badge_fg) = if allow_vs_select {
                                    (
                                        pill_label.clone(),
                                        uw::with_alpha(p.sig_cyan, 28),
                                        p.sig_cyan,
                                    )
                                } else {
                                    (
                                        format!("VB-Cable Ready · {device_name}"),
                                        p.ok_bg,
                                        p.ok_fg,
                                    )
                                };
                                uw::status_pill(ui, &badge_label, badge_bg, badge_fg);
                                if allow_vs_select
                                    && ui
                                        .button(
                                            egui::RichText::new("Select VB-Cable Output")
                                                .size(11.5)
                                                .strong()
                                                .color(p.ink_primary),
                                        )
                                        .on_hover_text(
                                            "Enable Virtual Speaker routing using the highest-priority VB-Cable endpoint",
                                        )
                                        .clicked()
                                {
                                    self.select_vbcable_output(device_name, Some(&ctx));
                                }
                                let scan_lbl = if self.vbcable_scan_in_flight {
                                    "Scanning…"
                                } else {
                                    "Re-scan Audio Devices"
                                };
                                if ui
                                    .add_enabled(
                                        !self.vbcable_scan_in_flight,
                                        egui::Button::new(egui::RichText::new(scan_lbl).size(11.0)),
                                    )
                                    .clicked()
                                {
                                    self.dispatch_vbcable_scan(&ctx);
                                }
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Dismiss VB-Cable card")
                                .clicked()
                            {
                                self.vbcable_card_dismissed = true;
                            }
                        });
                    });
                });
            }
            VbCableOnboardingState::NotDetected => {
                uw::studio_card(ui, dark, |ui| {
                    ui.horizontal(|ui| {
                        let content_w = (ui.available_width() - 28.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(content_w, 0.0),
                            egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true),
                            |ui| {
                                uw::status_pill(ui, &pill_label, p.warn_bg, p.warn_fg);
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Dismiss VB-Cable card")
                                .clicked()
                            {
                                self.vbcable_card_dismissed = true;
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(
                            "Install free VB-Cable to mute PC speakers automatically or enable Phone Virtual Mic.",
                        )
                        .size(11.5)
                        .color(p.muted_text),
                    );
                    ui.add_space(4.0);
                    for step in VbCableStatus::onboarding_steps() {
                        ui.label(
                            egui::RichText::new(step)
                                .size(11.0)
                                .color(p.ink_primary),
                        );
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button(
                                egui::RichText::new("Open VB-Cable Download Page")
                                    .size(11.5)
                                    .strong()
                                    .color(p.sig_cyan),
                            )
                            .on_hover_text(VBCABLE_DOWNLOAD_URL)
                            .clicked()
                        {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(VBCABLE_DOWNLOAD_URL));
                        }
                        let scan_lbl = if self.vbcable_scan_in_flight {
                            "Scanning…"
                        } else {
                            "Re-scan Audio Devices"
                        };
                        if ui
                            .add_enabled(
                                !self.vbcable_scan_in_flight,
                                egui::Button::new(egui::RichText::new(scan_lbl).size(11.5)),
                            )
                            .clicked()
                        {
                            self.dispatch_vbcable_scan(&ctx);
                        }
                    });
                });
            }
        }
    }

    // =====================================================================
    // WORKSPACE 4: NETWORK & PIN SECURITY
    // =====================================================================
    pub(crate) fn render_network_workspace(&mut self, ui: &mut egui::Ui) {
        let two_col = ui.available_width() >= 860.0;
        if two_col {
            ui.columns(2, |cols| {
                self.render_network_pin_card(&mut cols[0]);
                cols[0].add_space(8.0);
                self.render_network_hotspot_card(&mut cols[0]);
                self.render_network_adapters_card(&mut cols[1]);
            });
        } else {
            self.render_network_pin_card(ui);
            ui.add_space(8.0);
            self.render_network_adapters_card(ui);
            ui.add_space(8.0);
            self.render_network_hotspot_card(ui);
        }
    }

    fn render_network_pin_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        uw::studio_card(ui, dark, |ui| {
            ui.label(
                egui::RichText::new("ChaCha20-Poly1305 PIN Encryption")
                    .size(13.5)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(4.0);

            if uw::setting_switch_row(
                ui,
                dark,
                "Require Pairing PIN",
                "Encrypt Host TX, Client RX, and Phone Mic UDP streams with a shared PIN",
                &mut self.enable_pin_encryption,
            ) {
                self.apply_pin_now();
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Pairing PIN:").size(12.0).color(p.muted_text));
                let resp = ui.add_sized(
                    [130.0, 26.0],
                    egui::TextEdit::singleline(&mut self.pairing_pin).hint_text("e.g. 482910"),
                );
                if resp.changed() {
                    self.pin_dirty = true;
                }
                let enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let lbl = if self.pin_dirty {
                    "Save & Apply PIN *"
                } else {
                    "Apply PIN"
                };
                if ui.button(lbl).clicked() || enter_pressed {
                    self.apply_pin_now();
                }
                if ui.button("New PIN").clicked() {
                    self.pairing_pin = Self::generate_initial_pairing_pin();
                    self.enable_pin_encryption = true;
                    self.apply_pin_now();
                }
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Clearing the PIN and applying automatically disables encryption so PC & Android never disagree.",
                )
                .size(11.0)
                .color(p.muted_text),
            );
        });
    }

    fn render_network_hotspot_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("1-Hop Direct Wi-Fi Hotspot")
                        .size(13.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let lbl = if self.hotspot_task_in_flight {
                        "Working…"
                    } else if self.direct_hotspot_active {
                        "Stop Hotspot"
                    } else {
                        "Start Hotspot"
                    };
                    if ui
                        .add_enabled(!self.hotspot_task_in_flight, egui::Button::new(lbl))
                        .clicked()
                    {
                        if self.direct_hotspot_active {
                            self.dispatch_hotspot_stop(&ctx);
                        } else {
                            self.dispatch_hotspot_start(&ctx);
                        }
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("SSID:").size(11.5).color(p.muted_text));
                let ssid_resp = ui.add_sized(
                    [150.0, 24.0],
                    egui::TextEdit::singleline(&mut self.hotspot_ssid),
                );
                ui.label(egui::RichText::new("Pass:").size(11.5).color(p.muted_text));
                let pass_resp = ui.add_sized(
                    [124.0, 24.0],
                    egui::TextEdit::singleline(&mut self.hotspot_pass)
                        .password(!self.show_hotspot_pass),
                );
                let vis_lbl = if self.show_hotspot_pass { "Hide" } else { "Show" };
                if ui.small_button(vis_lbl).clicked() {
                    self.show_hotspot_pass = !self.show_hotspot_pass;
                }
                if ui
                    .add_enabled(
                        self.hotspot_config_dirty,
                        egui::Button::new("Apply").small(),
                    )
                    .clicked()
                    && self.apply_hotspot_input_events(false, true, true)
                {
                    self.show_toast("Hotspot credentials saved");
                }
                let changed = ssid_resp.changed() || pass_resp.changed();
                let lost_focus = ssid_resp.lost_focus() || pass_resp.lost_focus();
                let enter_pressed = (ssid_resp.has_focus()
                    || pass_resp.has_focus()
                    || lost_focus)
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                self.apply_hotspot_input_events(changed, lost_focus, enter_pressed);
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&self.hotspot_status)
                    .size(11.0)
                    .color(p.muted_text),
            );
        });
    }

    fn render_network_adapters_card(&mut self, ui: &mut egui::Ui) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);
        let ctx = ui.ctx().clone();

        uw::studio_card(ui, dark, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Network Interfaces & Firewall")
                        .size(13.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Refresh").clicked() {
                        self.refresh_interfaces_preserving_qr();
                    }
                    if ui.small_button("Pair QR").clicked() {
                        self.open_exclusive_modal(ActiveModal::Qr);
                    }
                });
            });
            ui.add_space(6.0);
            if self.interfaces.is_empty() {
                ui.label(
                    egui::RichText::new("No active LAN or USB adapters found.")
                        .size(11.5)
                        .color(p.warn_fg),
                );
            } else {
                let mut copied_ep: Option<String> = None;
                for (idx, iface) in self.interfaces.iter().enumerate() {
                    let tag = if iface.is_usb_tethering {
                        "[USB]"
                    } else {
                        "[LAN]"
                    };
                    let ep = format!("{}:{}", iface.ip, DEFAULT_PORT);
                    ui.horizontal(|ui| {
                        if uw::pill_choice(
                            ui,
                            dark,
                            self.selected_qr_iface_idx == idx,
                            &format!("{tag} {} · {}", iface.name, ep),
                        ) {
                            self.selected_qr_iface_idx = idx;
                        }
                        if ui.small_button("Copy IP").clicked() {
                            ui.ctx().copy_text(ep.clone());
                            copied_ep = Some(ep);
                        }
                    });
                    ui.add_space(3.0);
                }
                if let Some(ep) = copied_ep {
                    self.show_toast(format!("Copied {ep}"));
                }
            }

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);
            let fw_status = self.firewall_check_status();
            let fw_status_text = format_firewall_status_pill(fw_status);
            let (fw_bg, fw_fg) = match fw_status {
                FirewallCheckStatus::Ok => (p.ok_bg, p.ok_fg),
                FirewallCheckStatus::Blocked => (p.warn_bg, p.warn_fg),
                FirewallCheckStatus::Checking => (p.ctrl_fill, p.muted_text),
            };
            ui.horizontal_wrapped(|ui| {
                uw::status_pill(ui, fw_status_text, fw_bg, fw_fg);
                let probe_lbl = if self.firewall_probe_in_flight {
                    "Checking…"
                } else {
                    "Check Firewall"
                };
                if ui
                    .add_enabled(
                        !self.firewall_probe_in_flight && !self.firewall_task_in_flight,
                        egui::Button::new(probe_lbl).small(),
                    )
                    .clicked()
                {
                    self.dispatch_firewall_probe(Some(&ctx));
                }
                let fw_lbl = if self.firewall_task_in_flight {
                    "Configuring Firewall…"
                } else {
                    "Configure OS Firewall (UDP 65530–65532)"
                };
                if ui
                    .add_enabled(!self.firewall_task_in_flight, egui::Button::new(fw_lbl))
                    .clicked()
                {
                    self.dispatch_open_firewall(&ctx);
                }
            });
        });
    }

    // =====================================================================
    // NON-STACKING MODALS (Pair QR, Prefs, Latency HUD, Quit Confirm)
    // =====================================================================
    pub(crate) fn render_qr_modal(&mut self, ctx: &egui::Context) {
        self.flush_pin_if_dirty();
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        let modal = egui::Modal::new(egui::Id::unique("studio_qr_modal")).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Pair Android Phone via QR Code")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.show_qr_modal = false;
                    }
                });
            });
            ui.add_space(8.0);

            let pin = self.pairing_pin.trim();
            let pin_opt = if self.enable_pin_encryption && !pin.is_empty() {
                Some(pin)
            } else {
                None
            };

            ui.vertical_centered(|ui| {
                if self.interfaces.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, iface) in self.interfaces.iter().enumerate() {
                            let tag = if iface.is_usb_tethering {
                                "[USB]"
                            } else {
                                "[LAN]"
                            };
                            if uw::pill_choice(
                                ui,
                                dark,
                                self.selected_qr_iface_idx == idx,
                                &format!("{tag} {} ({})", iface.name, iface.ip),
                            ) {
                                self.selected_qr_iface_idx = idx;
                            }
                        }
                    });
                    ui.add_space(8.0);
                }

                if let Some(primary_ip) = self
                    .interfaces
                    .get(self.selected_qr_iface_idx)
                    .or_else(|| self.interfaces.first())
                    .map(|i| i.ip.to_string())
                {
                    let uri = build_qr_connect_uri(&primary_ip, DEFAULT_PORT, pin_opt);
                    ui.label("Scan with AudioShare Ultra on Android:");
                    ui.add_space(8.0);
                    uw::draw_qr_code(ui, &uri, &mut self.qr_cache, 220.0);
                    ui.add_space(8.0);
                    uw::status_pill(ui, &uri, p.bg_well, p.sig_cyan);
                    ui.add_space(8.0);
                    if ui.button("Copy Connection URI").clicked() {
                        ui.ctx().copy_text(uri.clone());
                        self.toast = Some(("Copied Connection URI".into(), Instant::now()));
                    }
                } else {
                    ui.label(
                        egui::RichText::new("No active LAN or USB adapter found.")
                            .size(12.0)
                            .color(p.warn_fg),
                    );
                }
            });
        });

        if modal.should_close() {
            self.show_qr_modal = false;
        }
    }

    pub(crate) fn render_settings_modal(&mut self, ctx: &egui::Context) {
        let dark = self.dark_mode;
        let p = uw::Palette::for_mode(dark);

        let modal = egui::Modal::new(egui::Id::unique("studio_prefs_modal")).show(ctx, |ui| {
            let max_w = (ctx.content_rect().width() - 48.0).clamp(320.0, 480.0);
            ui.set_width(max_w);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Preferences & Diagnostics")
                        .size(14.5)
                        .strong()
                        .color(p.ink_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Close").clicked() {
                        self.close_settings_modal();
                    }
                });
            });
            ui.add_space(8.0);

            let max_h = (ctx.content_rect().height() - 120.0).max(260.0);
            egui::ScrollArea::vertical().max_height(max_h).show(ui, |ui| {
            if uw::setting_switch_row(
                ui,
                dark,
                "Auto-Start Broadcast on Launch",
                "Immediately start Host Server when AudioShare Ultra opens",
                &mut self.autostart_stream_on_launch,
            ) {
                self.save_persistent_config();
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Start App on OS Login",
                "Register AudioShare Ultra in desktop session startup",
                &mut self.os_boot_autostart,
            ) {
                let msg = set_os_boot_autostart(self.os_boot_autostart);
                self.save_persistent_config();
                self.show_toast(msg);
            }
            if uw::setting_switch_row(
                ui,
                dark,
                "Minimize on Window Close",
                "Keep active audio stream running in background when closing window",
                &mut self.minimize_on_close,
            ) {
                self.save_persistent_config();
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
                "Carbon-Obsidian Dark Theme",
                "Off = Braun Warm Aluminum daylight console with recessed dark instrument wells",
                &mut self.dark_mode,
            ) {
                uw::apply_studio_theme(ctx, self.dark_mode);
                self.save_persistent_config();
            }

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Updates")
                    .size(12.5)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(2.0);
            if uw::setting_switch_row(
                ui,
                dark,
                "Check for updates automatically",
                "Opt-in: checks GitHub Releases at most once every 24h on startup while idle",
                &mut self.auto_check_updates,
            ) {
                self.save_persistent_config();
            }
            ui.add_space(4.0);
            let mut action_check_now = false;
            let mut action_install: Option<(super::updater::UpdateAsset, super::updater::InstallCapability)> =
                None;
            let mut action_open_url: Option<String> = None;
            let mut action_quit_app = false;
            ui.horizontal_wrapped(|ui| {
                let busy = self.update_check_in_flight
                    || self.update_install_in_flight
                    || self.update_blocks_new_starts();
                let check_lbl = if self.update_check_in_flight {
                    "Checking…"
                } else {
                    "Check Now"
                };
                if ui.add_enabled(!busy, egui::Button::new(check_lbl)).clicked() {
                    action_check_now = true;
                }
                match &self.update_status {
                    super::updater::UpdateUiStatus::Idle => {}
                    super::updater::UpdateUiStatus::Checking => {
                        uw::status_pill(
                            ui,
                            "Checking…",
                            uw::with_alpha(p.sig_cyan, 28),
                            p.sig_cyan,
                        );
                    }
                    super::updater::UpdateUiStatus::UpToDate { checked_version } => {
                        uw::status_pill(
                            ui,
                            &format!("Up to date (v{checked_version})"),
                            p.ok_bg,
                            p.ok_fg,
                        );
                    }
                    super::updater::UpdateUiStatus::Available(offer) => {
                        uw::status_pill(
                            ui,
                            &format!("Update available: v{}", offer.version),
                            uw::with_alpha(p.sig_cyan, 28),
                            p.sig_cyan,
                        );
                        if offer.capability.can_self_install() {
                            if let Some(asset) = &offer.asset {
                                let stream_active = self.any_stream_active();
                                let start_in_flight = self.phone_mic_task_in_flight
                                    || self.hotspot_task_in_flight
                                    || self.app_route_task_in_flight
                                    || self.firewall_task_in_flight
                                    || self.snapshot_export_in_flight;
                                let btn = ui
                                    .add_enabled(
                                        !busy && !stream_active && !start_in_flight,
                                        egui::Button::new(
                                            egui::RichText::new("Install & Restart")
                                                .strong()
                                                .color(p.ink_primary),
                                        ),
                                    )
                                    .on_disabled_hover_text(if stream_active || start_in_flight {
                                        "Stop active stream before installing update"
                                    } else {
                                        "Update operation in progress"
                                    });
                                if btn.clicked() {
                                    action_install =
                                        Some((asset.clone(), offer.capability.clone()));
                                }
                            }
                        } else if ui
                            .button(
                                egui::RichText::new("Open Release Page")
                                    .strong()
                                    .color(p.sig_cyan),
                            )
                            .on_hover_text(&offer.release_url)
                            .clicked()
                        {
                            action_open_url = Some(offer.release_url.clone());
                        }
                    }
                    super::updater::UpdateUiStatus::Installing => {
                        uw::status_pill(
                            ui,
                            "Downloading & verifying…",
                            uw::with_alpha(p.sig_cyan, 28),
                            p.sig_cyan,
                        );
                    }
                    super::updater::UpdateUiStatus::InstalledPendingExit => {
                        uw::status_pill(ui, "Update installed — restarting…", p.ok_bg, p.ok_fg);
                    }
                    super::updater::UpdateUiStatus::InstalledManualRestartRequired(err) => {
                        ui.scope(|ui| {
                            uw::status_pill(
                                ui,
                                "Update installed — please restart manually",
                                p.warn_bg,
                                p.warn_fg,
                            )
                        })
                        .response
                        .on_hover_text(format!("Auto-relaunch failed: {err}"));
                        if ui.button("Quit App").clicked() {
                            action_quit_app = true;
                        }
                    }
                    super::updater::UpdateUiStatus::Error(err) => {
                        let short = uw::truncate_schematic_label(&format!("Error: {err}"), 48);
                        ui.scope(|ui| uw::status_pill(ui, &short, p.warn_bg, p.warn_fg)).response.on_hover_text(err);
                    }
                }
            });
            if action_check_now {
                self.dispatch_update_check(ctx);
            }
            if let Some((asset, cap)) = action_install {
                self.dispatch_update_install(asset, cap, ctx);
            }
            if let Some(url) = action_open_url {
                if let Err(err) = super::updater::open_release_page(&url) {
                    self.show_toast(err);
                }
            }
            if action_quit_app {
                self.force_quit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }

            ui.add_space(8.0);
            ui.separator();
            ui.label(
                egui::RichText::new(format!(
                    "AudioShare Ultra v{} ({}/{})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                ))
                .size(11.5)
                .color(p.muted_text),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Copy Diagnostics Report").clicked() {
                    self.copy_diagnostics_report(ctx);
                }
                if self.client_engine.is_some() && ui.button("Copy Wi-Fi Trace CSV").clicked() {
                    self.copy_wifi_trace_csv(ctx);
                }
            });

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                let quit_btn = egui::Button::new(
                    egui::RichText::new("Quit AudioShare Ultra")
                        .size(11.5)
                        .strong()
                        .color(egui::Color32::WHITE),
                )
                .fill(p.danger)
                .corner_radius(egui::CornerRadius::same(4));
                if ui.add(quit_btn).clicked() {
                    self.save_persistent_config();
                    if self.any_stream_active() {
                        self.open_exclusive_modal(ActiveModal::QuitConfirm);
                    } else {
                        self.force_quit = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            });
            });
        });

        if modal.should_close() {
            self.close_settings_modal();
        }
    }

    pub(crate) fn render_quit_confirm_modal(&mut self, ctx: &egui::Context) {
        let p = uw::Palette::for_mode(self.dark_mode);
        let modal = egui::Modal::new(egui::Id::unique("studio_quit_confirm_modal")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(
                egui::RichText::new("Active Audio Streams Running")
                    .size(14.0)
                    .strong()
                    .color(p.ink_primary),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Quitting now will stop active broadcast, receive, or phone mic streams.",
                )
                .size(12.0)
                .color(p.muted_text),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    self.show_quit_confirm_modal = false;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let quit_btn = egui::Button::new(
                        egui::RichText::new("Stop Streams & Quit")
                            .strong()
                            .color(egui::Color32::WHITE),
                    )
                    .fill(p.danger);
                    if ui.add(quit_btn).clicked() {
                        self.save_persistent_config();
                        self.force_quit = true;
                        self.show_quit_confirm_modal = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });
        if modal.should_close() {
            self.show_quit_confirm_modal = false;
        }
    }
}
