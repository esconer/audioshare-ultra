//! Background OS/engine worker result types, detached thread dispatchers,
//! frame-drain state machine, and idempotent shutdown teardown.

use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};

use audioshare_host_engine::app_routing::{
    list_active_audio_apps, restore_all_apps_to_default_sink, route_single_app_to_audioshare,
    AudioAppEntry,
};
use audioshare_host_engine::bt_optimization::{
    reset_video_lipsync_offset_blocking, LipsyncSessionTracker,
};
#[cfg(target_os = "windows")]
use audioshare_host_engine::discovery_and_os::is_windows_firewall_configured;
use audioshare_host_engine::discovery_and_os::{
    open_os_firewall_ports_with_status, DirectHotspotController, VirtualSpeakerAndRadioGuard,
};
use audioshare_host_engine::virtual_mic::{PhoneMicReceiver, PhoneRxRoutingMode, PHONE_MIC_PORT};
use audioshare_protocol::dsp::AudioSnapshotRing;
use audioshare_protocol::crypto::SessionKey;
use eframe::egui;

use super::state::{
    format_phone_mic_listening_status, format_snapshot_export_status, snapshot_export_dir,
    write_snapshot_wav_to_dir,
};
use super::updater::{
    download_and_apply_update, fetch_latest_manifest, now_epoch_secs, InstallCapability,
    UpdateAsset, UpdateCheckOutcome, UpdateUiStatus,
};
use super::AudioShareApp;

/// Results sent back from detached workers that run blocking OS/engine
/// operations (firewall, hotspot, PipeWire/WASAPI app routing, and
/// `PhoneMicReceiver` start/stop). `logic()` drains the channel every frame so
/// the egui thread never stalls on `pkexec`, `netsh`, `nmcli`, `pactl`, or
/// audio device setup/teardown.
pub(crate) enum BgTaskResult {
    Firewall {
        msg: String,
        firewall_ok: bool,
    },
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    FirewallProbe {
        firewall_ok: bool,
    },
    HotspotStart {
        result: Result<String, String>,
    },
    HotspotStop,
    AudioApps {
        apps: Vec<AudioAppEntry>,
    },
    AppRoute {
        session_gen: u64,
        app_id: u32,
        app_pid: u32,
        result: Result<String, String>,
    },
    AppRestore {
        msg: String,
    },
    PhoneMicStart {
        requested_mode: PhoneRxRoutingMode,
        fallback_mode: PhoneRxRoutingMode,
        result: Result<PhoneMicReceiver, String>,
    },
    PhoneMicStop,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    PhoneMicRestartAborted {
        fallback_mode: PhoneRxRoutingMode,
        receiver: PhoneMicReceiver,
        msg: String,
    },
    SnapshotExport {
        result: Result<std::path::PathBuf, String>,
    },
    VbCableScan {
        detected_device: Option<String>,
    },
    UpdateCheckDone {
        result: Result<UpdateCheckOutcome, String>,
        checked_at_epoch_secs: u64,
    },
    UpdateInstallDone {
        result: Result<(String, std::path::PathBuf), String>,
    },
}

impl AudioShareApp {
    // ---------------------------------------------------------------------
    // Background worker dispatch. Each helper clones the mpsc sender into a
    // detached thread so pkexec/netsh/nmcli never block the UI. Results are
    // applied in `logic()` (see `drain_bg_tasks`).
    // ---------------------------------------------------------------------

    pub(crate) fn dispatch_firewall_probe(&mut self, ctx: Option<&egui::Context>) {
        if self.firewall_probe_in_flight {
            return;
        }
        self.firewall_probe_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.cloned();
        std::thread::spawn(move || {
            #[cfg(target_os = "windows")]
            let firewall_ok = is_windows_firewall_configured();
            #[cfg(not(target_os = "windows"))]
            let firewall_ok = true;
            let _ = tx.send(BgTaskResult::FirewallProbe { firewall_ok });
            if let Some(c) = ctx_clone {
                c.request_repaint();
            }
        });
    }

    pub(crate) fn dispatch_open_firewall(&mut self, ctx: &egui::Context) {
        if self.firewall_task_in_flight {
            return;
        }
        self.firewall_task_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let (msg, firewall_ok) = open_os_firewall_ports_with_status();
            let _ = tx.send(BgTaskResult::Firewall { msg, firewall_ok });
            ctx_clone.request_repaint();
        });
        self.show_toast("Opening firewall ports (65530-65532/UDP)…");
    }

    pub(crate) fn dispatch_hotspot_start(&mut self, ctx: &egui::Context) {
        if self.block_start_for_update() || self.hotspot_task_in_flight {
            return;
        }
        self.flush_hotspot_config_if_dirty();
        self.hotspot_task_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        let shutdown = Arc::clone(&self.shutdown_requested);
        let clean = |s: &str| s.replace(['\r', '\n'], "");
        let ssid = clean(&self.hotspot_ssid);
        let pass = clean(&self.hotspot_pass);
        std::thread::spawn(move || {
            let result = DirectHotspotController::start_direct_5ghz_hotspot(&ssid, &pass);
            if shutdown.load(Ordering::Acquire) {
                DirectHotspotController::stop_direct_hotspot();
                return;
            }
            let _ = tx.send(BgTaskResult::HotspotStart { result });
            ctx_clone.request_repaint();
        });
        self.hotspot_status = "Starting 1-Hop Direct Hotspot…".into();
    }

    pub(crate) fn dispatch_hotspot_stop(&mut self, ctx: &egui::Context) {
        if self.hotspot_task_in_flight {
            return;
        }
        self.hotspot_task_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            DirectHotspotController::stop_direct_hotspot();
            let _ = tx.send(BgTaskResult::HotspotStop);
            ctx_clone.request_repaint();
        });
        self.hotspot_status = "Stopping 1-Hop Direct Hotspot…".into();
    }

    pub(crate) fn has_bg_task_in_flight(&self) -> bool {
        self.firewall_task_in_flight
            || self.firewall_probe_in_flight
            || self.hotspot_task_in_flight
            || self.audio_apps_task_in_flight
            || self.app_route_task_in_flight
            || self.phone_mic_task_in_flight
            || self.snapshot_export_in_flight
            || self.vbcable_scan_in_flight
            || self.update_check_in_flight
            || self.update_install_in_flight
    }

    pub(crate) fn dispatch_update_check(&mut self, ctx: &egui::Context) {
        if self.update_check_in_flight
            || self.update_install_in_flight
            || self.update_blocks_new_starts()
        {
            return;
        }
        self.update_check_in_flight = true;
        self.update_status = UpdateUiStatus::Checking;
        if let Some(prev) = self.update_check_handle.take() {
            if prev.is_finished() {
                let _ = prev.join();
            }
        }
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        let cancel = Arc::clone(&self.shutdown_requested);
        let current_version = env!("CARGO_PKG_VERSION");
        self.update_check_handle = Some(std::thread::spawn(move || {
            struct PanicGuard {
                tx: std::sync::mpsc::Sender<BgTaskResult>,
                ctx: egui::Context,
                sent: bool,
            }
            impl Drop for PanicGuard {
                fn drop(&mut self) {
                    if !self.sent {
                        let _ = self.tx.send(BgTaskResult::UpdateCheckDone {
                            result: Err("Update check worker exited unexpectedly.".into()),
                            checked_at_epoch_secs: 0,
                        });
                        self.ctx.request_repaint();
                    }
                }
            }
            let mut guard = PanicGuard {
                tx,
                ctx: ctx_clone,
                sent: false,
            };
            let result = fetch_latest_manifest(current_version, Some(&cancel));
            let checked_at_epoch_secs = now_epoch_secs();
            let _ = guard.tx.send(BgTaskResult::UpdateCheckDone {
                result,
                checked_at_epoch_secs,
            });
            guard.sent = true;
            guard.ctx.request_repaint();
        }));
    }

    pub(crate) fn dispatch_update_install(
        &mut self,
        asset: UpdateAsset,
        cap: InstallCapability,
        ctx: &egui::Context,
    ) {
        if self.update_install_in_flight
            || self.update_check_in_flight
            || self.update_blocks_new_starts()
        {
            return;
        }
        if self.any_stream_active()
            || self.phone_mic_task_in_flight
            || self.hotspot_task_in_flight
            || self.app_route_task_in_flight
            || self.firewall_task_in_flight
            || self.snapshot_export_in_flight
        {
            self.show_toast("Stop active stream before installing an update.");
            return;
        }
        self.update_install_in_flight = true;
        self.update_status = UpdateUiStatus::Installing;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        let cancel = std::sync::Arc::clone(&self.shutdown_requested);
        let handle = std::thread::spawn(move || {
            struct PanicGuard {
                tx: std::sync::mpsc::Sender<BgTaskResult>,
                ctx: egui::Context,
                sent: bool,
            }
            impl Drop for PanicGuard {
                fn drop(&mut self) {
                    if !self.sent {
                        let _ = self.tx.send(BgTaskResult::UpdateInstallDone {
                            result: Err("Update installer worker exited unexpectedly.".into()),
                        });
                        self.ctx.request_repaint();
                    }
                }
            }
            let mut guard = PanicGuard {
                tx,
                ctx: ctx_clone,
                sent: false,
            };
            let result = download_and_apply_update(&asset, &cap, &cancel);
            let _ = guard.tx.send(BgTaskResult::UpdateInstallDone { result });
            guard.sent = true;
            guard.ctx.request_repaint();
        });
        self.update_install_handle = Some(handle);
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn dispatch_vbcable_scan(&mut self, ctx: &egui::Context) {
        if self.vbcable_scan_in_flight {
            return;
        }
        self.vbcable_scan_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let detected_device = audioshare_host_engine::find_vbcable_output_device_name();
            let _ = tx.send(BgTaskResult::VbCableScan { detected_device });
            ctx_clone.request_repaint();
        });
    }

    pub(crate) fn dispatch_snapshot_wav_export(
        &mut self,
        ring: Arc<Mutex<AudioSnapshotRing>>,
        ctx: &egui::Context,
    ) {
        struct SnapshotExportGuard {
            tx: mpsc::Sender<BgTaskResult>,
            ctx: egui::Context,
            completed: bool,
        }

        impl Drop for SnapshotExportGuard {
            fn drop(&mut self) {
                if !self.completed {
                    let _ = self.tx.send(BgTaskResult::SnapshotExport {
                        result: Err("WAV snapshot export worker panicked.".to_string()),
                    });
                    self.ctx.request_repaint();
                }
            }
        }

        if self.snapshot_export_in_flight {
            return;
        }
        self.snapshot_export_in_flight = true;
        self.client_status_msg = "Saving 30s WAV snapshot…".into();
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        let spawn_res = std::thread::Builder::new()
            .name("as-snapshot-export".into())
            .spawn(move || {
                let mut guard = SnapshotExportGuard {
                    tx: tx.clone(),
                    ctx: ctx_clone.clone(),
                    completed: false,
                };
                let mut wav = Vec::new();
                ring.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .export_wav(&mut wav);
                let dir = snapshot_export_dir();
                let unix_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let result = write_snapshot_wav_to_dir(&dir, &wav, unix_secs);
                let _ = tx.send(BgTaskResult::SnapshotExport { result });
                ctx_clone.request_repaint();
                guard.completed = true;
            });
        if let Err(e) = spawn_res {
            self.snapshot_export_in_flight = false;
            let msg =
                format_snapshot_export_status(&Err(format!("Failed to spawn export worker: {e}")));
            if self.client_engine.is_some() {
                self.client_status_msg = msg.clone();
            }
            self.show_toast(msg);
        }
    }

    pub(crate) fn dispatch_refresh_audio_apps(&mut self, ctx: &egui::Context) {
        if self.audio_apps_task_in_flight {
            return;
        }
        self.audio_apps_task_in_flight = true;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let apps = list_active_audio_apps();
            let _ = tx.send(BgTaskResult::AudioApps { apps });
            ctx_clone.request_repaint();
        });
    }

    pub(crate) fn dispatch_route_single_app(&mut self, app: AudioAppEntry, ctx: &egui::Context) {
        if self.app_route_task_in_flight {
            return;
        }
        if let Some(ref mut guard) = self.os_guard {
            guard.deactivate();
        }
        if let Some(ref host) = self.host_engine {
            host.telemetry.set_virtual_speaker_active(false);
        }
        self.app_route_task_in_flight = true;
        let session_gen = self.app_route_session_gen;
        self.app_route_status = format!("Routing {}…", app.name);
        if let Some(prev) = self.app_route_task_handle.take() {
            if prev.is_finished() {
                let _ = prev.join();
            }
        }
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        self.app_route_task_handle = Some(std::thread::spawn(move || {
            let app_id = app.id;
            let app_pid = app.pid;
            let result = route_single_app_to_audioshare(&app);
            let _ = tx.send(BgTaskResult::AppRoute {
                session_gen,
                app_id,
                app_pid,
                result,
            });
            ctx_clone.request_repaint();
        }));
    }

    /// Reclaim any pending or in-flight deferred Linux `AudioShare_Ultra`
    /// null-sink module ID before the background `AppRestore` worker unloads it.
    pub(crate) fn reclaim_pending_deferred_null_sink_module(&mut self) -> Option<String> {
        self.pending_restore_deferred_module.take().or_else(|| {
            self.in_flight_restore_deferred_module
                .lock()
                .ok()
                .and_then(|mut g| g.take())
        })
    }

    pub(crate) fn dispatch_restore_all_apps(&mut self, ctx: Option<&egui::Context>) {
        self.dispatch_restore_all_apps_then_unload(ctx, None);
    }

    /// Restore all isolated apps back to the default sink on a background
    /// worker, and only AFTER restoration finishes unload any detached Linux
    /// `AudioShare_Ultra` null-sink module so the sink is never torn down
    /// mid-restore.
    pub(crate) fn dispatch_restore_all_apps_then_unload(
        &mut self,
        ctx: Option<&egui::Context>,
        deferred_null_sink_module: Option<String>,
    ) {
        self.selected_app_idx = None;
        if self.app_route_task_in_flight {
            self.pending_restore_all_apps = true;
            if let Some(module_id) = deferred_null_sink_module {
                self.pending_restore_deferred_module = Some(module_id);
            }
            self.app_route_status = "Queued system audio restore…".into();
            return;
        }
        self.pending_restore_all_apps = false;
        let module_to_unload =
            deferred_null_sink_module.or_else(|| self.pending_restore_deferred_module.take());
        if let Some(module_id) = module_to_unload {
            if let Ok(mut guard) = self.in_flight_restore_deferred_module.lock() {
                *guard = Some(module_id);
            }
        }
        self.app_route_task_in_flight = true;
        self.app_route_status = "Restoring full system audio…".into();
        if let Some(prev) = self.app_route_task_handle.take() {
            if prev.is_finished() {
                let _ = prev.join();
            }
        }
        let shared_deferred = Arc::clone(&self.in_flight_restore_deferred_module);
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.cloned();
        self.app_route_task_handle = Some(std::thread::spawn(move || {
            let msg = restore_all_apps_to_default_sink();
            let mod_id = shared_deferred.lock().ok().and_then(|mut g| g.take());
            VirtualSpeakerAndRadioGuard::unload_detached_virtual_speaker_module(mod_id);
            let _ = tx.send(BgTaskResult::AppRestore { msg });
            if let Some(c) = ctx_clone {
                c.request_repaint();
            }
        }));
    }
}

/// Trait abstracting the runtime controls synced onto a `PhoneMicReceiver`
/// when a background start or aborted restart completes on the UI thread.
pub(crate) trait PhoneMicRuntimeTarget {
    fn set_rnnoise_enabled(&self, enabled: bool);
    fn set_speaker_bleed_ducking(&self, enabled: bool);
    fn set_ptt_mode(&self, enabled: bool);
    fn set_ptt_active(&self, active: bool);
    fn set_pickup_mode(&self, mode: audioshare_host_engine::virtual_mic::MicPickupMode);
    fn set_gate_threshold_db(&self, db: i8);
    fn set_input_gain_db(&self, db: i8);
    fn set_session_key(&self, key: Option<SessionKey>);
}

impl PhoneMicRuntimeTarget for PhoneMicReceiver {
    fn set_rnnoise_enabled(&self, enabled: bool) {
        PhoneMicReceiver::set_rnnoise_enabled(self, enabled);
    }

    fn set_speaker_bleed_ducking(&self, enabled: bool) {
        PhoneMicReceiver::set_speaker_bleed_ducking(self, enabled);
    }

    fn set_ptt_mode(&self, enabled: bool) {
        PhoneMicReceiver::set_ptt_mode(self, enabled);
    }

    fn set_ptt_active(&self, active: bool) {
        PhoneMicReceiver::set_ptt_active(self, active);
    }

    fn set_pickup_mode(&self, mode: audioshare_host_engine::virtual_mic::MicPickupMode) {
        PhoneMicReceiver::set_pickup_mode(self, mode);
    }

    fn set_gate_threshold_db(&self, db: i8) {
        PhoneMicReceiver::set_gate_threshold_db(self, db);
    }

    fn set_input_gain_db(&self, db: i8) {
        PhoneMicReceiver::set_input_gain_db(self, db);
    }

    fn set_session_key(&self, key: Option<SessionKey>) {
        PhoneMicReceiver::set_session_key(self, key);
    }
}

impl AudioShareApp {
    /// Returns the effective trimmed phone-mic PIN (`None` when encryption is
    /// disabled or the PIN is blank/whitespace).
    pub(crate) fn effective_phone_mic_pin(&self) -> Option<String> {
        if self.enable_pin_encryption {
            let trimmed = self.pairing_pin.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    /// Computes the current effective phone-mic `SessionKey` matching
    /// `apply_pin_now()` (trimming whitespace and treating blank PINs as
    /// unencrypted).
    pub(crate) fn current_phone_mic_session_key(&self) -> Option<SessionKey> {
        self.effective_phone_mic_pin().map(|p| {
            let mut derived = SessionKey::from_pin(&p);
            // Fresh nonce salt so a live re-apply never reuses a keystream.
            derived.rotate_session_salt();
            derived
        })
    }

    /// Re-applies the latest UI DSP controls (and optionally the PIN/session
    /// key when it changed while a background start/restart was in flight).
    pub(crate) fn sync_phone_mic_runtime_state_if_needed(
        &self,
        rx: &impl PhoneMicRuntimeTarget,
        skip_session_key: bool,
    ) {
        rx.set_rnnoise_enabled(self.phone_rx_rnnoise);
        rx.set_speaker_bleed_ducking(self.phone_rx_speaker_bleed_ducking);
        rx.set_ptt_mode(self.phone_rx_ptt_mode);
        rx.set_ptt_active(self.phone_rx_ptt_active);
        rx.set_pickup_mode(self.phone_rx_pickup_mode);
        rx.set_gate_threshold_db(self.phone_rx_gate_threshold_db);
        rx.set_input_gain_db(self.phone_rx_input_gain_db);
        if !skip_session_key {
            rx.set_session_key(self.current_phone_mic_session_key());
        }
    }

    /// Re-applies the latest UI DSP and PIN/session-key state unconditionally
    /// to a `PhoneMicReceiver` returned from a background worker.
    #[cfg(test)]
    pub(crate) fn sync_phone_mic_runtime_state(&self, rx: &impl PhoneMicRuntimeTarget) {
        self.sync_phone_mic_runtime_state_if_needed(rx, false);
    }

    pub(crate) fn dispatch_phone_mic_start(
        &mut self,
        requested_mode: PhoneRxRoutingMode,
        fallback_mode: PhoneRxRoutingMode,
        prev_receiver: Option<PhoneMicReceiver>,
        ctx: &egui::Context,
    ) {
        if self.phone_mic_task_in_flight {
            // Put back any caller-taken receiver so we never drop it silently.
            if let Some(rx) = prev_receiver {
                self.phone_mic_receiver = Some(rx);
            }
            return;
        }
        if self.pin_dirty {
            self.apply_pin_now();
        }
        self.phone_mic_task_in_flight = true;
        self.phone_rx_mode = requested_mode;
        let is_restart = prev_receiver.is_some();
        self.phone_rx_status = if is_restart {
            "Switching Phone Receiver mode…".into()
        } else {
            "Starting Phone Receiver (UDP/USB 65532)…".into()
        };
        let phone_pin = self.effective_phone_mic_pin();
        self.phone_mic_started_pin = Some(phone_pin.clone());
        let rnnoise = self.phone_rx_rnnoise;
        let speaker_bleed_ducking = self.phone_rx_speaker_bleed_ducking;
        let ptt_mode = self.phone_rx_ptt_mode;
        let pickup_mode = self.phone_rx_pickup_mode;
        let gate_threshold_db = self.phone_rx_gate_threshold_db;
        let input_gain_db = self.phone_rx_input_gain_db;
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        let shutdown = Arc::clone(&self.shutdown_requested);
        if let Some(prev) = self.phone_mic_task_handle.take() {
            if prev.is_finished() {
                let _ = prev.join();
            }
        }
        self.phone_mic_task_handle = Some(std::thread::spawn(move || {
            #[cfg(target_os = "windows")]
            if requested_mode == PhoneRxRoutingMode::VirtualMicForCalls {
                if let Some(existing) = prev_receiver {
                    if audioshare_host_engine::find_vbcable_output_device_name().is_none() {
                        let msg =
                            "VB-Cable not found — kept 'Play on PC Speakers' active.".to_string();
                        if shutdown.load(Ordering::Acquire) {
                            let mut existing = existing;
                            existing.stop();
                            return;
                        }
                        if let Err(mpsc::SendError(BgTaskResult::PhoneMicRestartAborted {
                            mut receiver,
                            ..
                        })) = tx.send(BgTaskResult::PhoneMicRestartAborted {
                            fallback_mode,
                            receiver: existing,
                            msg,
                        }) {
                            receiver.stop();
                        }
                        ctx_clone.request_repaint();
                        return;
                    }
                    let mut existing = existing;
                    existing.stop();
                }
            } else if let Some(mut existing) = prev_receiver {
                existing.stop();
            }

            #[cfg(not(target_os = "windows"))]
            if let Some(mut existing) = prev_receiver {
                existing.stop();
            }

            if shutdown.load(Ordering::Acquire) {
                return;
            }
            let result = PhoneMicReceiver::start_with_mode_and_pin(
                PHONE_MIC_PORT,
                requested_mode,
                phone_pin.as_deref(),
            );
            if let Ok(ref rx) = result {
                // Apply RNNoise and PTT gate immediately on the worker thread
                // before sending `rx` to the UI thread so audio cannot leak
                // un-gated or unfiltered during the inter-frame handoff window.
                rx.set_rnnoise_enabled(rnnoise);
                rx.set_speaker_bleed_ducking(speaker_bleed_ducking);
                rx.set_ptt_mode(ptt_mode);
                rx.set_pickup_mode(pickup_mode);
                rx.set_gate_threshold_db(gate_threshold_db);
                rx.set_input_gain_db(input_gain_db);
            }
            if shutdown.load(Ordering::Acquire) {
                if let Ok(mut rx) = result {
                    rx.stop();
                }
                return;
            }
            if let Err(mpsc::SendError(BgTaskResult::PhoneMicStart {
                result: Ok(mut rx), ..
            })) = tx.send(BgTaskResult::PhoneMicStart {
                requested_mode,
                fallback_mode,
                result,
            }) {
                rx.stop();
            }
            ctx_clone.request_repaint();
        }));
    }

    pub(crate) fn dispatch_phone_mic_stop(&mut self, ctx: &egui::Context) {
        if self.phone_mic_task_in_flight {
            return;
        }
        let Some(mut rx) = self.phone_mic_receiver.take() else {
            return;
        };
        self.phone_mic_task_in_flight = true;
        self.phone_mic_started_pin = None;
        self.measured_sonar_ms = None;
        self.measured_sonar_at = None;
        self.phone_rx_status = "Stopping Phone Receiver…".into();
        let tx = self.bg_task_tx.clone();
        let ctx_clone = ctx.clone();
        if let Some(prev) = self.phone_mic_task_handle.take() {
            if prev.is_finished() {
                let _ = prev.join();
            }
        }
        self.phone_mic_task_handle = Some(std::thread::spawn(move || {
            rx.stop();
            let _ = tx.send(BgTaskResult::PhoneMicStop);
            ctx_clone.request_repaint();
        }));
    }

    /// Apply a single completed background task result to app state. Returns
    /// `true` when an `AudioApps` refresh detected that the isolated app exited
    /// and the caller should dispatch a non-blocking restore.
    pub(crate) fn apply_bg_task_result(&mut self, result: BgTaskResult) -> bool {
        match result {
            BgTaskResult::Firewall { msg, firewall_ok } => {
                self.firewall_task_in_flight = false;
                #[cfg(target_os = "windows")]
                {
                    if firewall_ok {
                        self.firewall_banner_dismissed = false;
                    }
                    self.windows_firewall_ok = firewall_ok;
                }
                #[cfg(not(target_os = "windows"))]
                let _ = firewall_ok;
                self.show_toast(msg);
                false
            }
            BgTaskResult::FirewallProbe { firewall_ok } => {
                self.firewall_probe_in_flight = false;
                #[cfg(target_os = "windows")]
                {
                    if firewall_ok {
                        self.firewall_banner_dismissed = false;
                    }
                    self.windows_firewall_ok = firewall_ok;
                }
                #[cfg(not(target_os = "windows"))]
                let _ = firewall_ok;
                false
            }
            BgTaskResult::HotspotStart { result } => {
                self.hotspot_task_in_flight = false;
                if self.shutdown_requested.load(Ordering::Acquire) || self.update_blocks_new_starts()
                {
                    if result.is_ok() {
                        std::thread::spawn(|| {
                            DirectHotspotController::stop_direct_hotspot();
                        });
                    }
                    self.direct_hotspot_active = false;
                    return false;
                }
                match result {
                    Ok(msg) => {
                        self.direct_hotspot_active = true;
                        self.refresh_interfaces_preserving_qr();
                        self.hotspot_status = msg.clone();
                        self.show_toast(msg);
                    }
                    Err(e) => {
                        self.hotspot_status = format!("Hotspot notice: {}", e);
                        self.show_toast(format!("Hotspot notice: {}", e));
                    }
                }
                false
            }
            BgTaskResult::HotspotStop => {
                self.hotspot_task_in_flight = false;
                self.direct_hotspot_active = false;
                self.refresh_interfaces_preserving_qr();
                self.hotspot_status = "Router LAN Mode".into();
                self.show_toast("1-Hop Direct Hotspot stopped");
                false
            }
            BgTaskResult::AudioApps { apps } => {
                self.audio_apps_task_in_flight = false;
                let prev_selected = self
                    .selected_app_idx
                    .and_then(|idx| self.audio_apps.get(idx).map(|a| (a.id, a.pid)));
                self.audio_apps = apps;
                self.selected_app_idx = prev_selected.and_then(|(id, pid)| {
                    self.audio_apps.iter().position(|a| a.id == id).or_else(|| {
                        if pid != 0 {
                            self.audio_apps.iter().position(|a| a.pid == pid)
                        } else {
                            None
                        }
                    })
                });
                prev_selected.is_some() && self.selected_app_idx.is_none()
            }
            BgTaskResult::AppRoute {
                session_gen,
                app_id,
                app_pid,
                result,
            } => {
                self.app_route_task_in_flight = false;
                if self.pending_restore_all_apps {
                    // User requested a full restore while this route was in
                    // flight: keep `selected_app_idx` cleared and drain now.
                    self.selected_app_idx = None;
                    return true;
                }
                if session_gen != self.app_route_session_gen {
                    // Stale completion from a prior host session: never select
                    // the app on a stopped/restarted host, and restore if it
                    // succeeded so the app is not stranded on an orphaned sink.
                    self.selected_app_idx = None;
                    return result.is_ok();
                }
                match result {
                    Ok(msg) => {
                        self.selected_app_idx = self
                            .audio_apps
                            .iter()
                            .position(|a| a.id == app_id)
                            .or_else(|| {
                                if app_pid != 0 {
                                    self.audio_apps.iter().position(|a| a.pid == app_pid)
                                } else {
                                    None
                                }
                            });
                        self.app_route_status = msg;
                    }
                    Err(err) => {
                        self.app_route_status = err;
                    }
                }
                false
            }
            BgTaskResult::AppRestore { msg } => {
                self.app_route_task_in_flight = false;
                self.app_route_status = msg;
                self.pending_restore_all_apps
            }
            BgTaskResult::PhoneMicStart {
                requested_mode,
                fallback_mode,
                result,
            } => {
                self.phone_mic_task_in_flight = false;
                let dispatched_pin = self.phone_mic_started_pin.take();
                if self.shutdown_requested.load(Ordering::Acquire) || self.update_blocks_new_starts()
                {
                    if let Ok(mut rx) = result {
                        rx.stop();
                    }
                    return false;
                }
                match result {
                    Ok(rx) => {
                        let pin_unchanged = dispatched_pin
                            .as_ref()
                            .is_some_and(|p| p == &self.effective_phone_mic_pin());
                        self.sync_phone_mic_runtime_state_if_needed(&rx, pin_unchanged);
                        self.phone_rx_mode = requested_mode;
                        self.phone_rx_status = format_phone_mic_listening_status(
                            requested_mode,
                            &rx.output_device_name,
                        );
                        self.phone_rx_last_remote_cfg_gen = 0;
                        if let Some(mut old) = self.phone_mic_receiver.replace(rx) {
                            old.stop();
                        }
                        self.save_persistent_config();
                    }
                    Err(e) => {
                        self.phone_rx_mode = fallback_mode;
                        self.phone_rx_status = format!("Error: {}", e);
                        self.show_toast(format!("Phone receiver could not start: {}", e));
                    }
                }
                false
            }
            BgTaskResult::PhoneMicStop => {
                self.phone_mic_task_in_flight = false;
                self.phone_mic_started_pin = None;
                self.phone_rx_ptt_active = false;
                self.phone_rx_last_remote_cfg_gen = 0;
                self.phone_ppm.reset();
                self.phone_rx_status = "Phone receiver stopped.".into();
                false
            }
            BgTaskResult::PhoneMicRestartAborted {
                fallback_mode,
                mut receiver,
                msg,
            } => {
                self.phone_mic_task_in_flight = false;
                let dispatched_pin = self.phone_mic_started_pin.take();
                if self.shutdown_requested.load(Ordering::Acquire) || self.update_blocks_new_starts()
                {
                    receiver.stop();
                    return false;
                }
                let pin_unchanged = dispatched_pin
                    .as_ref()
                    .is_some_and(|p| p == &self.effective_phone_mic_pin());
                self.sync_phone_mic_runtime_state_if_needed(&receiver, pin_unchanged);
                self.phone_rx_mode = fallback_mode;
                self.phone_rx_status = format!("Error: {}", msg);
                self.show_toast(msg);
                self.phone_rx_last_remote_cfg_gen = 0;
                if let Some(mut old) = self.phone_mic_receiver.replace(receiver) {
                    old.stop();
                }
                false
            }
            BgTaskResult::SnapshotExport { result } => {
                self.snapshot_export_in_flight = false;
                let msg = format_snapshot_export_status(&result);
                if self.client_engine.is_some() {
                    self.client_status_msg = msg.clone();
                }
                self.show_toast(msg);
                false
            }
            BgTaskResult::VbCableScan { detected_device } => {
                self.vbcable_scan_in_flight = false;
                let changed = self.vbcable_detected_device != detected_device;
                self.vbcable_detected_device = detected_device;
                if self.vbcable_detected_device.is_none() {
                    self.selected_vbcable_output = None;
                } else if self.enable_virtual_speaker && changed {
                    self.selected_vbcable_output = self.vbcable_detected_device.clone();
                }
                false
            }
            BgTaskResult::UpdateCheckDone {
                result,
                checked_at_epoch_secs,
            } => {
                self.update_check_in_flight = false;
                match result {
                    Ok(UpdateCheckOutcome::UpToDate { checked_version }) => {
                        self.last_update_check_epoch_secs = checked_at_epoch_secs;
                        self.save_persistent_config();
                        self.update_status = UpdateUiStatus::UpToDate { checked_version };
                    }
                    Ok(UpdateCheckOutcome::Available(offer)) => {
                        self.last_update_check_epoch_secs = checked_at_epoch_secs;
                        self.save_persistent_config();
                        let ver = offer.version.clone();
                        self.update_status = UpdateUiStatus::Available(offer);
                        self.show_toast(format!("Update available: v{ver}"));
                    }
                    Err(err) => {
                        self.update_status = UpdateUiStatus::Error(err);
                    }
                }
                false
            }
            BgTaskResult::UpdateInstallDone { result } => {
                self.update_install_in_flight = false;
                match result {
                    Ok((msg, relaunch_target)) => {
                        self.force_quit = true;
                        // Tear down audio engines, UDP sockets, tray, and null-sink
                        // BEFORE spawning the updated binary so ports/devices are free.
                        self.shutdown_resources();
                        if let Err(err) = crate::updater::spawn_detached_relaunch(&relaunch_target) {
                            // Keep resources shut down (preserving e9ed9ae's anti-zombie
                            // invariant) while switching to InstalledManualRestartRequired
                            // so the window does NOT auto-close before the user reads the
                            // manual-restart instructions. All start actions stay blocked.
                            eprintln!(
                                "Update installed at {:?}, but auto-relaunch failed: {err}",
                                relaunch_target
                            );
                            self.update_status =
                                UpdateUiStatus::InstalledManualRestartRequired(err.clone());
                            self.show_toast(format!(
                                "Update installed; auto-relaunch failed ({err}). Please restart AudioShare Ultra."
                            ));
                        } else {
                            self.update_status = UpdateUiStatus::InstalledPendingExit;
                            self.show_toast(msg);
                        }
                    }
                    Err(err) => {
                        self.update_status = UpdateUiStatus::Error(err.clone());
                        self.show_toast(err);
                    }
                }
                false
            }
        }
    }

    /// Drain all worker results delivered since the previous frame and apply
    /// them without blocking the UI thread.
    pub(crate) fn drain_bg_tasks(&mut self, ctx: &egui::Context) {
        let mut needs_app_restore = false;
        while let Ok(result) = self.bg_task_rx.try_recv() {
            if self.apply_bg_task_result(result) {
                needs_app_restore = true;
            }
            // A result may have arrived while the idle Host tab had no
            // repaint scheduled; make sure the banner gets drawn.
            ctx.request_repaint();
        }
        if matches!(self.update_status, UpdateUiStatus::InstalledPendingExit) {
            self.force_quit = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if needs_app_restore || (self.pending_restore_all_apps && !self.app_route_task_in_flight) {
            let deferred = self.pending_restore_deferred_module.take();
            self.dispatch_restore_all_apps_then_unload(Some(ctx), deferred);
        }
    }

    /// Consume pending per-app restore flags and any detached Linux virtual-speaker
    /// module ID so `shutdown_resources()` restores apps first and then unloads the
    /// detached null-sink module without leaking it.
    pub(crate) fn take_shutdown_app_restore_plan(&mut self) -> (bool, Option<String>) {
        let deferred_module = self.pending_restore_deferred_module.take().or_else(|| {
            self.in_flight_restore_deferred_module
                .lock()
                .ok()
                .and_then(|mut g| g.take())
        });
        let restore_apps = self.selected_app_idx.is_some()
            || self.app_route_task_in_flight
            || self.pending_restore_all_apps
            || deferred_module.is_some();
        self.app_route_task_in_flight = false;
        self.pending_restore_all_apps = false;
        (restore_apps, deferred_module)
    }

    /// Idempotent resource teardown shared by `eframe::App::on_exit` and
    /// `Drop` so no engine threads, OS guards, or busy flags are left behind.
    pub(crate) fn shutdown_resources(&mut self) {
        if self.shutdown_requested.swap(true, Ordering::AcqRel) {
            return;
        }
        self.flush_hotspot_config_if_dirty();
        let stop_hotspot = self.direct_hotspot_active || self.hotspot_task_in_flight;
        let (restore_apps, deferred_module) = self.take_shutdown_app_restore_plan();
        self.firewall_task_in_flight = false;
        self.firewall_probe_in_flight = false;
        self.hotspot_task_in_flight = false;
        self.audio_apps_task_in_flight = false;
        self.phone_mic_task_in_flight = false;
        self.snapshot_export_in_flight = false;
        self.vbcable_scan_in_flight = false;
        self.update_check_in_flight = false;
        self.update_install_in_flight = false;
        if let Some(handle) = self.update_check_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.update_install_handle.take() {
            let _ = handle.join();
        }
        self.tray.shutdown();

        self.reset_cinema_lipsync_output();
        if let Some(mut bridge) = self.vlc_bridge.take() {
            bridge.shutdown_blocking();
        }
        self.lipsync_server = None;
        if self.lipsync_tracker.needs_shutdown_reset() {
            // Synchronous reset: a detached thread would be killed by process
            // exit and leave the system speaker with a stale +Nms offset, even
            // if an async 0 ms reset was already dispatched on stop/disconnect.
            reset_video_lipsync_offset_blocking();
            self.lipsync_tracker = LipsyncSessionTracker::new();
        }
        if stop_hotspot {
            DirectHotspotController::stop_direct_hotspot();
            self.direct_hotspot_active = false;
        }
        if let Some(mut host) = self.host_engine.take() {
            host.stop();
        }
        if let Some(handle) = self.app_route_task_handle.take() {
            let _ = handle.join();
        }
        if restore_apps {
            let _ = restore_all_apps_to_default_sink();
            self.selected_app_idx = None;
        }
        if deferred_module.is_some() {
            VirtualSpeakerAndRadioGuard::unload_detached_virtual_speaker_module(deferred_module);
        }
        self.disconnect_client();
        if let Some(mut mic) = self.phone_mic_receiver.take() {
            mic.stop();
        }
        if let Some(handle) = self.phone_mic_task_handle.take() {
            let _ = handle.join();
        }
        // Clean up any PhoneMicReceiver that finished starting right before shutdown.
        while let Ok(res) = self.bg_task_rx.try_recv() {
            match res {
                BgTaskResult::PhoneMicStart {
                    result: Ok(mut rx), ..
                } => rx.stop(),
                BgTaskResult::PhoneMicRestartAborted { mut receiver, .. } => receiver.stop(),
                _ => {}
            }
        }
        self.beacon = None;
        self.adb_watcher = None;
        self.os_guard = None;
        self.radio_guard = None;
    }
}
