//! Windows VB-Cable onboarding helper and playback device classifier.
//!
//! Ranks detected VB-Cable endpoints using
//! [`audioshare_host_engine::vbcable_output_match_priority`] so the desktop UI
//! can surface a compact status pill, a 1-click "Select VB-Cable Output"
//! button when installed-but-unselected, or a 3-step setup guide with download
//! link and re-scan action when VB-Cable is not detected.

use audioshare_host_engine::vbcable_output_match_priority;

/// Official VB-Audio Virtual Cable download page.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) const VBCABLE_DOWNLOAD_URL: &str = "https://vb-audio.com/Cable/";

/// High-level onboarding state for Windows VB-Cable virtual speaker routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VbCableOnboardingState {
    /// A VB-Cable endpoint is installed and currently selected for routing.
    InstalledAndSelected,
    /// At least one VB-Cable endpoint is installed, but not currently selected.
    /// `device_name` is the highest-priority matched VB-Cable endpoint.
    InstalledNotSelected { device_name: String },
    /// No VB-Cable / VB-Audio virtual output device was detected.
    NotDetected,
}

/// Complete classification snapshot for the VB-Cable onboarding UI card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VbCableStatus {
    pub(crate) state: VbCableOnboardingState,
    /// Highest-priority matched VB-Cable device name (or currently selected
    /// VB-Cable device when `InstalledAndSelected`).
    pub(crate) matched_device: Option<String>,
    /// Total number of VB-Cable / VB-Audio virtual endpoints detected.
    pub(crate) vbcable_device_count: usize,
}

impl VbCableStatus {
    /// Compact label for the status pill in the Audio Routing section.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub(crate) fn status_pill_label(&self) -> String {
        match &self.state {
            VbCableOnboardingState::InstalledAndSelected => match &self.matched_device {
                Some(name) => format!("VB-Cable Ready · {name}"),
                None => "VB-Cable Ready".to_string(),
            },
            VbCableOnboardingState::InstalledNotSelected { device_name } => {
                format!("VB-Cable Found (Not Selected) · {device_name}")
            }
            VbCableOnboardingState::NotDetected => "VB-Cable Not Detected".to_string(),
        }
    }

    /// Clear 3-step installation checklist shown when VB-Cable is not detected.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    pub(crate) const fn onboarding_steps() -> [&'static str; 3] {
        [
            "1. Download and extract the VB-Cable driver pack from vb-audio.com/Cable/.",
            "2. Right-click VBCABLE_Setup_x64.exe -> Run as Administrator -> Install Driver (reboot if prompted).",
            "3. Click 'Re-scan Audio Devices' below, then click 'Select VB-Cable Output'.",
        ]
    }
}

/// Classify a list of output device names against the currently selected output
/// device, ranking multiple VB-Cable candidates via
/// [`vbcable_output_match_priority`] (lower priority number wins).
pub(crate) fn classify_vbcable_devices<S: AsRef<str>>(
    devices: &[S],
    selected_output: Option<&str>,
) -> VbCableStatus {
    let mut best: Option<(u8, String)> = None;
    let mut count = 0usize;

    for dev in devices {
        let name = dev.as_ref();
        if let Some(prio) = vbcable_output_match_priority(name) {
            count += 1;
            if best.as_ref().map(|(bp, _)| prio < *bp).unwrap_or(true) {
                best = Some((prio, name.to_string()));
            }
        }
    }

    let Some((_, best_name)) = best else {
        return VbCableStatus {
            state: VbCableOnboardingState::NotDetected,
            matched_device: None,
            vbcable_device_count: 0,
        };
    };

    if let Some(sel) = selected_output {
        if vbcable_output_match_priority(sel).is_some() {
            if let Some(exact) = devices
                .iter()
                .map(AsRef::as_ref)
                .find(|d| d.eq_ignore_ascii_case(sel))
            {
                return VbCableStatus {
                    state: VbCableOnboardingState::InstalledAndSelected,
                    matched_device: Some(exact.to_string()),
                    vbcable_device_count: count,
                };
            }
        }
    }

    VbCableStatus {
        state: VbCableOnboardingState::InstalledNotSelected {
            device_name: best_name.clone(),
        },
        matched_device: Some(best_name),
        vbcable_device_count: count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_vbcable_not_detected() {
        let devices = [
            "Speakers (Realtek(R) Audio)",
            "LG ULTRAGEAR (NVIDIA High Definition Audio)",
            "Headphones (Sony WH-1000XM5)",
        ];
        let status = classify_vbcable_devices(&devices, Some("Speakers (Realtek(R) Audio)"));
        assert_eq!(status.state, VbCableOnboardingState::NotDetected);
        assert_eq!(status.matched_device, None);
        assert_eq!(status.vbcable_device_count, 0);
        assert_eq!(status.status_pill_label(), "VB-Cable Not Detected");
        assert_eq!(VbCableStatus::onboarding_steps().len(), 3);
        assert_eq!(VBCABLE_DOWNLOAD_URL, "https://vb-audio.com/Cable/");

        // Even if selected_output mentions a stale VB-Cable name, absent from
        // current device list must still classify as NotDetected.
        let stale = classify_vbcable_devices(
            &devices,
            Some("CABLE Input (VB-Audio Virtual Cable)"),
        );
        assert_eq!(stale.state, VbCableOnboardingState::NotDetected);
    }

    #[test]
    fn test_classify_vbcable_installed_not_selected_ranks_by_priority() {
        // Put lower-priority endpoints BEFORE the preferred 2-ch CABLE Input
        // to ensure ranking uses `vbcable_output_match_priority`, not list order.
        let devices = [
            "Speakers (Realtek(R) Audio)",
            "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)",
            "CABLE In 16 Ch (VB-Audio Virtual Cable)",
            "Speakers (VB-Audio Virtual Cable)",
            "CABLE Input (VB-Audio Virtual Cable)",
        ];
        let status = classify_vbcable_devices(&devices, Some("Speakers (Realtek(R) Audio)"));
        assert_eq!(
            status.state,
            VbCableOnboardingState::InstalledNotSelected {
                device_name: "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            }
        );
        assert_eq!(
            status.matched_device.as_deref(),
            Some("CABLE Input (VB-Audio Virtual Cable)")
        );
        assert_eq!(status.vbcable_device_count, 4);
        assert!(status
            .status_pill_label()
            .contains("CABLE Input (VB-Audio Virtual Cable)"));

        // When standard CABLE Input is absent, 2-ch renamed Speakers (VB-Audio Virtual Cable)
        // (priority 1) must still beat 16-ch CABLE In 16 Ch (priority 2).
        let win11_devices = [
            "CABLE In 16 Ch (VB-Audio Virtual Cable)",
            "Speakers (VB-Audio Virtual Cable)",
        ];
        let win11_status = classify_vbcable_devices(&win11_devices, None);
        assert_eq!(
            win11_status.state,
            VbCableOnboardingState::InstalledNotSelected {
                device_name: "Speakers (VB-Audio Virtual Cable)".to_string(),
            }
        );
        assert_eq!(win11_status.vbcable_device_count, 2);
    }

    #[test]
    fn test_classify_vbcable_installed_and_selected() {
        let devices = vec![
            "Speakers (Realtek(R) Audio)".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "CABLE In 16 Ch (VB-Audio Virtual Cable)".to_string(),
        ];
        let status = classify_vbcable_devices(
            &devices,
            Some("cable input (vb-audio virtual cable)"),
        );
        assert_eq!(status.state, VbCableOnboardingState::InstalledAndSelected);
        assert_eq!(
            status.matched_device.as_deref(),
            Some("CABLE Input (VB-Audio Virtual Cable)")
        );
        assert_eq!(status.vbcable_device_count, 2);
        assert!(status.status_pill_label().starts_with("VB-Cable Ready"));
    }
}
