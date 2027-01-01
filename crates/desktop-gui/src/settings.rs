//! Persistent desktop configuration path resolution, atomic serialization,
//! and key-value parser/migration for `AudioShareApp`.

use audioshare_host_engine::virtual_mic::PhoneRxRoutingMode;
use audioshare_host_engine::{MANUAL_LIPSYNC_TRIM_MAX_MS, MANUAL_LIPSYNC_TRIM_MIN_MS};
use audioshare_protocol::lpc_lossless::QualityProfile;
use audioshare_protocol::sync_and_eq::ChannelRole;
use audioshare_protocol::wire::StreamPreset;

use super::AudioShareApp;

impl AudioShareApp {
    pub(crate) fn config_file_path() -> std::path::PathBuf {
        #[cfg(target_os = "windows")]
        if let Ok(appdata) = std::env::var("APPDATA") {
            let p = std::path::Path::new(&appdata);
            if p.is_dir() {
                return p.join("audioshare-ultra.conf");
            }
        }
        if let Ok(cfg_dir) = std::env::var("XDG_CONFIG_HOME") {
            let p = std::path::PathBuf::from(cfg_dir);
            if p.is_dir() {
                return p.join("audioshare-ultra.conf");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let config_dir = std::path::Path::new(&home).join(".config");
            if config_dir.is_dir() {
                return config_dir.join("audioshare-ultra.conf");
            }
            return std::path::Path::new(&home).join(".audioshare-ultra.conf");
        }
        if let Ok(appdata) = std::env::var("APPDATA") {
            return std::path::Path::new(&appdata).join("audioshare-ultra.conf");
        }
        std::path::PathBuf::from(".audioshare-ultra.conf")
    }

    pub(crate) fn format_persistent_config(&self) -> String {
        // Strip CR/LF from free-text fields so a pasted newline cannot inject
        // additional config keys when the file is read back.
        let clean = |s: &str| s.replace(['\r', '\n'], "");
        let ssid = clean(&self.hotspot_ssid);
        let pass = clean(&self.hotspot_pass);
        let pin = clean(&self.pairing_pin);
        let manual_ip = clean(&self.manual_server_ip);
        format!(
            "dark_mode={}\n\
             minimize_on_close={}\n\
             autostart_stream_on_launch={}\n\
             os_boot_autostart={}\n\
             hotspot_ssid={}\n\
             hotspot_pass={}\n\
             quality_profile={}\n\
             prefer_opus={}\n\
             target_bitrate_kbps={}\n\
             usb_low_latency_pacing={}\n\
             enable_smart_dtx={}\n\
             enable_virtual_speaker={}\n\
             auto_bt_video_lipsync={}\n\
             enable_group_sync={}\n\
             group_sync_trim_ms={}\n\
             host_master_volume={}\n\
             enable_pin_encryption={}\n\
             pairing_pin={}\n\
             manual_server_ip={}\n\
             preamp_gain_db={}\n\
             eq_bass_db={}\n\
             eq_presence_db={}\n\
             eq_treble_db={}\n\
             channel_role={}\n\
             binaural_crossfeed={}\n\
             night_mode_drc={}\n\
             gaming_hard_lock={}\n\
             phone_rx_mode={}\n\
             stream_preset={}\n\
             manual_lipsync_trim_ms={}\n\
             enable_volume_mirror={}\n\
             phone_rx_rnnoise={}\n\
             phone_rx_speaker_bleed_ducking={}\n\
             phone_rx_ptt_mode={}\n\
             phone_rx_pickup_mode={}\n\
             phone_rx_gate_threshold_db={}\n\
             phone_rx_input_gain_db={}\n\
             auto_check_updates={}\n\
             last_update_check_epoch_secs={}\n\
             enable_media_lipsync_server={}\n\
             cinematic_mode={}\n\
             vlc_auto_sync={}\n\
             vlc_http_password={}\n",
            self.dark_mode,
            self.minimize_on_close,
            self.autostart_stream_on_launch,
            self.os_boot_autostart,
            ssid,
            pass,
            self.quality_profile as u8,
            self.prefer_opus,
            self.target_bitrate_kbps,
            self.usb_low_latency_pacing,
            self.enable_smart_dtx,
            self.enable_virtual_speaker,
            self.auto_bt_video_lipsync,
            self.enable_group_sync,
            self.group_sync_trim_ms,
            self.host_master_volume,
            self.enable_pin_encryption,
            pin,
            manual_ip,
            self.preamp_gain_db,
            self.eq_bass_db,
            self.eq_presence_db,
            self.eq_treble_db,
            self.channel_role as u8,
            self.binaural_crossfeed,
            self.night_mode_drc,
            self.gaming_hard_lock,
            self.phone_rx_mode as u8,
            self.stream_preset.as_u8(),
            self.manual_lipsync_trim_ms,
            self.enable_volume_mirror,
            self.phone_rx_rnnoise,
            self.phone_rx_speaker_bleed_ducking,
            self.phone_rx_ptt_mode,
            self.phone_rx_pickup_mode.as_u8(),
            self.phone_rx_gate_threshold_db,
            self.phone_rx_input_gain_db,
            self.auto_check_updates,
            self.last_update_check_epoch_secs,
            self.enable_media_lipsync_server,
            self.cinematic_mode,
            self.vlc_auto_sync,
            self.vlc_http_password.replace(['\r', '\n'], ""),
        )
    }

    pub(crate) fn save_persistent_config(&self) {
        #[cfg(test)]
        self.config_save_count
            .set(self.config_save_count.get().saturating_add(1));
        let content = self.format_persistent_config();
        // Write to a unique temp file then sync + rename so concurrent saves or
        // crashes cannot truncate/corrupt the live config, keeping secrets owner-only on Unix.
        let path = Self::config_file_path();
        static TMP_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = TMP_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("conf.{}.{}.tmp", std::process::id(), nonce));
        let write_result: std::io::Result<()> = (|| {
            use std::io::Write;
            #[cfg(unix)]
            let mut f = {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp)?;
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                file
            };
            #[cfg(not(unix))]
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("Failed to save config to {:?}: {}", path, err);
        }
    }

    pub(crate) fn load_persistent_config(&mut self) {
        if let Ok(text) = std::fs::read_to_string(Self::config_file_path()) {
            self.parse_config_string(&text);
        }
    }

    pub(crate) fn parse_config_string(&mut self, text: &str) {
        let mut saw_pairing_pin = false;
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "dark_mode" => self.dark_mode = v.trim() != "false",
                    "minimize_on_close" => self.minimize_on_close = v.trim() != "false",
                    "autostart_stream_on_launch" => {
                        self.autostart_stream_on_launch = v.trim() == "true"
                    }
                    "os_boot_autostart" => self.os_boot_autostart = v.trim() == "true",
                    "hotspot_ssid" => self.hotspot_ssid = v.replace(['\r', '\n'], ""),
                    "hotspot_pass" => self.hotspot_pass = v.replace(['\r', '\n'], ""),
                    "quality_profile" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            self.quality_profile = QualityProfile::from_u8(n);
                        }
                    }
                    // Pure-Rust VBR is no longer user-selectable: migrate any
                    // legacy opt-out in the config to Opus RLD on load.
                    "prefer_opus" => self.prefer_opus = true,
                    "target_bitrate_kbps" => {
                        if let Ok(n) = v.trim().parse::<u16>() {
                            self.target_bitrate_kbps = n.clamp(96, 510);
                        }
                    }
                    "usb_low_latency_pacing" => self.usb_low_latency_pacing = v.trim() == "true",
                    "enable_smart_dtx" => self.enable_smart_dtx = v.trim() == "true",
                    "enable_virtual_speaker" => self.enable_virtual_speaker = v.trim() == "true",
                    "auto_bt_video_lipsync" => self.auto_bt_video_lipsync = v.trim() == "true",
                    "enable_group_sync" => self.enable_group_sync = v.trim() == "true",
                    "group_sync_trim_ms" => {
                        if let Ok(n) = v.trim().parse::<u16>() {
                            self.group_sync_trim_ms = n.min(120);
                        }
                    }
                    "host_master_volume" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            self.host_master_volume = n.min(100);
                        }
                    }
                    "enable_pin_encryption" => self.enable_pin_encryption = v.trim() == "true",
                    "pairing_pin" => {
                        saw_pairing_pin = true;
                        self.pairing_pin = v.trim().to_string();
                    }
                    "manual_server_ip" => self.manual_server_ip = v.trim().to_string(),
                    "preamp_gain_db" => {
                        if let Ok(f) = v.trim().parse::<f32>() {
                            if f.is_finite() {
                                self.preamp_gain_db = f.clamp(-12.0, 24.0);
                            }
                        }
                    }
                    "eq_bass_db" => {
                        if let Ok(f) = v.trim().parse::<f32>() {
                            if f.is_finite() {
                                self.eq_bass_db = f.clamp(-12.0, 12.0);
                            }
                        }
                    }
                    "eq_presence_db" => {
                        if let Ok(f) = v.trim().parse::<f32>() {
                            if f.is_finite() {
                                self.eq_presence_db = f.clamp(-12.0, 12.0);
                            }
                        }
                    }
                    "eq_treble_db" => {
                        if let Ok(f) = v.trim().parse::<f32>() {
                            if f.is_finite() {
                                self.eq_treble_db = f.clamp(-12.0, 12.0);
                            }
                        }
                    }
                    "channel_role" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            self.channel_role = ChannelRole::from_u8(n);
                        }
                    }
                    "binaural_crossfeed" => self.binaural_crossfeed = v.trim() == "true",
                    "night_mode_drc" => self.night_mode_drc = v.trim() == "true",
                    // Transient modal flag: never restored from config on startup.
                    "latency_debug" => {}
                    "gaming_hard_lock" => self.gaming_hard_lock = v.trim() == "true",
                    "phone_rx_mode" => {
                        if v.trim() == "1" || v.trim().eq_ignore_ascii_case("speakers") {
                            self.phone_rx_mode = PhoneRxRoutingMode::PlayOnPcSpeakers;
                        } else {
                            self.phone_rx_mode = PhoneRxRoutingMode::VirtualMicForCalls;
                        }
                    }
                    "stream_preset" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            self.stream_preset = StreamPreset::from_u8(n);
                        }
                    }
                    "manual_lipsync_trim_ms" => {
                        if let Ok(n) = v.trim().parse::<i16>() {
                            self.manual_lipsync_trim_ms =
                                n.clamp(MANUAL_LIPSYNC_TRIM_MIN_MS, MANUAL_LIPSYNC_TRIM_MAX_MS);
                        }
                    }
                    "enable_volume_mirror" => self.enable_volume_mirror = v.trim() == "true",
                    "phone_rx_rnnoise" => self.phone_rx_rnnoise = v.trim() == "true",
                    "phone_rx_speaker_bleed_ducking" => {
                        self.phone_rx_speaker_bleed_ducking = v.trim() == "true"
                    }
                    "phone_rx_ptt_mode" => self.phone_rx_ptt_mode = v.trim() == "true",
                    "phone_rx_pickup_mode" => {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            self.phone_rx_pickup_mode =
                                audioshare_host_engine::virtual_mic::MicPickupMode::from_u8(n);
                        }
                    }
                    "phone_rx_gate_threshold_db" => {
                        if let Ok(n) = v.trim().parse::<i32>() {
                            self.phone_rx_gate_threshold_db = n.clamp(
                                audioshare_host_engine::virtual_mic::MIC_GATE_THRESHOLD_MIN_DB as i32,
                                audioshare_host_engine::virtual_mic::MIC_GATE_THRESHOLD_MAX_DB as i32,
                            ) as i8;
                        }
                    }
                    "phone_rx_input_gain_db" => {
                        if let Ok(n) = v.trim().parse::<i32>() {
                            self.phone_rx_input_gain_db = n.clamp(
                                audioshare_host_engine::virtual_mic::MIC_INPUT_GAIN_MIN_DB as i32,
                                audioshare_host_engine::virtual_mic::MIC_INPUT_GAIN_MAX_DB as i32,
                            ) as i8;
                        }
                    }
                    "auto_check_updates" => self.auto_check_updates = v.trim() == "true",
                    "last_update_check_epoch_secs" => {
                        if let Ok(n) = v.trim().parse::<u64>() {
                            self.last_update_check_epoch_secs = n;
                        }
                    }
                    "enable_media_lipsync_server" => {
                        self.enable_media_lipsync_server = v.trim() == "true";
                    }
                    "cinematic_mode" => {
                        self.cinematic_mode = v.trim() == "true";
                    }
                    "vlc_auto_sync" => {
                        self.vlc_auto_sync = v.trim() == "true";
                    }
                    "vlc_http_password" => {
                        self.vlc_http_password = v.trim().to_string();
                    }
                    _ => {}
                }
            }
        }
        if !self.enable_media_lipsync_server
            || self.gaming_hard_lock
            || self.stream_preset != StreamPreset::Balanced
        {
            self.cinematic_mode = false;
        }
        if !saw_pairing_pin {
            self.pairing_pin = Self::generate_initial_pairing_pin();
            self.enable_pin_encryption = false;
        } else if self.pairing_pin.trim().is_empty() {
            self.enable_pin_encryption = false;
        }
        self.hotspot_config_dirty = false;
    }
}
