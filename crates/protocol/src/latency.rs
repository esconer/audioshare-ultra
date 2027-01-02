//! Shared live latency breakdown for the desktop GUI, Android HUD, and CLI.
//!
//! The snapshot is assembled from lock-free atomics in the client engine. It
//! deliberately separates measured values (network jitter, target FIFO, AAudio
//! DAC queue) from configured/estimated values (sender packetization, desktop
//! output buffer, A2DP 145 ms). The total is an ingress-to-speaker estimate,
//! not a glass-to-glass measurement; use the acoustic sonar for that.

/// One 48 kHz subframe is 2.5 ms.
pub const SUBFRAME_MS: f32 = 2.5;

/// Desktop CPAL asks for a 240-frame (5 ms) callback buffer. If the device
/// rejects that period size the backend falls back to its default, so this is
/// the configured floor rather than a measured DAC queue.
pub const DESKTOP_OUTPUT_BUFFER_MS: f32 = 5.0;

/// Fixed A2DP/SCO/BLE downstream estimate used by the Android UI. It is only
/// reported when media is actually routed to Bluetooth.
pub const BLUETOOTH_A2DP_ESTIMATE_MS: u16 = 145;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClientLatencySnapshot {
    /// Sender bundling interval (`subframe_count * 2.5 ms`).
    pub packet_interval_ms: f32,
    /// RFC 3550 inter-arrival jitter estimate. This sizes the FIFO; it is not
    /// added to the total separately.
    pub network_jitter_ms: f32,
    /// Adaptive network cushion before group-sync alignment.
    pub adaptive_buffer_ms: f32,
    /// Final clamped FIFO target, including effective group-sync alignment.
    pub target_buffer_ms: f32,
    /// Live combined sequencer + output FIFO depth.
    pub buffered_audio_ms: f32,
    /// Effective group-sync addition after the 4..12 subframe FIFO clamp.
    pub group_sync_extra_ms: f32,
    /// Measured AAudio DAC/HAL queue (0 when unavailable or not yet polled).
    pub hardware_delay_ms: u16,
    /// Fixed A2DP estimate reported by Android when media is routed to BT.
    pub bluetooth_delay_ms: u16,
    /// Desktop configured output buffer; 0 on Android where the DAC queue is
    /// measured instead.
    pub output_buffer_ms: f32,
    /// Codec algorithmic lookahead. Opus Restricted Low Delay adds 2.5 ms;
    /// the lossless LPC and pure-Rust VBR paths are zero-lookahead.
    pub codec_lookahead_ms: f32,
    pub prebuffer_ready: bool,
    pub codec_mode: u8,
}

impl ClientLatencySnapshot {
    /// Downstream stage: the largest of the measured DAC queue, the fixed A2DP
    /// estimate, and the desktop output buffer.
    ///
    /// These overlap (the AAudio queue can include the Bluetooth HAL's own
    /// buffering), so taking the max matches the group-sync logic and avoids
    /// double-counting the A2DP estimate on top of the measured queue.
    pub fn downstream_stage_ms(&self) -> f32 {
        (self.hardware_delay_ms as f32)
            .max(self.bluetooth_delay_ms as f32)
            .max(self.output_buffer_ms)
    }

    /// Estimated time from a packet entering the client socket to the speaker.
    ///
    /// `packet_interval + target FIFO + downstream stage + codec lookahead`.
    /// The target FIFO already contains the effective group-sync addition, so
    /// it is not added again. Unknown one-way network transit and the acoustic
    /// air path are not included; the sonar is the only measurement that
    /// covers those.
    pub fn estimated_one_way_ms(&self) -> f32 {
        self.packet_interval_ms
            + self.target_buffer_ms
            + self.downstream_stage_ms()
            + self.codec_lookahead_ms
    }

    pub fn codec_name(&self) -> &'static str {
        codec_mode_name(self.codec_mode)
    }
}

pub fn codec_mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "Lossless LPC",
        1 => "Raw PCM16",
        2 => "VBR Compressed",
        3 => "DTX Silence",
        4 => "Opus RLD",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downstream_stage_uses_max_not_sum() {
        let snap = ClientLatencySnapshot {
            hardware_delay_ms: 20,
            bluetooth_delay_ms: BLUETOOTH_A2DP_ESTIMATE_MS,
            output_buffer_ms: DESKTOP_OUTPUT_BUFFER_MS,
            ..Default::default()
        };
        assert_eq!(snap.downstream_stage_ms(), 145.0);
    }

    #[test]
    fn estimate_adds_packetization_target_and_downstream() {
        let snap = ClientLatencySnapshot {
            packet_interval_ms: 5.0,
            target_buffer_ms: 15.0,
            hardware_delay_ms: 17,
            output_buffer_ms: DESKTOP_OUTPUT_BUFFER_MS,
            ..Default::default()
        };
        assert_eq!(snap.estimated_one_way_ms(), 37.0);
    }

    #[test]
    fn desktop_output_buffer_is_the_fallback_when_dac_is_unmeasured() {
        let snap = ClientLatencySnapshot {
            output_buffer_ms: DESKTOP_OUTPUT_BUFFER_MS,
            ..Default::default()
        };
        assert_eq!(snap.downstream_stage_ms(), DESKTOP_OUTPUT_BUFFER_MS);
    }

    #[test]
    fn group_sync_is_already_inside_target_buffer() {
        let snap = ClientLatencySnapshot {
            packet_interval_ms: 2.5,
            target_buffer_ms: 22.5,
            group_sync_extra_ms: 7.5,
            output_buffer_ms: DESKTOP_OUTPUT_BUFFER_MS,
            ..Default::default()
        };
        assert_eq!(snap.estimated_one_way_ms(), 30.0);
    }

    #[test]
    fn opus_lookahead_is_added_to_the_estimate() {
        let snap = ClientLatencySnapshot {
            packet_interval_ms: 5.0,
            target_buffer_ms: 15.0,
            output_buffer_ms: DESKTOP_OUTPUT_BUFFER_MS,
            codec_lookahead_ms: crate::opus_codec::OPUS_LOOKAHEAD_MS,
            ..Default::default()
        };
        assert_eq!(snap.estimated_one_way_ms(), 27.5);
    }

    #[test]
    fn codec_names_cover_all_wire_modes() {
        assert_eq!(codec_mode_name(0), "Lossless LPC");
        assert_eq!(codec_mode_name(1), "Raw PCM16");
        assert_eq!(codec_mode_name(2), "VBR Compressed");
        assert_eq!(codec_mode_name(3), "DTX Silence");
        assert_eq!(codec_mode_name(4), "Opus RLD");
        assert_eq!(codec_mode_name(99), "Unknown");
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    #[kani::proof]
    fn kani_downstream_stage_dominates_components() {
        let hw: u16 = kani::any();
        let bt: u16 = kani::any();
        let out_ms: f32 = kani::any();
        kani::assume(out_ms.is_finite() && out_ms >= 0.0 && out_ms <= 10_000.0);

        let snap = ClientLatencySnapshot {
            hardware_delay_ms: hw,
            bluetooth_delay_ms: bt,
            output_buffer_ms: out_ms,
            ..Default::default()
        };
        let stage = snap.downstream_stage_ms();
        assert!(stage.is_finite());
        assert!(stage >= hw as f32);
        assert!(stage >= bt as f32);
        assert!(stage >= out_ms);
        assert!(stage == hw as f32 || stage == bt as f32 || stage == out_ms);
    }

    #[kani::proof]
    fn kani_estimated_one_way_ms_finite_and_bounded() {
        let pkt_ms: f32 = kani::any();
        let target_ms: f32 = kani::any();
        let out_ms: f32 = kani::any();
        let lookahead_ms: f32 = kani::any();
        let hw: u16 = kani::any();
        let bt: u16 = kani::any();

        kani::assume(pkt_ms.is_finite() && pkt_ms >= 0.0 && pkt_ms <= 1_000.0);
        kani::assume(target_ms.is_finite() && target_ms >= 0.0 && target_ms <= 5_000.0);
        kani::assume(out_ms.is_finite() && out_ms >= 0.0 && out_ms <= 1_000.0);
        kani::assume(lookahead_ms.is_finite() && lookahead_ms >= 0.0 && lookahead_ms <= 100.0);

        let snap = ClientLatencySnapshot {
            packet_interval_ms: pkt_ms,
            target_buffer_ms: target_ms,
            hardware_delay_ms: hw,
            bluetooth_delay_ms: bt,
            output_buffer_ms: out_ms,
            codec_lookahead_ms: lookahead_ms,
            ..Default::default()
        };
        let est = snap.estimated_one_way_ms();
        let stage = snap.downstream_stage_ms();
        assert!(est.is_finite());
        assert!(est >= 0.0);
        assert!(est >= stage);
        assert!(est <= 1_000.0 + 5_000.0 + 65_535.0 + 100.0);
    }

    #[kani::proof]
    fn kani_codec_mode_name_total_no_panic() {
        let mode: u8 = kani::any();
        let name = codec_mode_name(mode);
        let bytes = name.as_bytes();
        assert!(!bytes.is_empty());
        match mode {
            0 => assert!(bytes.len() == 12 && bytes[0] == b'L'),
            1 => assert!(bytes.len() == 9 && bytes[0] == b'R'),
            2 => assert!(bytes.len() == 14 && bytes[0] == b'V'),
            3 => assert!(bytes.len() == 11 && bytes[0] == b'D'),
            4 => assert!(bytes.len() == 8 && bytes[0] == b'O'),
            _ => assert!(bytes.len() == 7 && bytes[0] == b'U'),
        }
    }
}

