//! Closed-loop deterministic audio + TX + network/USB + RX simulator driving
//! the real production state machines in `audioshare-host-engine::sim_internals`,
//! `audioshare-client-engine::sim_internals`, and `audioshare-protocol`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use audioshare_client_engine::sim_internals::{
    adaptive_hold_duration, bt_coex_floor_for_link, clear_skipped_playhead_slots, OwdTracker,
    clock_loop_observation, configured_wifi_floor, decay_adaptive_cushion_synced,
    decay_expired_scan_shield,
    decode_compressed_payload, decode_raw_pcm16_payload, detect_playhead_codec_switch,
    effective_link_ceiling, fifo_target_subframes, gaming_base_target_subframes,
    hal_burst_margin_for_link,
    heal_packet_fec_with_modes, in_flight_wait_for_cushion, is_contiguous_clump_continuation,
    is_link_jittering, is_usb_link, needs_stream_resync, plc_emergency_watermark_samples,
    opus_post_plc_rail_blowup, primary_is_opus, reset_on_plc_burst_resync,
    resync_ahead_subframes, resync_behind_subframes,
    medium_blackout_relock_cushion, should_advance_client_playhead,
    should_arm_medium_blackout_relock, should_hold_missing_slot, should_jump_live_edge_blackout,
    should_relock_medium_blackout, spike_cushion_subframes_with_hal,
    spike_hold_duration, trim_clean_recovery_backlog_with_hal, trim_post_stall_backlog_with_hal,
    late_drop_cushion_lift_subframes, update_pkt_subframe_count, update_scan_shield,
    wifi_floor_for_packet, ClientTelemetry, ClockLoopPauseTracker, LateDropCushionTracker,
    ClockAnchorSample, ClockSetpointAnchor, LossWindow, OpusRingSlot, OpusStreamDecoder,
    ADAPTIVE_DECAY_MAX_FEC_PERMILLE, MEDIUM_BLACKOUT_RELOCK_COOLDOWN,
    MEDIUM_BLACKOUT_RELOCK_WINDOW, PLC_EMERGENCY_WATERMARK_SUBFRAMES,
    SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
};
use audioshare_host_engine::sim_internals::{
    datagram_fits, dtx_heartbeat_due, encode_fec_subframe, encode_lossless_pcm24_subframe,
    encode_lossless_subframe, encode_vbr_subframe, is_subframe_audio_active,
    opus_red_strides_for_link_with_bt, pack_fec_history, plan_datagram_with_fec, select_tx_profile,
    split_packet_fec, update_smart_auto_governor, warm_opus_lookahead, BtCoex10msGate, CleanLinkPromoter, CodecMode, DatagramPlan, HighLossWindowGate,
    LossGovernor, NoiseShapedQuantizer, OpusRedHistory, OpusStreamEncoder, QualityProfile,
    SmartAutoProbeGate, ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES, MAX_LOSSLESS_SUBFRAME_BYTES,
    MAX_OPUS_SUBFRAME_BYTES, OPUS_WARM_IDLE_COOLDOWN,
    SMART_AUTO_OPUS_FLOOR_KBPS, SMART_DTX_SILENT_SUBFRAMES,
    TAG_OPUS_RED, TAG_OPUS_RLD,
};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::dsp::{
    soft_limit_post_resample, BurstDecouplerRing, ClockDriftResampler, TruePeakLimiter,
};
use audioshare_protocol::opus_codec::{unpack_opus_red_blob, OPUS_LOOKAHEAD_MS};
use audioshare_protocol::sequencer::{
    ZeroJitterSequencer, RING_SLOTS, STATUS_EMPTY, STATUS_HEALED_BY_FEC, STATUS_PRIMARY_LOSSLESS,
};
use audioshare_protocol::wire::{pack_datagram_with_key, ParsedPacket, StreamPreset, WireHeader};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};

pub use crate::metrics::SimReport;
use crate::metrics::{
    analyze_output_with_events, percentile, AlignedWavBuffers, AnalyzeConfig, QualityReport,
    SimCounters,
};
use crate::signals::{sample_at, SignalKind};

const CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US: u64 = 2_125;
const CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US: u64 = 1_100;
const CAPTURE_CATCHUP_BACKLOG_SUBFRAMES: usize = 8;

/// Simulated Wi-Fi or USB transport condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportMode {
    WifiClean,
    WifiModerate,
    WifiHarsh,
    WifiSevere15,
    WifiExtreme28,
    WifiScanBlackout250,
    WifiOutage1200Recovery,
    WifiOscillatingFlap,
    WifiRoamHostRestart,
    WifiLatencyRamp190,
    WifiStepSpike180,
    WifiBimodal170,
    WifiClean32ToCongested170,
    WifiClean35ToCongested10,
    WifiClean35ToCongested10Airtime,
    WifiMarginalPingPong300,
    WifiDtxClean,
    WifiDtxDropEntry,
    WifiLiveEdgeHeavy60,
    WifiApClumpResync184,
    WifiDolbySession2,
    WifiTrackSwitchShortGap,
    WifiDtxReorderedHbResume,
    WifiSpikeThenCleanRecovery,
    WifiMultiSpike30sRecovery,
    WifiDupAndReorderStorm,
    SeqWrapMidClump,
    WifiBtA2dpCoexTorture,
    WifiMeshRoamingBlackout,
    UsbClean,
    UsbCoalescingStall,
}

impl TransportMode {
    /// All built-in transport simulation profiles.
    pub fn all() -> &'static [TransportMode] {
        &[
            Self::WifiClean,
            Self::WifiModerate,
            Self::WifiHarsh,
            Self::WifiSevere15,
            Self::WifiExtreme28,
            Self::WifiScanBlackout250,
            Self::WifiOutage1200Recovery,
            Self::WifiOscillatingFlap,
            Self::WifiRoamHostRestart,
            Self::WifiLatencyRamp190,
            Self::WifiStepSpike180,
            Self::WifiBimodal170,
            Self::WifiClean32ToCongested170,
            Self::WifiClean35ToCongested10,
            Self::WifiClean35ToCongested10Airtime,
            Self::WifiMarginalPingPong300,
            Self::WifiDtxClean,
            Self::WifiDtxDropEntry,
            Self::WifiLiveEdgeHeavy60,
            Self::WifiApClumpResync184,
            Self::WifiDolbySession2,
            Self::WifiTrackSwitchShortGap,
            Self::WifiDtxReorderedHbResume,
            Self::WifiSpikeThenCleanRecovery,
            Self::WifiMultiSpike30sRecovery,
            Self::WifiDupAndReorderStorm,
            Self::SeqWrapMidClump,
            Self::WifiBtA2dpCoexTorture,
            Self::WifiMeshRoamingBlackout,
            Self::UsbClean,
            Self::UsbCoalescingStall,
        ]
    }

    /// Stable CLI/log identifier.
    pub fn name(self) -> &'static str {
        match self {
            Self::WifiClean => "wifi_clean",
            Self::WifiModerate => "wifi_moderate",
            Self::WifiHarsh => "wifi_harsh",
            Self::WifiSevere15 => "wifi_severe15",
            Self::WifiExtreme28 => "wifi_extreme28",
            Self::WifiScanBlackout250 => "wifi_scan250",
            Self::WifiOutage1200Recovery => "wifi_outage1200_rec",
            Self::WifiOscillatingFlap => "wifi_flap",
            Self::WifiRoamHostRestart => "wifi_roam_restart",
            Self::WifiLatencyRamp190 => "wifi_ramp190",
            Self::WifiStepSpike180 => "wifi_step180",
            Self::WifiBimodal170 => "wifi_bimodal170",
            Self::WifiClean32ToCongested170 => "wifi_clean32_cong170",
            Self::WifiClean35ToCongested10 => "wifi_clean35_cong10",
            Self::WifiClean35ToCongested10Airtime => "wifi_clean35_cong10_air",
            Self::WifiMarginalPingPong300 => "wifi_marginal_pingpong",
            Self::WifiDtxClean => "wifi_dtx_clean",
            Self::WifiDtxDropEntry => "wifi_dtx_drop_entry",
            Self::WifiLiveEdgeHeavy60 => "wifi_live_edge_60",
            Self::WifiApClumpResync184 => "wifi_ap_clump_184",
            Self::WifiDolbySession2 => "wifi_dolby_session2",
            Self::WifiTrackSwitchShortGap => "wifi_track_switch_short_gap",
            Self::WifiDtxReorderedHbResume => "wifi_dtx_reordered_hb_resume",
            Self::WifiSpikeThenCleanRecovery => "wifi_spike_then_clean_recovery",
            Self::WifiMultiSpike30sRecovery => "wifi_multi_spike_30s_recovery",
            Self::WifiDupAndReorderStorm => "wifi_dup_and_reorder_storm",
            Self::SeqWrapMidClump => "seq_wrap_mid_clump",
            Self::WifiBtA2dpCoexTorture => "wifi_bt_a2dp_coex_torture",
            Self::WifiMeshRoamingBlackout => "wifi_mesh_roaming_blackout",
            Self::UsbClean => "usb_clean",
            Self::UsbCoalescingStall => "usb_coalesce_stall",
        }
    }

    /// Parse a canonical name into [`TransportMode`].
    pub fn parse(s: &str) -> Option<Self> {
        let norm = s.trim().to_ascii_lowercase();
        Self::all().iter().copied().find(|m| m.name() == norm)
    }

    /// Returns `true` when the transport models USB ADB TCP rather than UDP Wi-Fi.
    pub fn is_usb(self) -> bool {
        matches!(self, Self::UsbClean | Self::UsbCoalescingStall)
    }

    fn uses_smart_dtx(self) -> bool {
        matches!(
            self,
            Self::WifiDtxClean | Self::WifiDtxDropEntry | Self::WifiDtxReorderedHbResume
        )
    }
}

/// Host codec / quality profile configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecChoice {
    Lossless16,
    Lossless24,
    RawPcm16,
    Vbr(u16),
    OpusRld(u16),
    SmartAuto,
    MaxStability96k,
}

impl CodecChoice {
    /// Human-readable identifier used in CSV output and CLI flags.
    pub fn name(self) -> String {
        match self {
            Self::Lossless16 => "lossless_16".to_string(),
            Self::Lossless24 => "lossless_24".to_string(),
            Self::RawPcm16 => "raw_pcm16".to_string(),
            Self::Vbr(k) => format!("vbr_{k}k"),
            Self::OpusRld(k) => format!("opus_{k}k"),
            Self::SmartAuto => "smart_auto".to_string(),
            Self::MaxStability96k => "max_stab_96k".to_string(),
        }
    }

    /// Parse CLI tokens like `smart_auto`, `lossless_16`, `lossless_24`, `raw_pcm16`,
    /// `vbr_256k`, `opus_160k`, `max_stab_96k`.
    pub fn parse(s: &str) -> Option<Self> {
        let norm = s.trim().to_ascii_lowercase();
        match norm.as_str() {
            "lossless_16" | "lossless16" | "lossless" => Some(Self::Lossless16),
            "lossless_24" | "lossless24" | "pcm24" => Some(Self::Lossless24),
            "raw_pcm16" | "rawpcm16" | "raw" => Some(Self::RawPcm16),
            "smart_auto" | "smartauto" | "auto" => Some(Self::SmartAuto),
            "max_stab_96k" | "max_stability" | "stability" => Some(Self::MaxStability96k),
            _ if norm.starts_with("vbr") => {
                let d: String = norm.chars().filter(|c| c.is_ascii_digit()).collect();
                let k = if d.is_empty() { 256 } else { d.parse().ok()? };
                Some(Self::Vbr(k))
            }
            _ if norm.starts_with("opus") => {
                let d: String = norm.chars().filter(|c| c.is_ascii_digit()).collect();
                let k = if d.is_empty() { 256 } else { d.parse().ok()? };
                Some(Self::OpusRld(k))
            }
            _ => None,
        }
    }

    fn as_profile(self) -> QualityProfile {
        match self {
            Self::Lossless16 | Self::RawPcm16 => QualityProfile::StudioLossless,
            Self::Lossless24 => QualityProfile::StudioLossless24Bit,
            Self::Vbr(_) | Self::OpusRld(_) => QualityProfile::LowLatencyCompressed,
            Self::MaxStability96k => QualityProfile::MaxStability24Ghz,
            Self::SmartAuto => QualityProfile::SmartAuto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveTxCodec {
    Lossless16,
    Lossless24,
    RawPcm16,
    Vbr(u16),
    OpusRld(u16),
}

impl ActiveTxCodec {
    fn name(self) -> String {
        match self {
            Self::Lossless16 => "lossless_16".to_string(),
            Self::Lossless24 => "lossless_24".to_string(),
            Self::RawPcm16 => "raw_pcm16".to_string(),
            Self::Vbr(k) => format!("vbr_{k}k"),
            Self::OpusRld(k) => format!("opus_{k}k"),
        }
    }

    fn is_opus(self) -> bool {
        matches!(self, Self::OpusRld(_))
    }

    fn wire_mode(self) -> CodecMode {
        match self {
            Self::Lossless16 | Self::Lossless24 => CodecMode::StudioLosslessLpc,
            Self::RawPcm16 => CodecMode::RawPcm16,
            Self::Vbr(_) => CodecMode::CompressedLowDelay,
            Self::OpusRld(_) => CodecMode::OpusRld,
        }
    }

    fn lookahead_ms(self) -> f64 {
        if self.is_opus() {
            OPUS_LOOKAHEAD_MS as f64
        } else {
            0.0
        }
    }
}

/// Complete closed-loop simulation parameters.
#[derive(Clone, Debug)]
pub struct SimConfig {
    pub name: String,
    pub signal: SignalKind,
    pub transport: TransportMode,
    pub codec: CodecChoice,
    pub subframes_per_pkt: u8,
    pub cap_rate_hz: u32,
    pub cap_period_ms: f64,
    pub out_rate_hz: u32,
    pub hal_period_ms: f64,
    pub drift_ppm: i32,
    pub duration_sec: f64,
    pub encrypted: bool,
    pub bt_coex: bool,
    pub smart_dtx: bool,
    pub capture_wavs: bool,
    /// Optional `(min_ms, max_ms)` uplink control-feedback transport latency range.
    /// `None` selects profile-appropriate defaults: `(5.0, 15.0)` ms for Wi-Fi
    /// and `(0.5, 1.5)` ms for USB.
    pub uplink_feedback_delay_ms: Option<(f64, f64)>,
    /// Optional starting offset added (with wrapping) to wire `tx_timestamp_us`
    /// (and offset RX timestamps when non-zero) to exercise `u32::MAX` rollover.
    pub tx_timestamp_offset_us: u32,
    /// Optional deterministic interval (ms) that forces alternating
    /// `Lossless16 <-> OpusRld(192)` codec switches on the host TX path.
    pub forced_codec_toggle_ms: Option<f64>,
    /// Client stream latency preset (`Balanced`, `Gaming`, or `Audiophile`).
    pub stream_preset: StreamPreset,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            signal: SignalKind::MusicLike,
            transport: TransportMode::WifiClean,
            codec: CodecChoice::Lossless16,
            subframes_per_pkt: 2,
            cap_rate_hz: 48_000,
            cap_period_ms: 5.0,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            drift_ppm: 0,
            duration_sec: 12.0,
            encrypted: true,
            bt_coex: false,
            smart_dtx: false,
            capture_wavs: false,
            uplink_feedback_delay_ms: None,
            tx_timestamp_offset_us: 0,
            forced_codec_toggle_ms: None,
            stream_preset: StreamPreset::Balanced,
        }
    }
}

/// Discrete protocol / buffering event recorded during simulation or replay.
#[derive(Clone, Debug, PartialEq)]
pub enum SimEventKind {
    CodecSwitch {
        from: String,
        to: String,
        subframes: usize,
        raw_loss_permille: u16,
        governed_loss_permille: u16,
    },
    SmartAutoLockout {
        fast_collapses: u8,
        lockout_secs: u64,
    },
    DtxEnter,
    DtxWake,
    PlcBurstResync {
        consecutive_plc: u16,
    },
    StreamResync {
        seq_delta: i16,
    },
    LiveJump {
        skipped_subframes: i16,
    },
    ScanShieldArmed {
        shield_subframes: f32,
    },
    BacklogTrim {
        skipped_subframes: i16,
        fifo_sf: f32,
    },
}

/// Timestamped simulation event entry.
#[derive(Clone, Debug, PartialEq)]
pub struct SimEvent {
    pub time_ms: f64,
    pub seq: u16,
    pub kind: SimEventKind,
}

/// Combined output returned by [`run_sim`].
#[derive(Clone, Debug)]
pub struct SimOutcome {
    pub report: QualityReport,
    pub events: Vec<SimEvent>,
    pub wavs: Option<AlignedWavBuffers>,
}

/// Named scenario descriptor for CLI discovery and batch sweeps.
#[derive(Clone, Debug)]
pub struct ScenarioPreset {
    pub id: &'static str,
    pub description: &'static str,
    pub config: SimConfig,
}

/// Return built-in reproducible scenarios covering baseline, Wi-Fi latency escalations,
/// Smart Auto collapses/lockout, Dolby/HAL bursts, AP clumps, DTX, drift, and USB.
pub fn presets() -> Vec<ScenarioPreset> {
    vec![
        ScenarioPreset {
            id: "wifi_clean_music",
            description: "Wi-Fi clean baseline with MusicLike and Lossless16 (10s)",
            config: SimConfig {
                name: "wifi_clean_music".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiClean,
                codec: CodecChoice::Lossless16,
                duration_sec: 10.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_clean_slow_melody",
            description: "Wi-Fi clean baseline with SlowMelody and Opus 256k",
            config: SimConfig {
                name: "wifi_clean_slow_melody".into(),
                signal: SignalKind::SlowMelody,
                transport: TransportMode::WifiClean,
                codec: CodecChoice::OpusRld(256),
                duration_sec: 10.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_clean_high_melody",
            description: "Wi-Fi clean baseline with HighMelody and SmartAuto",
            config: SimConfig {
                name: "wifi_clean_high_melody".into(),
                signal: SignalKind::HighMelody,
                transport: TransportMode::WifiClean,
                codec: CodecChoice::SmartAuto,
                duration_sec: 10.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_ramp190_slow",
            description: "28ms -> 190ms Wi-Fi ramp + recovery on SlowMelody (SmartAuto)",
            config: SimConfig {
                name: "wifi_ramp190_slow".into(),
                signal: SignalKind::SlowMelody,
                transport: TransportMode::WifiLatencyRamp190,
                codec: CodecChoice::SmartAuto,
                duration_sec: 22.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_ramp190_high",
            description: "28ms -> 190ms Wi-Fi ramp + recovery on HighMelody (Opus 256k)",
            config: SimConfig {
                name: "wifi_ramp190_high".into(),
                signal: SignalKind::HighMelody,
                transport: TransportMode::WifiLatencyRamp190,
                codec: CodecChoice::OpusRld(256),
                duration_sec: 22.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_step180_slow_high",
            description: "145-190ms Wi-Fi step stalls + bimodal jitter on SlowHighDuo (SmartAuto)",
            config: SimConfig {
                name: "wifi_step180_slow_high".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiStepSpike180,
                codec: CodecChoice::SmartAuto,
                duration_sec: 20.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_bimodal170_opus",
            description: "28% bimodal 135-185ms Wi-Fi jitter on MusicLike (Opus 256k)",
            config: SimConfig {
                name: "wifi_bimodal170_opus".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiBimodal170,
                codec: CodecChoice::OpusRld(256),
                duration_sec: 16.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_dolby_session2",
            description: "Samsung SM-M356B Dolby 26.67ms HAL (1280 frames) + 40-150ms AP clumps",
            config: SimConfig {
                name: "wifi_dolby_session2".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiDolbySession2,
                codec: CodecChoice::OpusRld(160),
                subframes_per_pkt: 4,
                hal_period_ms: 26.67,
                duration_sec: 22.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_ap_clump_184",
            description: "520ms AP clump dump (>184 sf delta) after 1250ms blackout + scan shield",
            config: SimConfig {
                name: "wifi_ap_clump_184".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiApClumpResync184,
                codec: CodecChoice::OpusRld(160),
                subframes_per_pkt: 4,
                hal_period_ms: 26.67,
                duration_sec: 18.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "smart_auto_cong35_10",
            description: "35s clean -> 2.4Mbps airtime + 10% loss + 65-170ms stalls (SmartAuto)",
            config: SimConfig {
                name: "smart_auto_cong35_10".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiClean35ToCongested10,
                codec: CodecChoice::SmartAuto,
                duration_sec: 45.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "smart_auto_marginal_pingpong",
            description: "Marginal 1.4Mbps airtime testing SmartAuto dwell + <2s collapse lockout",
            config: SimConfig {
                name: "smart_auto_marginal_pingpong".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiMarginalPingPong300,
                codec: CodecChoice::SmartAuto,
                duration_sec: 45.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "smart_auto_roam_restart",
            description: "350ms Wi-Fi roam outage + host seq reset to 0 mid-stream",
            config: SimConfig {
                name: "smart_auto_roam_restart".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiRoamHostRestart,
                codec: CodecChoice::SmartAuto,
                duration_sec: 12.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_dtx_clean",
            description: "Smart DTX clean entry/heartbeat/wake with MelodyThenSilence",
            config: SimConfig {
                name: "wifi_dtx_clean".into(),
                signal: SignalKind::MelodyThenSilence,
                transport: TransportMode::WifiDtxClean,
                codec: CodecChoice::Lossless16,
                duration_sec: 14.0,
                smart_dtx: true,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_dtx_drop_entry",
            description: "Smart DTX with dropped entry heartbeat around t=7s",
            config: SimConfig {
                name: "wifi_dtx_drop_entry".into(),
                signal: SignalKind::MelodyThenSilence,
                transport: TransportMode::WifiDtxDropEntry,
                codec: CodecChoice::Lossless16,
                duration_sec: 14.0,
                smart_dtx: true,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_live_edge_60",
            description: "Frequent 45-110ms live-edge stalls + 20ms HAL burst",
            config: SimConfig {
                name: "wifi_live_edge_60".into(),
                signal: SignalKind::SlowMelody,
                transport: TransportMode::WifiLiveEdgeHeavy60,
                codec: CodecChoice::OpusRld(256),
                hal_period_ms: 20.0,
                duration_sec: 18.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "drift_plus200_44k1_96k",
            description: "44.1kHz capture -> 96kHz HAL at +200ppm drift on Wi-Fi Moderate",
            config: SimConfig {
                name: "drift_plus200_44k1_96k".into(),
                signal: SignalKind::Sine1k,
                transport: TransportMode::WifiModerate,
                codec: CodecChoice::Lossless16,
                cap_rate_hz: 44_100,
                out_rate_hz: 96_000,
                hal_period_ms: 10.0,
                drift_ppm: 200,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "usb_coalesce_stall",
            description: "USB ADB TCP coalescing + 20-40ms scheduler stalls (Lossless 24-bit)",
            config: SimConfig {
                name: "usb_coalesce_stall".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::UsbCoalescingStall,
                codec: CodecChoice::Lossless24,
                subframes_per_pkt: 1,
                cap_period_ms: 2.5,
                hal_period_ms: 2.5,
                duration_sec: 12.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_track_switch_short_gap",
            description: "TrackFadeAndAttack on WifiModerate + SmartAuto with 40/150/800ms sub-DTX host capture pauses",
            config: SimConfig {
                name: "wifi_track_switch_short_gap".into(),
                signal: SignalKind::TrackFadeAndAttack,
                transport: TransportMode::WifiTrackSwitchShortGap,
                codec: CodecChoice::SmartAuto,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_dtx_reordered_hb_resume",
            description: "TrackFadeAndAttack with Smart DTX + UDP-reordered SilenceHeartbeat arriving 5ms after Song 2 resume",
            config: SimConfig {
                name: "wifi_dtx_reordered_hb_resume".into(),
                signal: SignalKind::TrackFadeAndAttack,
                transport: TransportMode::WifiDtxReorderedHbResume,
                codec: CodecChoice::Lossless16,
                smart_dtx: true,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_spike_then_clean_recovery",
            description: "4s clean -> 4s harsh 120ms AP clumps -> 14s clean (verifies tail latency recovery)",
            config: SimConfig {
                name: "wifi_spike_then_clean_recovery".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiSpikeThenCleanRecovery,
                codec: CodecChoice::SmartAuto,
                duration_sec: 22.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_bt_a2dp_coex_torture",
            description: "Wi-Fi + BT A2DP coexistence torture (periodic 180-220ms BT scan bursts, 44.1kHz 20ms HAL)",
            config: SimConfig {
                name: "wifi_bt_a2dp_coex_torture".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiBtA2dpCoexTorture,
                codec: CodecChoice::SmartAuto,
                cap_rate_hz: 48_000,
                out_rate_hz: 44_100,
                hal_period_ms: 20.0,
                bt_coex: true,
                duration_sec: 16.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_mesh_roaming_blackout",
            description: "Wi-Fi mesh AP roaming with 500ms blackout and post-roam jitter recovery",
            config: SimConfig {
                name: "wifi_mesh_roaming_blackout".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiMeshRoamingBlackout,
                codec: CodecChoice::SmartAuto,
                duration_sec: 18.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_multi_spike_30s_recovery",
            description: "2 harsh 4s AP clump spikes (4-8s, 12-16s) followed by 30s clean tail recovery",
            config: SimConfig {
                name: "wifi_multi_spike_30s_recovery".into(),
                signal: SignalKind::SlowHighDuo,
                transport: TransportMode::WifiMultiSpike30sRecovery,
                codec: CodecChoice::SmartAuto,
                duration_sec: 46.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "gaming_vs_balanced_wifi_moderate",
            description: "StreamPreset::Gaming low-latency lock on WifiModerate (paired against Balanced)",
            config: SimConfig {
                name: "gaming_vs_balanced_wifi_moderate".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiModerate,
                codec: CodecChoice::SmartAuto,
                stream_preset: StreamPreset::Gaming,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_bt_a2dp_44k1_coex",
            description: "48kHz capture -> 44.1kHz HAL (20ms / 882-frame burst) + BT A2DP coex on WifiModerate",
            config: SimConfig {
                name: "wifi_bt_a2dp_44k1_coex".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiModerate,
                codec: CodecChoice::SmartAuto,
                cap_rate_hz: 48_000,
                out_rate_hz: 44_100,
                hal_period_ms: 20.0,
                bt_coex: true,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "wifi_dup_and_reorder_storm",
            description: "WifiModerate + 10% duplicate packets + 12% reordered packets",
            config: SimConfig {
                name: "wifi_dup_and_reorder_storm".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::WifiDupAndReorderStorm,
                codec: CodecChoice::SmartAuto,
                duration_sec: 14.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "seq_wrap_mid_clump",
            description: "Starts tx.seq=65480 across u16 wraparound under WifiHarsh clumps + FEC/RED",
            config: SimConfig {
                name: "seq_wrap_mid_clump".into(),
                signal: SignalKind::MusicLike,
                transport: TransportMode::SeqWrapMidClump,
                codec: CodecChoice::SmartAuto,
                duration_sec: 12.0,
                ..Default::default()
            },
        },
        ScenarioPreset {
            id: "hard_panned_stereo_clean",
            description: "HardPannedStereo (L=440Hz, R=0 then L=0, R=1320Hz) on WifiClean",
            config: SimConfig {
                name: "hard_panned_stereo_clean".into(),
                signal: SignalKind::HardPannedStereo,
                transport: TransportMode::WifiClean,
                codec: CodecChoice::Lossless16,
                duration_sec: 10.0,
                ..Default::default()
            },
        },
    ]
}

/// Look up a built-in [`ScenarioPreset`] by `id`.
pub fn build_preset(id: &str) -> Option<ScenarioPreset> {
    let norm = id.trim().to_ascii_lowercase();
    presets().into_iter().find(|p| p.id == norm)
}

pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    #[inline]
    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    pub(crate) fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    #[inline]
    pub(crate) fn next_normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

#[derive(Clone, Copy)]
struct NetworkEnv {
    transport: TransportMode,
    bt_coex: bool,
}

struct NetworkChannel {
    env: NetworkEnv,
    rng: Rng,
    in_flight: Vec<(f64, Vec<u8>)>,
    usb_tcp_stream_buf: Vec<u8>,
    next_usb_flush_ms: f64,
    usb_stall_until_ms: f64,
    next_usb_stall_ms: f64,
    wifi_stall_until_ms: f64,
    next_wifi_stall_ms: f64,
    wifi_airtime_busy_until_ms: f64,
    ge_bad: bool,
    last_dtx_hb: Option<Vec<u8>>,
    reordered_hb_injected: bool,
    mesh_stale_burst_count: u8,
}

impl NetworkChannel {
    fn new(transport: TransportMode, bt_coex: bool) -> Self {
        let next_usb_flush_ms = match transport {
            TransportMode::UsbClean => 1.0,
            TransportMode::UsbCoalescingStall => 6.0,
            _ => f64::MAX,
        };
        let next_wifi_stall_ms = match transport {
            TransportMode::WifiLatencyRamp190 => 4_200.0,
            TransportMode::WifiStepSpike180 => 4_100.0,
            TransportMode::WifiClean32ToCongested170 => 32_100.0,
            TransportMode::WifiClean35ToCongested10
            | TransportMode::WifiClean35ToCongested10Airtime => 35_100.0,
            TransportMode::WifiLiveEdgeHeavy60 => 1_800.0,
            TransportMode::WifiDolbySession2 => 1_500.0,
            TransportMode::WifiSpikeThenCleanRecovery
            | TransportMode::WifiMultiSpike30sRecovery => 4_100.0,
            TransportMode::SeqWrapMidClump => 120.0,
            TransportMode::WifiBtA2dpCoexTorture => 850.0,
            _ => 2_000.0,
        };
        Self {
            env: NetworkEnv { transport, bt_coex },
            rng: Rng::new(0xC0FF_EE42_1337_ABCD),
            in_flight: Vec::new(),
            usb_tcp_stream_buf: Vec::new(),
            next_usb_flush_ms,
            usb_stall_until_ms: 0.0,
            next_usb_stall_ms: 1_800.0,
            wifi_stall_until_ms: 0.0,
            next_wifi_stall_ms,
            wifi_airtime_busy_until_ms: 0.0,
            ge_bad: false,
            last_dtx_hb: None,
            reordered_hb_injected: false,
            mesh_stale_burst_count: 0,
        }
    }

    fn next_arr_ms(&self) -> f64 {
        self.in_flight.iter().map(|x| x.0).fold(f64::MAX, f64::min)
    }

    fn ge_loss(&mut self, p_bg: f64, desired: f64) -> bool {
        let p_gb = desired * p_bg / (1.0 - desired);
        if self.ge_bad {
            self.ge_bad = self.rng.next_f64() >= p_bg;
            true
        } else {
            self.ge_bad = self.rng.next_f64() < p_gb;
            self.ge_bad
        }
    }

    fn transmit_dtx_heartbeat(&mut self, send_ms: f64, bytes: Vec<u8>, counters: &mut SimCounters) {
        if self.env.transport == TransportMode::WifiDtxReorderedHbResume {
            self.last_dtx_hb = Some(bytes.clone());
        }
        let drop_entry = self.env.transport == TransportMode::WifiDtxDropEntry
            && (6_980.0..7_120.0).contains(&send_ms);
        if drop_entry {
            counters.packets_lost += 1;
        } else {
            let delay = 1.0 + self.rng.next_f64() * 1.5;
            self.in_flight.push((send_ms + delay, bytes));
        }
    }

    fn transmit_audio_packet(
        &mut self,
        send_t: f64,
        bytes: Vec<u8>,
        active_tx_codec: ActiveTxCodec,
        counters: &mut SimCounters,
    ) {
        counters.packets_tx += 1;
        match self.env.transport {
            TransportMode::UsbClean | TransportMode::UsbCoalescingStall => {
                self.usb_tcp_stream_buf
                    .extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                self.usb_tcp_stream_buf.extend_from_slice(&bytes);
            }
            TransportMode::WifiClean => {
                let bt = self.env.bt_coex;
                if self.rng.next_f64() < if bt { 0.002 } else { 0.0002 } {
                    counters.packets_lost += 1;
                    return;
                }
                let jitter = if bt {
                    1.0 + (2.5f64.ln() + 0.65 * self.rng.next_normal()).exp().min(20.0)
                } else {
                    0.8 + self.rng.next_f64() * 1.5
                };
                self.in_flight.push((send_t + jitter, bytes));
            }
            TransportMode::WifiModerate | TransportMode::WifiTrackSwitchShortGap => {
                if self.rng.next_f64() < 0.005 {
                    counters.packets_lost += 1;
                    return;
                }
                let mut jitter = 1.0 + (4.0f64.ln() + 0.85 * self.rng.next_normal()).exp();
                jitter = jitter.min(35.0);
                if self.rng.next_f64() < 0.02 {
                    jitter += 18.0 + self.rng.next_f64() * 20.0;
                }
                self.in_flight.push((send_t + jitter, bytes));
            }
            TransportMode::WifiHarsh | TransportMode::SeqWrapMidClump => {
                if self.ge_loss(0.25, 0.04) {
                    counters.packets_lost += 1;
                    return;
                }
                if send_t >= self.next_wifi_stall_ms {
                    self.wifi_stall_until_ms = send_t + 35.0 + self.rng.next_f64() * 75.0;
                    self.next_wifi_stall_ms = send_t + 1_800.0 + self.rng.next_f64() * 600.0;
                }
                let jitter = 1.0 + (6.0f64.ln() + 0.9 * self.rng.next_normal()).exp().min(60.0);
                let arr = if send_t < self.wifi_stall_until_ms {
                    self.wifi_stall_until_ms + 0.05 * self.rng.next_f64()
                } else {
                    send_t + jitter
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiSevere15 => {
                if self.ge_loss(0.22, 0.15) {
                    counters.packets_lost += 1;
                    return;
                }
                let jitter = 1.0 + (8.0f64.ln() + 0.9 * self.rng.next_normal()).exp().min(75.0);
                self.in_flight.push((send_t + jitter, bytes));
            }
            TransportMode::WifiExtreme28 => {
                if self.ge_loss(0.20, 0.28) {
                    counters.packets_lost += 1;
                    return;
                }
                let jitter = 1.0 + (9.0f64.ln() + 0.9 * self.rng.next_normal()).exp().min(85.0);
                self.in_flight.push((send_t + jitter, bytes));
            }
            TransportMode::WifiScanBlackout250 => {
                if self.rng.next_f64() < 0.004 {
                    counters.packets_lost += 1;
                    return;
                }
                if send_t >= self.next_wifi_stall_ms {
                    self.wifi_stall_until_ms = send_t + 225.0 + self.rng.next_f64() * 165.0;
                    self.next_wifi_stall_ms = send_t + 3_200.0 + self.rng.next_f64() * 600.0;
                }
                let jitter = 0.6 + (3.0f64.ln() + 0.75 * self.rng.next_normal()).exp().min(35.0);
                let arr = if send_t < self.wifi_stall_until_ms {
                    self.wifi_stall_until_ms + 0.05 * self.rng.next_f64()
                } else {
                    send_t + jitter
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiOutage1200Recovery => {
                if (4_000.0..5_200.0).contains(&send_t) {
                    counters.packets_lost += 1;
                } else if (5_200.0..9_500.0).contains(&send_t) {
                    if self.ge_loss(0.25, 0.15) {
                        counters.packets_lost += 1;
                        return;
                    }
                    let jitter =
                        1.0 + (7.0f64.ln() + 0.9 * self.rng.next_normal()).exp().min(70.0);
                    self.in_flight.push((send_t + jitter, bytes));
                } else {
                    self.ge_bad = false;
                    if self.rng.next_f64() < 0.002 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let jitter =
                        0.6 + (2.0f64.ln() + 0.55 * self.rng.next_normal()).exp().min(15.0);
                    self.in_flight.push((send_t + jitter, bytes));
                }
            }
            TransportMode::WifiOscillatingFlap => {
                let bad_phase = ((send_t / 3_500.0).floor() as u64) % 2 == 1;
                if bad_phase {
                    if self.ge_loss(0.25, 0.18) {
                        counters.packets_lost += 1;
                        return;
                    }
                    if send_t >= self.next_wifi_stall_ms {
                        self.wifi_stall_until_ms = send_t + 90.0 + self.rng.next_f64() * 70.0;
                        self.next_wifi_stall_ms = send_t + 1_600.0;
                    }
                    let jitter =
                        1.0 + (8.0f64.ln() + 0.95 * self.rng.next_normal()).exp().min(75.0);
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms + 0.06 * self.rng.next_f64()
                    } else {
                        send_t + jitter
                    };
                    self.in_flight.push((arr, bytes));
                } else {
                    self.ge_bad = false;
                    if self.rng.next_f64() < 0.002 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let jitter =
                        0.6 + (2.0f64.ln() + 0.5 * self.rng.next_normal()).exp().min(12.0);
                    self.in_flight.push((send_t + jitter, bytes));
                }
            }
            TransportMode::WifiRoamHostRestart => {
                if (5_000.0..5_350.0).contains(&send_t) || self.rng.next_f64() < 0.015 {
                    counters.packets_lost += 1;
                    return;
                }
                let jitter = 0.6 + (4.0f64.ln() + 0.8 * self.rng.next_normal()).exp().min(40.0);
                self.in_flight.push((send_t + jitter, bytes));
            }
            TransportMode::WifiLatencyRamp190 => {
                if send_t < 4_000.0 {
                    if self.rng.next_f64() < 0.002 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.5 + self.rng.next_f64() * 2.0;
                    self.in_flight.push((send_t + delay, bytes));
                } else if send_t < 16_000.0 {
                    if self.rng.next_f64() < 0.015 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let frac = ((send_t - 4_000.0) / 10_000.0).clamp(0.0, 1.0);
                    if send_t >= self.next_wifi_stall_ms {
                        let dur = 45.0 + 135.0 * frac + self.rng.next_f64() * 15.0;
                        self.wifi_stall_until_ms = send_t + dur;
                        self.next_wifi_stall_ms = send_t + 1_100.0 + self.rng.next_f64() * 500.0;
                    }
                    let base = 2.0 + 95.0 * frac;
                    let jitter = (3.5f64.ln() + 0.8 * self.rng.next_normal()).exp().min(50.0);
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms.max(send_t + base * 0.5)
                            + 0.05 * self.rng.next_f64()
                    } else {
                        send_t + base + jitter
                    };
                    self.in_flight.push((arr, bytes));
                } else {
                    if self.rng.next_f64() < 0.003 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let rec = ((send_t - 16_000.0) / 2_000.0).clamp(0.0, 1.0);
                    let base = 2.0 + 90.0 * (1.0 - rec);
                    let jitter =
                        0.8 + (2.0f64.ln() + 0.45 * self.rng.next_normal()).exp().min(10.0);
                    self.in_flight.push((send_t + base + jitter, bytes));
                }
            }
            TransportMode::WifiStepSpike180 => {
                if send_t < 4_000.0 || send_t >= 15_000.0 {
                    if self.rng.next_f64() < 0.002 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.5 + self.rng.next_f64() * 2.5;
                    self.in_flight.push((send_t + delay, bytes));
                } else {
                    if self.rng.next_f64() < 0.025 {
                        counters.packets_lost += 1;
                        return;
                    }
                    if send_t >= self.next_wifi_stall_ms {
                        self.wifi_stall_until_ms = send_t + 145.0 + self.rng.next_f64() * 45.0;
                        self.next_wifi_stall_ms = send_t + 950.0 + self.rng.next_f64() * 400.0;
                    }
                    let jitter = if self.rng.next_f64() < 0.25 {
                        20.0 + self.rng.next_f64() * 45.0
                    } else {
                        2.0 + self.rng.next_f64() * 6.0
                    };
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms + 0.06 * self.rng.next_f64()
                    } else {
                        send_t + jitter
                    };
                    self.in_flight.push((arr, bytes));
                }
            }
            TransportMode::WifiBimodal170 => {
                if self.rng.next_f64() < 0.020 {
                    counters.packets_lost += 1;
                    return;
                }
                let delay = if self.rng.next_f64() < 0.28 {
                    135.0 + self.rng.next_f64() * 50.0
                } else {
                    2.0 + self.rng.next_f64() * 5.0
                };
                self.in_flight.push((send_t + delay, bytes));
            }
            TransportMode::WifiClean32ToCongested170 => {
                if send_t < 32_000.0 {
                    self.wifi_airtime_busy_until_ms = send_t;
                    if self.rng.next_f64() < 0.0005 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.0 + self.rng.next_f64() * 1.5;
                    self.in_flight.push((send_t + delay, bytes));
                } else if send_t < 39_000.0 {
                    if self.ge_loss(0.25, 0.10) {
                        counters.packets_lost += 1;
                        return;
                    }
                    if send_t >= self.next_wifi_stall_ms {
                        self.wifi_stall_until_ms = send_t + 65.0 + self.rng.next_f64() * 105.0;
                        self.next_wifi_stall_ms = send_t + 1_300.0 + self.rng.next_f64() * 400.0;
                    }
                    let air_ms = (bytes.len() as f64 * 8.0) / 2_400.0;
                    let q_start = self.wifi_airtime_busy_until_ms.max(send_t);
                    let q_end = (q_start + air_ms).min(send_t + 190.0);
                    self.wifi_airtime_busy_until_ms = q_end;
                    let jitter = 2.0 + (4.0f64.ln() + 0.7 * self.rng.next_normal()).exp().min(35.0);
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms.max(q_end) + 0.05 * self.rng.next_f64()
                    } else {
                        q_end + jitter
                    };
                    self.in_flight.push((arr, bytes));
                } else {
                    self.ge_bad = false;
                    if self.rng.next_f64() < 0.001 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.2 + self.rng.next_f64() * 2.0;
                    self.in_flight.push((send_t + delay, bytes));
                }
            }
            TransportMode::WifiClean35ToCongested10
            | TransportMode::WifiClean35ToCongested10Airtime => {
                let airtime_from = if self.env.transport == TransportMode::WifiClean35ToCongested10Airtime
                {
                    30_000.0
                } else {
                    35_000.0
                };
                if send_t < airtime_from {
                    self.wifi_airtime_busy_until_ms = send_t;
                    if self.rng.next_f64() < 0.0001 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.0 + self.rng.next_f64() * 1.5;
                    self.in_flight.push((send_t + delay, bytes));
                } else if send_t < 35_000.0 {
                    if self.rng.next_f64() < 0.0001 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let air_ms = (bytes.len() as f64 * 8.0) / 2_400.0;
                    let q_start = self.wifi_airtime_busy_until_ms.max(send_t);
                    let q_end = (q_start + air_ms).min(send_t + 190.0);
                    self.wifi_airtime_busy_until_ms = q_end;
                    let delay = 1.0 + self.rng.next_f64() * 1.5;
                    self.in_flight.push((q_end + delay, bytes));
                } else {
                    if self.ge_loss(0.25, 0.10) {
                        counters.packets_lost += 1;
                        return;
                    }
                    if send_t >= self.next_wifi_stall_ms {
                        self.wifi_stall_until_ms = send_t + 65.0 + self.rng.next_f64() * 105.0;
                        self.next_wifi_stall_ms = send_t + 1_300.0 + self.rng.next_f64() * 400.0;
                    }
                    let air_ms = (bytes.len() as f64 * 8.0) / 2_400.0;
                    let q_start = self.wifi_airtime_busy_until_ms.max(send_t);
                    let q_end = (q_start + air_ms).min(send_t + 190.0);
                    self.wifi_airtime_busy_until_ms = q_end;
                    let jitter = 2.0 + (4.0f64.ln() + 0.7 * self.rng.next_normal()).exp().min(35.0);
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms.max(q_end) + 0.05 * self.rng.next_f64()
                    } else {
                        q_end + jitter
                    };
                    self.in_flight.push((arr, bytes));
                }
            }
            TransportMode::WifiMarginalPingPong300 => {
                let is_lossless_pkt = matches!(
                    active_tx_codec,
                    ActiveTxCodec::Lossless16 | ActiveTxCodec::Lossless24
                );
                if (10_000.0..12_500.0).contains(&send_t) {
                    if self.rng.next_f64() < 0.22 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 5.0 + self.rng.next_f64() * 20.0;
                    self.in_flight.push((send_t + delay, bytes));
                } else if send_t >= 12_500.0 && is_lossless_pkt {
                    if self.rng.next_f64() < 0.09 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let air_ms = (bytes.len() as f64 * 8.0) / 1_400.0;
                    let q_start = self.wifi_airtime_busy_until_ms.max(send_t);
                    let q_end = (q_start + air_ms).min(send_t + 120.0);
                    self.wifi_airtime_busy_until_ms = q_end;
                    self.in_flight
                        .push((q_end + 3.0 + self.rng.next_f64() * 12.0, bytes));
                } else {
                    self.wifi_airtime_busy_until_ms = send_t;
                    if send_t >= 2_000.0 && self.rng.next_f64() < 0.002 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.5 + self.rng.next_f64() * 4.0;
                    self.in_flight.push((send_t + delay, bytes));
                }
            }
            TransportMode::WifiDtxClean | TransportMode::WifiDtxDropEntry => {
                let delay = 1.0 + self.rng.next_f64() * 1.5;
                self.in_flight.push((send_t + delay, bytes));
            }
            TransportMode::WifiLiveEdgeHeavy60 => {
                if self.rng.next_f64() < 0.004 {
                    counters.packets_lost += 1;
                    return;
                }
                if send_t >= self.next_wifi_stall_ms {
                    self.wifi_stall_until_ms = send_t + 45.0 + self.rng.next_f64() * 65.0;
                    self.next_wifi_stall_ms = send_t + 750.0 + self.rng.next_f64() * 350.0;
                }
                let arr = if send_t < self.wifi_stall_until_ms {
                    self.wifi_stall_until_ms + (send_t * 1e-6)
                } else {
                    send_t + 1.5 + self.rng.next_f64() * 6.0
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiApClumpResync184 => {
                if (4_000.0..5_250.0).contains(&send_t) {
                    counters.packets_lost += 1;
                    return;
                }
                let arr = if (8_300.0..8_820.0).contains(&send_t) {
                    8_820.5
                } else if (14_000.0..14_520.0).contains(&send_t) {
                    14_520.5
                } else if (8_000.0..8_120.0).contains(&send_t) {
                    8_120.5
                } else {
                    send_t + 1.5 + self.rng.next_f64() * 2.0
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiDolbySession2 => {
                if self.rng.next_f64() < 0.002 {
                    counters.packets_lost += 1;
                    return;
                }
                if send_t >= self.next_wifi_stall_ms {
                    self.wifi_stall_until_ms = send_t + 40.0 + self.rng.next_f64() * 110.0;
                    self.next_wifi_stall_ms = send_t + 650.0 + self.rng.next_f64() * 350.0;
                }
                let arr = if send_t < self.wifi_stall_until_ms {
                    self.wifi_stall_until_ms + 0.05 * self.rng.next_f64()
                } else {
                    send_t + 1.5 + self.rng.next_f64() * 5.0
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiDtxReorderedHbResume => {
                let delay = 1.0 + self.rng.next_f64() * 1.5;
                let arr = send_t + delay;
                self.in_flight.push((arr, bytes));
                if send_t >= 9_000.0 && !self.reordered_hb_injected {
                    if let Some(hb) = self.last_dtx_hb.take() {
                        self.reordered_hb_injected = true;
                        counters.packets_reordered += 1;
                        self.in_flight.push((arr + 5.0, hb));
                    }
                }
            }
            TransportMode::WifiSpikeThenCleanRecovery
            | TransportMode::WifiMultiSpike30sRecovery => {
                let in_spike = (4_000.0..8_000.0).contains(&send_t)
                    || (self.env.transport == TransportMode::WifiMultiSpike30sRecovery
                        && (12_000.0..16_000.0).contains(&send_t));
                if !in_spike {
                    if self.rng.next_f64() < 0.0005 {
                        counters.packets_lost += 1;
                        return;
                    }
                    let delay = 1.0 + self.rng.next_f64() * 1.5;
                    self.in_flight.push((send_t + delay, bytes));
                } else {
                    if self.rng.next_f64() < 0.015 {
                        counters.packets_lost += 1;
                        return;
                    }
                    if send_t >= self.next_wifi_stall_ms {
                        self.wifi_stall_until_ms = send_t + 115.0 + self.rng.next_f64() * 15.0;
                        self.next_wifi_stall_ms = send_t + 800.0 + self.rng.next_f64() * 200.0;
                    }
                    let jitter = 1.5 + (4.5f64.ln() + 0.8 * self.rng.next_normal()).exp().min(45.0);
                    let arr = if send_t < self.wifi_stall_until_ms {
                        self.wifi_stall_until_ms + 0.05 * self.rng.next_f64()
                    } else {
                        send_t + jitter
                    };
                    self.in_flight.push((arr, bytes));
                }
            }
            TransportMode::WifiDupAndReorderStorm => {
                if self.rng.next_f64() < 0.005 {
                    counters.packets_lost += 1;
                    return;
                }
                let mut jitter = 1.0 + (4.0f64.ln() + 0.85 * self.rng.next_normal()).exp();
                jitter = jitter.min(35.0);
                if self.rng.next_f64() < 0.02 {
                    jitter += 18.0 + self.rng.next_f64() * 20.0;
                }
                let arr = send_t + jitter;
                if self.rng.next_f64() < 0.10 {
                    let dup_delay = 1.0 + self.rng.next_f64() * 8.0;
                    self.in_flight.push((arr + dup_delay, bytes.clone()));
                }
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiBtA2dpCoexTorture => {
                // 2.4 GHz BT A2DP / Wi-Fi shared-antenna TDM switching:
                // periodic 35-85 ms antenna stalls + bursty reordering + ~1.2% loss.
                if self.ge_loss(0.45, 0.012) {
                    counters.packets_lost += 1;
                    return;
                }
                if send_t >= self.next_wifi_stall_ms {
                    let stall_dur = 35.0 + self.rng.next_f64() * 50.0;
                    self.wifi_stall_until_ms = send_t + stall_dur;
                    self.next_wifi_stall_ms = send_t + 650.0 + self.rng.next_f64() * 400.0;
                }
                let jitter = 1.2 + (4.5f64.ln() + 0.8 * self.rng.next_normal()).exp().min(40.0);
                let arr = if send_t < self.wifi_stall_until_ms {
                    self.wifi_stall_until_ms + 0.12 * self.rng.next_f64()
                } else {
                    send_t + jitter
                };
                self.in_flight.push((arr, bytes));
            }
            TransportMode::WifiMeshRoamingBlackout => {
                // Mesh AP roam: clean -> 420 ms total silence (4000..4420 ms)
                // followed by a 20-packet stale burst flushed at 4420 ms -> clean recovery.
                if (4_000.0..4_420.0).contains(&send_t) {
                    if self.mesh_stale_burst_count < 20 {
                        let idx = self.mesh_stale_burst_count as f64;
                        self.mesh_stale_burst_count += 1;
                        self.in_flight.push((4_420.0 + idx * 0.15, bytes));
                    } else {
                        counters.packets_lost += 1;
                    }
                    return;
                }
                if self.rng.next_f64() < 0.002 {
                    counters.packets_lost += 1;
                    return;
                }
                let jitter = 0.8 + (2.0f64.ln() + 0.55 * self.rng.next_normal()).exp().min(14.0);
                self.in_flight.push((send_t + jitter, bytes));
            }
        }
    }

    fn flush_usb(&mut self, t_ms: f64) {
        if !self.env.transport.is_usb() || (t_ms - self.next_usb_flush_ms).abs() >= 1e-9 {
            return;
        }
        if self.env.transport == TransportMode::UsbCoalescingStall && t_ms >= self.next_usb_stall_ms
        {
            let stall_ms = 20.0 + self.rng.next_f64() * 20.0;
            self.usb_stall_until_ms = t_ms + stall_ms;
            self.next_usb_stall_ms = t_ms + 1_600.0 + self.rng.next_f64() * 800.0;
        }
        if t_ms >= self.usb_stall_until_ms && !self.usb_tcp_stream_buf.is_empty() {
            let mut cursor = 0usize;
            let mut pkt_idx = 0usize;
            while cursor + 2 <= self.usb_tcp_stream_buf.len() {
                let len = u16::from_be_bytes([
                    self.usb_tcp_stream_buf[cursor],
                    self.usb_tcp_stream_buf[cursor + 1],
                ]) as usize;
                if cursor + 2 + len > self.usb_tcp_stream_buf.len() {
                    break;
                }
                let pkt = self.usb_tcp_stream_buf[cursor + 2..cursor + 2 + len].to_vec();
                self.in_flight
                    .push((t_ms + 0.35 + (pkt_idx as f64) * 0.02, pkt));
                cursor += 2 + len;
                pkt_idx += 1;
            }
            self.usb_tcp_stream_buf.drain(..cursor);
        }
        let cadence = match self.env.transport {
            TransportMode::UsbClean => 1.0,
            TransportMode::UsbCoalescingStall => 6.0,
            _ => 1.0,
        };
        self.next_usb_flush_ms += cadence;
    }

    fn pop_arrivals(&mut self, t_ms: f64, counters: &mut SimCounters) -> Vec<Vec<u8>> {
        let mut arrived: Vec<Vec<u8>> = Vec::new();
        self.in_flight.retain(|item| {
            if item.0 <= t_ms + 1e-9 {
                arrived.push(item.1.clone());
                false
            } else {
                true
            }
        });
        let reorder_pct = match self.env.transport {
            TransportMode::WifiModerate | TransportMode::WifiTrackSwitchShortGap => 5.0,
            TransportMode::WifiHarsh
            | TransportMode::SeqWrapMidClump
            | TransportMode::WifiScanBlackout250
            | TransportMode::WifiOutage1200Recovery
            | TransportMode::WifiLatencyRamp190 => 8.0,
            TransportMode::WifiSpikeThenCleanRecovery => {
                if (4_000.0..8_000.0).contains(&t_ms) {
                    8.0
                } else {
                    0.0
                }
            }
            TransportMode::WifiMultiSpike30sRecovery => {
                if (4_000.0..8_000.0).contains(&t_ms) || (12_000.0..16_000.0).contains(&t_ms) {
                    8.0
                } else {
                    0.0
                }
            }
            TransportMode::WifiStepSpike180 | TransportMode::WifiClean32ToCongested170 => 10.0,
            TransportMode::WifiSevere15
            | TransportMode::WifiExtreme28
            | TransportMode::WifiOscillatingFlap
            | TransportMode::WifiBimodal170
            | TransportMode::WifiMarginalPingPong300
            | TransportMode::WifiLiveEdgeHeavy60
            | TransportMode::WifiApClumpResync184
            | TransportMode::WifiDolbySession2
            | TransportMode::WifiDupAndReorderStorm => 12.0,
            TransportMode::WifiBtA2dpCoexTorture => 18.0,
            _ => 0.0,
        };
        if reorder_pct > 0.0 && arrived.len() >= 2 && self.rng.next_f64() * 100.0 < reorder_pct {
            let n = arrived.len();
            arrived.swap(n - 2, n - 1);
            counters.packets_reordered += 1;
        }
        arrived
    }
}

struct HostTxState {
    resampler: ClockDriftResampler,
    ring: BurstDecouplerRing,
    ts_queue: VecDeque<f64>,
    noise_shaper: NoiseShapedQuantizer,
    opus_encoder: Option<OpusStreamEncoder>,
    opus_last_active_at: Option<Instant>,
    opus_warm_kbps: u16,
    prev_f32_subframe: [f32; SUBFRAME_STEREO_SAMPLES],
    has_prev_subframe: bool,
    prev_tx_codec_tag: Option<ActiveTxCodec>,
    apply_overflow_fade_in: bool,
    loss_governor: LossGovernor,
    high_loss_gate: HighLossWindowGate,
    bt_coex_10ms_gate: BtCoex10msGate,
    probe_gate: SmartAutoProbeGate,
    clean_link_promoter: CleanLinkPromoter,
    feedback_permille: u16,
    true_loss_permille: u16,
    late_drop_permille: u16,
    jitter_p95_us: u16,
    owd_gradient_ms_x10: i16,
    last_feedback_rx_ms: f64,
    last_sweep_ms: f64,
    roam_restart_done: bool,
    opus_red: OpusRedHistory,
    fec_hist: [[u8; ADPCM_FEC_BYTES]; 4],
    fec_hist_len: usize,
    seq: u16,
    subframe_cap_ts: Vec<f64>,
    subframe_lookahead_ms: Vec<f64>,
    last_tx_ms: f64,
    tx_busy_until_ms: f64,
    next_tx_wake_ms: f64,
    smart_dtx_silent_subframes: u32,
    smart_dtx_active: bool,
    smart_dtx_confirm_pending: bool,
    smart_dtx_last_hb_at: Instant,
    was_locked_out: bool,
}

impl HostTxState {
    fn new(config: &SimConfig, t0: Instant) -> Self {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(config.cap_rate_hz, SAMPLE_RATE);
        let opus_encoder = match config.codec {
            CodecChoice::OpusRld(kbps) => OpusStreamEncoder::new(kbps),
            CodecChoice::MaxStability96k => OpusStreamEncoder::new(SMART_AUTO_OPUS_FLOOR_KBPS),
            _ => None,
        };
        Self {
            resampler,
            ring: BurstDecouplerRing::new(),
            ts_queue: VecDeque::with_capacity(8192),
            noise_shaper: NoiseShapedQuantizer::new(),
            opus_encoder,
            opus_last_active_at: None,
            opus_warm_kbps: 320,
            prev_f32_subframe: [0.0; SUBFRAME_STEREO_SAMPLES],
            has_prev_subframe: false,
            prev_tx_codec_tag: None,
            apply_overflow_fade_in: false,
            loss_governor: LossGovernor::new(t0),
            high_loss_gate: HighLossWindowGate::new(),
            bt_coex_10ms_gate: BtCoex10msGate::new(),
            probe_gate: SmartAutoProbeGate::new(),
            clean_link_promoter: CleanLinkPromoter::new(),
            feedback_permille: 0,
            true_loss_permille: 0,
            late_drop_permille: 0,
            jitter_p95_us: 0,
            owd_gradient_ms_x10: 0,
            last_feedback_rx_ms: 0.0,
            last_sweep_ms: 1_000.0,
            roam_restart_done: false,
            opus_red: OpusRedHistory::new(),
            fec_hist: [[0u8; ADPCM_FEC_BYTES]; 4],
            fec_hist_len: 0,
            seq: if config.transport == TransportMode::SeqWrapMidClump {
                65_480
            } else {
                0
            },
            subframe_cap_ts: vec![0.0; 65_536],
            subframe_lookahead_ms: vec![0.0; 65_536],
            last_tx_ms: -100.0,
            tx_busy_until_ms: 0.0,
            next_tx_wake_ms: f64::MAX,
            smart_dtx_silent_subframes: 0,
            smart_dtx_active: false,
            smart_dtx_confirm_pending: false,
            smart_dtx_last_hb_at: t0 - Duration::from_secs(1),
            was_locked_out: false,
        }
    }

    fn resolve_tx_codec(
        &mut self,
        config: &SimConfig,
        is_usb: bool,
        bt_active: bool,
        now: Instant,
    ) -> (ActiveTxCodec, usize) {
        let profile = config.codec.as_profile();
        let selected_kbps = match config.codec {
            CodecChoice::Vbr(k) | CodecChoice::OpusRld(k) => k,
            _ => 320,
        };
        let bt_coex_10ms_active = if profile == QualityProfile::SmartAuto && !is_usb {
            self.bt_coex_10ms_gate
                .update(bt_active, self.loss_governor.value(), now)
        } else {
            self.bt_coex_10ms_gate.reset();
            false
        };
        let (mut base_mode, mut cand_sf, mut cand_kbps) = select_tx_profile(
            profile,
            config.subframes_per_pkt,
            selected_kbps,
            self.loss_governor.value(),
            config.subframes_per_pkt == 1 && is_usb,
            bt_active,
            !is_usb,
            is_usb,
        );
        if bt_coex_10ms_active && cand_sf < 4 {
            base_mode = CodecMode::CompressedLowDelay;
            cand_sf = 4;
            cand_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
        }
        if profile == QualityProfile::SmartAuto
            && cand_sf == 4
            && !bt_coex_10ms_active
            && !self.high_loss_gate.allows_four_subframes()
        {
            cand_sf = 2;
            cand_kbps = selected_kbps.clamp(SMART_AUTO_OPUS_FLOOR_KBPS, 224);
        }
        let codec = match config.codec {
            CodecChoice::Lossless16 => ActiveTxCodec::Lossless16,
            CodecChoice::Lossless24 => ActiveTxCodec::Lossless24,
            CodecChoice::RawPcm16 => ActiveTxCodec::RawPcm16,
            CodecChoice::Vbr(k) => ActiveTxCodec::Vbr(k),
            CodecChoice::OpusRld(k) => ActiveTxCodec::OpusRld(k),
            CodecChoice::MaxStability96k => ActiveTxCodec::OpusRld(cand_kbps),
            CodecChoice::SmartAuto => match base_mode {
                CodecMode::StudioLosslessLpc => {
                    let _ = self.clean_link_promoter.update(
                        self.feedback_permille,
                        self.loss_governor.value(),
                        bt_active,
                        is_usb,
                        true,
                        now,
                    );
                    if self.clean_link_promoter.is_master_24bit() && is_usb {
                        ActiveTxCodec::Lossless24
                    } else {
                        ActiveTxCodec::Lossless16
                    }
                }
                _ => ActiveTxCodec::OpusRld(cand_kbps),
            },
        };
        (codec, cand_sf.clamp(1, 4))
    }
}

fn apply_fade_in_subframe(frame: &mut [f32; SUBFRAME_STEREO_SAMPLES], frames: usize) {
    let n = frames.min(SUBFRAME_FRAMES);
    for i in 0..n {
        let alpha = (i as f32) / (n as f32);
        let w = 0.5 * (1.0 - (alpha * std::f32::consts::PI).cos());
        frame[i * 2] *= w;
        frame[i * 2 + 1] *= w;
    }
}

pub(crate) struct ClientRxState {
    telemetry: ClientTelemetry,
    sequencer: ZeroJitterSequencer,
    opus_ring: Vec<OpusRingSlot>,
    slot_codec_mode: [Option<(u16, CodecMode)>; RING_SLOTS],
    last_played_codec_mode: Option<CodecMode>,
    opus_decoder: Option<OpusStreamDecoder>,
    resampler: ClockDriftResampler,
    shadow_phase: f64,
    burst_fifo: BurstDecouplerRing,
    fifo_ts: VecDeque<Option<f64>>,
    limiter: TruePeakLimiter,
    adaptive_wifi_subframes: f32,
    initial_wifi_floor: f32,
    last_pkt_subframe_count: u8,
    smaller_pkt_run: u8,
    jitter_estimate_us: f32,
    rx_ts_offset_us: u32,
    scan_shield_until: Option<Instant>,
    scan_shield_subframes: f32,
    medium_blackout_relock_until: Option<Instant>,
    medium_blackout_relock_cooldown_until: Option<Instant>,
    pre_blackout_scan_shield_active: bool,
    cushion_hold_until: Instant,
    last_spike_instant: Option<Instant>,
    prev_clock_target_subframes: usize,
    last_rx_packet_ms: Option<f64>,
    last_audio_rx_instant: Option<Instant>,
    clock_anchor: ClockSetpointAnchor,
    clock_pause_tracker: ClockLoopPauseTracker,
    gaming_mode_hard_lock: bool,
    clean_recovery_windows: u16,
    clean_recovery_trim_until: Option<Instant>,
    backwards_resync_candidate: Option<(u16, u16)>,
    stream_initialized: bool,
    prebuffer_ready: bool,
    server_dtx_silent: bool,
    ring_underruns: u32,
    last_observed_ring_underruns: u32,
    next_play_seq: u16,
    latest_rx_seq: u16,
    consecutive_empty_ticks: u16,
    last_plc_emit_ms: Option<f64>,
    consecutive_fec_heals: u16,
    loss_window: LossWindow,
    late_drop_tracker: LateDropCushionTracker,
    owd_tracker: OwdTracker,
    dither_rng: u32,
}

impl ClientRxState {
    pub(crate) fn new(
        out_rate_hz: u32,
        target_buffer_subframes: f32,
        bt_active: bool,
        t0: Instant,
    ) -> Self {
        let mut resampler = ClockDriftResampler::new();
        resampler.set_sample_rates(SAMPLE_RATE, out_rate_hz);
        let configured_floor = configured_wifi_floor(target_buffer_subframes);
        let floor = bt_coex_floor_for_link(configured_floor, bt_active);
        Self {
            telemetry: ClientTelemetry::default(),
            sequencer: ZeroJitterSequencer::new(),
            opus_ring: vec![OpusRingSlot::default(); RING_SLOTS],
            slot_codec_mode: [None; RING_SLOTS],
            last_played_codec_mode: None,
            opus_decoder: None,
            resampler,
            shadow_phase: 0.0,
            burst_fifo: BurstDecouplerRing::new(),
            fifo_ts: VecDeque::with_capacity(65_536),
            limiter: TruePeakLimiter::new(0.0),
            adaptive_wifi_subframes: floor,
            initial_wifi_floor: floor,
            last_pkt_subframe_count: 1,
            smaller_pkt_run: 0,
            jitter_estimate_us: 0.0,
            rx_ts_offset_us: 0,
            scan_shield_until: None,
            scan_shield_subframes: 0.0,
            medium_blackout_relock_until: None,
            medium_blackout_relock_cooldown_until: None,
            pre_blackout_scan_shield_active: false,
            cushion_hold_until: t0,
            last_spike_instant: None,
            prev_clock_target_subframes: fifo_target_subframes(floor),
            last_rx_packet_ms: None,
            last_audio_rx_instant: None,
            clock_anchor: ClockSetpointAnchor::default(),
            clock_pause_tracker: ClockLoopPauseTracker::default(),
            gaming_mode_hard_lock: false,
            clean_recovery_windows: 0,
            clean_recovery_trim_until: None,
            backwards_resync_candidate: None,
            stream_initialized: false,
            prebuffer_ready: false,
            server_dtx_silent: false,
            ring_underruns: 0,
            last_observed_ring_underruns: 0,
            next_play_seq: 0,
            latest_rx_seq: 0,
            consecutive_empty_ticks: 0,
            last_plc_emit_ms: None,
            consecutive_fec_heals: 0,
            loss_window: LossWindow::default(),
            late_drop_tracker: LateDropCushionTracker::new(),
            owd_tracker: OwdTracker::new(),
            dither_rng: 1,
        }
    }

    pub(crate) fn samples_to_subframes(&self, samples: usize) -> f32 {
        self.resampler.samples_to_subframes(samples)
    }

    pub(crate) fn effective_ratio_ppm(&self) -> i32 {
        ((self.resampler.ratio / self.resampler.base_ratio - 1.0) * 1.0e6).round() as i32
    }
}

pub(crate) struct BatchSummary {
    packets: usize,
    was_dtx: bool,
    min_seq: u16,
    max_end_seq: u16,
    latest_seq: u16,
    raw_arrival_spike_us: f32,
}

impl Default for BatchSummary {
    fn default() -> Self {
        Self {
            packets: 0,
            was_dtx: false,
            min_seq: 0,
            max_end_seq: 0,
            latest_seq: 0,
            raw_arrival_spike_us: 0.0,
        }
    }
}

fn try_arm_scan_shield(
    bt_active: bool,
    empty_ticks: u16,
    t_ms: f64,
    now: Instant,
    rx: &mut ClientRxState,
    events: &mut Vec<SimEvent>,
) -> bool {
    let was_unarmed = rx.scan_shield_until.is_none_or(|u| now >= u);
    let prev_sf = rx.scan_shield_subframes;
    let armed = update_scan_shield(
        bt_active,
        rx.last_pkt_subframe_count,
        empty_ticks,
        now,
        &mut rx.scan_shield_until,
        &mut rx.scan_shield_subframes,
    );
    if armed && (was_unarmed || rx.scan_shield_subframes > prev_sf + 0.5) {
        events.push(SimEvent {
            time_ms: t_ms,
            seq: rx.next_play_seq,
            kind: SimEventKind::ScanShieldArmed {
                shield_subframes: rx.scan_shield_subframes,
            },
        });
    }
    armed
}

fn decode_non_opus_primary(
    mode: CodecMode,
    payload: &[u8],
    out: &mut [f32; SUBFRAME_STEREO_SAMPLES],
) -> bool {
    if mode == CodecMode::RawPcm16 {
        decode_raw_pcm16_payload(payload, out)
    } else if audioshare_protocol::lpc_lossless::decode_lossless_pcm24_to_f32(payload, out) {
        true
    } else if mode == CodecMode::StudioLosslessLpc {
        let mut pcm_i16 = [0i16; SUBFRAME_STEREO_SAMPLES];
        if audioshare_protocol::lpc_lossless::decode_lossless_subframe(payload, &mut pcm_i16).is_ok()
        {
            for (dst, &v) in out.iter_mut().zip(pcm_i16.iter()) {
                *dst = v as f32 * (1.0 / 32768.0);
            }
            true
        } else {
            false
        }
    } else {
        decode_compressed_payload(
            payload,
            0,
            &mut None,
            &ZeroJitterSequencer::new(),
            0,
            out,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ingest_arrived_packets(
    arrived: &mut [Vec<u8>],
    key: Option<&SessionKey>,
    t_ms: f64,
    now: Instant,
    usb_link: bool,
    bt_active: bool,
    configured_floor: f32,
    hal_burst_samples: usize,
    rx: &mut ClientRxState,
    counters: &mut SimCounters,
    events: &mut Vec<SimEvent>,
) -> BatchSummary {
    let mut summary = BatchSummary::default();
    let mut audio_packets_drained: u32 = 0;
    let hal_burst_sf = rx.resampler.samples_to_subframes(hal_burst_samples);
    let hal_margin_sf = hal_burst_margin_for_link(hal_burst_sf, usb_link);
    let pre_batch_latest = rx.latest_rx_seq;
    let pre_batch_audio_rx_instant = rx.last_audio_rx_instant;

    for raw in arrived.iter_mut() {
        let Ok(parsed) = ParsedPacket::parse_and_decrypt(raw, key) else {
            continue;
        };
        let is_dtx_hb = parsed.header.mode == CodecMode::SilenceHeartbeat
            || parsed.header.subframe_count == 0;
        if is_dtx_hb {
            if rx.stream_initialized
                && !rx.server_dtx_silent
                && (parsed.header.sequence.wrapping_sub(rx.latest_rx_seq) as i16) < 0
            {
                continue;
            }
            summary.was_dtx = true;
            if !rx.server_dtx_silent {
                rx.server_dtx_silent = true;
                rx.stream_initialized = false;
                rx.prebuffer_ready = false;
                rx.sequencer.reset();
                rx.opus_decoder = None;
                for slot in rx.opus_ring.iter_mut() {
                    slot.seq = None;
                    slot.from_red = false;
                }
                rx.slot_codec_mode.fill(None);
                rx.burst_fifo.clear_when_quiescent();
                rx.fifo_ts.clear();
                rx.resampler.reset_clock_controller();
                rx.clock_anchor.reset();
                rx.shadow_phase = 0.0;
                rx.consecutive_empty_ticks = 0;
                rx.scan_shield_until = None;
                rx.scan_shield_subframes = 0.0;
                rx.last_spike_instant = None;
                rx.medium_blackout_relock_until = None;
                rx.medium_blackout_relock_cooldown_until = None;
                rx.pre_blackout_scan_shield_active = false;
                rx.last_audio_rx_instant = None;
                rx.last_plc_emit_ms = None;
                rx.owd_tracker.reset();
            }
            rx.last_rx_packet_ms = Some(t_ms);
            continue;
        }

        summary.was_dtx = false;
        let base_seq = parsed.header.sequence;
        let end_seq = base_seq.wrapping_add((parsed.header.subframe_count as u16).saturating_sub(1));

        let mut just_woke_dtx = false;
        if rx.server_dtx_silent {
            rx.server_dtx_silent = false;
            rx.stream_initialized = false;
            rx.prebuffer_ready = false;
            rx.sequencer.reset();
            rx.opus_decoder = None;
            for slot in rx.opus_ring.iter_mut() {
                slot.seq = None;
                slot.from_red = false;
            }
            rx.slot_codec_mode.fill(None);
            rx.burst_fifo.clear_when_quiescent();
            rx.fifo_ts.clear();
            rx.resampler.reset_clock_controller();
            rx.clock_anchor.reset();
            rx.shadow_phase = 0.0;
            just_woke_dtx = true;
            events.push(SimEvent {
                time_ms: t_ms,
                seq: base_seq,
                kind: SimEventKind::DtxWake,
            });
        }

        if !rx.stream_initialized {
            rx.next_play_seq = base_seq;
            rx.latest_rx_seq = base_seq;
            rx.stream_initialized = true;
            rx.consecutive_empty_ticks = 0;
            rx.last_plc_emit_ms = None;
            rx.backwards_resync_candidate = None;
            if !just_woke_dtx {
                events.push(SimEvent {
                    time_ms: t_ms,
                    seq: base_seq,
                    kind: SimEventKind::StreamResync { seq_delta: 0 },
                });
            }
        } else {
            let seq_delta = base_seq.wrapping_sub(rx.next_play_seq) as i16;
            let fifo_now_sf = rx.resampler.samples_to_subframes(rx.burst_fifo.available_samples()) as i16;
            let ahead = resync_ahead_subframes(fifo_now_sf);
            let behind = resync_behind_subframes(rx.adaptive_wifi_subframes, rx.consecutive_empty_ticks);
            let backwards_out_of_window = !just_woke_dtx && seq_delta < behind;
            let mut trigger_backwards_resync = false;
            if backwards_out_of_window {
                if rx.consecutive_empty_ticks >= 40 {
                    trigger_backwards_resync = true;
                } else {
                    let next_streak = match rx.backwards_resync_candidate {
                        Some((prev_b, count))
                            if (base_seq.wrapping_sub(prev_b) as i16) > 0
                                && (base_seq.wrapping_sub(prev_b) as i16) <= 16 =>
                        {
                            count.saturating_add(1)
                        }
                        _ => 1,
                    };
                    rx.backwards_resync_candidate = Some((base_seq, next_streak));
                    let since_live_rx = rx
                        .last_audio_rx_instant
                        .map_or(Duration::MAX, |last| now.saturating_duration_since(last));
                    if next_streak >= 2 && since_live_rx >= Duration::from_millis(20) {
                        trigger_backwards_resync = true;
                    } else {
                        let dropped = parsed.header.subframe_count as u32;
                        rx.loss_window.record_late_drop(dropped);
                        counters.late_dropped_subframes += dropped as u64;
                        continue;
                    }
                }
            } else {
                rx.backwards_resync_candidate = None;
            }
            let same_wave = is_contiguous_clump_continuation(
                summary.packets,
                summary.max_end_seq,
                base_seq,
                seq_delta,
            );
            let need_resync = (needs_stream_resync(seq_delta) && seq_delta > ahead && !same_wave)
                || trigger_backwards_resync;

            if need_resync {
                counters.resync_stops += 1;
                if seq_delta > ahead {
                    counters.resync_seq_ahead += 1;
                }
                events.push(SimEvent {
                    time_ms: t_ms,
                    seq: base_seq,
                    kind: SimEventKind::StreamResync { seq_delta },
                });
                summary.packets = 0;
                rx.sequencer.reset();
                rx.opus_decoder = None;
                for slot in rx.opus_ring.iter_mut() {
                    slot.seq = None;
                    slot.from_red = false;
                }
                rx.slot_codec_mode.fill(None);
                rx.last_played_codec_mode = None;
                rx.next_play_seq = base_seq;
                rx.latest_rx_seq = base_seq;
                rx.prebuffer_ready = false;
                rx.burst_fifo.clear_when_quiescent();
                rx.fifo_ts.clear();
                rx.resampler.reset_clock_controller();
                rx.clock_anchor.reset();
                rx.shadow_phase = 0.0;
                rx.consecutive_empty_ticks = 0;
                rx.medium_blackout_relock_until = None;
                rx.pre_blackout_scan_shield_active = false;
                rx.last_audio_rx_instant = None;
                rx.last_plc_emit_ms = None;
                rx.backwards_resync_candidate = None;
                rx.owd_tracker.reset();
                rx.late_drop_tracker.reset();
            }
        }

        let pkt_is_late = (end_seq.wrapping_sub(rx.next_play_seq) as i16) < 0;
        if !pkt_is_late {
            if summary.packets == 0 {
                summary.min_seq = base_seq;
                summary.max_end_seq = end_seq;
            } else {
                if (base_seq.wrapping_sub(summary.min_seq) as i16) < 0 {
                    summary.min_seq = base_seq;
                }
                if (end_seq.wrapping_sub(summary.max_end_seq) as i16) > 0 {
                    summary.max_end_seq = end_seq;
                }
            }
            summary.packets += 1;
            summary.latest_seq = end_seq;
        }
        let pkt_is_duplicate = !pkt_is_late && {
            let base_idx = (base_seq as usize) & (RING_SLOTS - 1);
            rx.sequencer.has_primary(base_seq)
                || (rx.opus_ring[base_idx].seq == Some(base_seq)
                    && !rx.opus_ring[base_idx].from_red)
        };


        update_pkt_subframe_count(
            &mut rx.last_pkt_subframe_count,
            &mut rx.smaller_pkt_run,
            parsed.header.subframe_count,
        );

        let rx_now_us = ((t_ms * 1000.0) as u32).wrapping_add(rx.rx_ts_offset_us);
        let tx_now_us = parsed.header.tx_timestamp_us;
        rx.last_rx_packet_ms = Some(t_ms);
        rx.last_audio_rx_instant = Some(now);
        if !pkt_is_duplicate {
            audio_packets_drained = audio_packets_drained.saturating_add(1);
            if let Some(raw_delta) = rx.owd_tracker.observe(
                rx_now_us,
                tx_now_us,
                audio_packets_drained == 1,
            ) {
                summary.raw_arrival_spike_us =
                    summary.raw_arrival_spike_us.max(raw_delta.min(150_000) as f32);
                let transit_delta = raw_delta.min(50_000) as f32;
                rx.jitter_estimate_us +=
                    (transit_delta - rx.jitter_estimate_us) * (1.0 / 16.0);
            }
        }

        let opus_primary = primary_is_opus(parsed.header.mode, parsed.primary_payload);
        if !opus_primary {
            heal_packet_fec_with_modes(
                base_seq,
                rx.next_play_seq,
                parsed.fec_n1_payload,
                parsed.fec_n2_payload,
                &rx.sequencer,
                Some(&mut rx.slot_codec_mode),
            );
        }

        let mut cursor = 0usize;
        let mut pkt_max_late_sf = 0u16;
        let prim = parsed.primary_payload;
        for sub_idx in 0..(parsed.header.subframe_count as u16) {
            if cursor + 2 > prim.len() {
                break;
            }
            let sub_len = u16::from_be_bytes([prim[cursor], prim[cursor + 1]]) as usize;
            cursor += 2;
            if cursor + sub_len > prim.len() {
                break;
            }
            let s = base_seq.wrapping_add(sub_idx);
            let delta_play = s.wrapping_sub(rx.next_play_seq) as i16;
            if delta_play < 0 {
                rx.loss_window.record_late_drop(1);
                counters.late_dropped_subframes += 1;
                let late_ms = (-delta_play) as f64 * 2.5;
                if late_ms > counters.late_arrival_max_ms {
                    counters.late_arrival_max_ms = late_ms;
                }
                if let Some(late_sf) =
                    rx.late_drop_tracker.consume_missed_late_arrival(s, rx.next_play_seq)
                {
                    pkt_max_late_sf = pkt_max_late_sf.max(late_sf);
                }
                cursor += sub_len;
                continue;
            }
            if delta_play >= RING_SLOTS as i16 || rx.sequencer.has_primary(s) {
                cursor += sub_len;
                continue;
            }
            let payload = &prim[cursor..cursor + sub_len];
            if payload.first() == Some(&TAG_OPUS_RLD) && sub_len <= MAX_OPUS_SUBFRAME_BYTES {
                let ring_idx = (s as usize) & (RING_SLOTS - 1);
                let slot = &mut rx.opus_ring[ring_idx];
                if slot.seq != Some(s) || slot.from_red {
                    slot.data[..sub_len].copy_from_slice(payload);
                    slot.len = sub_len as u16;
                    slot.seq = Some(s);
                    slot.from_red = false;
                    rx.slot_codec_mode[ring_idx] = Some((s, CodecMode::OpusRld));
                    rx.sequencer.clear_slot(s);
                }
                if (s.wrapping_sub(rx.latest_rx_seq) as i16) > 0 {
                    rx.latest_rx_seq = s;
                }
                cursor += sub_len;
                continue;
            }

            let mut pcm_f32 = [0.0f32; SUBFRAME_STEREO_SAMPLES];
            if decode_non_opus_primary(parsed.header.mode, payload, &mut pcm_f32) {
                let ring_idx = (s as usize) & (RING_SLOTS - 1);
                rx.opus_ring[ring_idx].seq = None;
                rx.opus_ring[ring_idx].from_red = false;
                rx.sequencer.push_primary(s, &pcm_f32);
                let effective_mode = if parsed.header.mode == CodecMode::OpusRld {
                    CodecMode::CompressedLowDelay
                } else {
                    parsed.header.mode
                };
                rx.slot_codec_mode[ring_idx] = Some((s, effective_mode));
                if (s.wrapping_sub(rx.latest_rx_seq) as i16) > 0 {
                    rx.latest_rx_seq = s;
                }
            }
            cursor += sub_len;
        }

        let late_lift = late_drop_cushion_lift_subframes(pkt_max_late_sf, usb_link);
        if late_lift > 0.0 {
            rx.late_drop_tracker
                .credit_expand_from_late_packet(pkt_max_late_sf, usb_link);
            let late_ceiling = effective_link_ceiling(
                usb_link,
                bt_active,
                rx.last_pkt_subframe_count,
                now,
                &mut rx.scan_shield_until,
                &mut rx.scan_shield_subframes,
                hal_burst_sf,
                hal_margin_sf,
            )
            .max(rx.initial_wifi_floor);
            rx.adaptive_wifi_subframes =
                (rx.adaptive_wifi_subframes + late_lift).min(late_ceiling);
            rx.cushion_hold_until = rx
                .cushion_hold_until
                .max(now + adaptive_hold_duration(usb_link, 4_000));
        }

        if parsed.header.mode == CodecMode::OpusRld {
            for red_blob in [parsed.fec_n1_payload, parsed.fec_n2_payload] {
                if red_blob.first() == Some(&TAG_OPUS_RED) {
                    let _ = unpack_opus_red_blob(red_blob, |red_seq, red_payload| {
                        let delta = red_seq.wrapping_sub(rx.next_play_seq) as i16;
                        if delta >= 0
                            && delta < RING_SLOTS as i16
                            && !rx.sequencer.has_primary(red_seq)
                            && red_payload.len() <= MAX_OPUS_SUBFRAME_BYTES
                        {
                            let ring_idx = (red_seq as usize) & (RING_SLOTS - 1);
                            let slot = &mut rx.opus_ring[ring_idx];
                            if slot.seq != Some(red_seq) {
                                slot.data[..red_payload.len()].copy_from_slice(red_payload);
                                slot.len = red_payload.len() as u16;
                                slot.seq = Some(red_seq);
                                slot.from_red = true;
                                rx.slot_codec_mode[ring_idx] = Some((red_seq, CodecMode::OpusRld));
                            }
                        }
                    });
                }
            }
        }
    }

    if summary.packets > 0 && !summary.was_dtx {
        let bt_coex_floor = bt_coex_floor_for_link(configured_floor, bt_active);
        rx.initial_wifi_floor = wifi_floor_for_packet(bt_coex_floor, rx.last_pkt_subframe_count);
        let ceiling = effective_link_ceiling(
            usb_link,
            bt_active,
            rx.last_pkt_subframe_count,
            now,
            &mut rx.scan_shield_until,
            &mut rx.scan_shield_subframes,
            hal_burst_sf,
            hal_margin_sf,
        )
        .max(rx.initial_wifi_floor);
        let proactive_floor = ((rx.jitter_estimate_us / 2500.0) * 2.6)
            .clamp(rx.initial_wifi_floor, ceiling);
        let spike_floor = if summary.raw_arrival_spike_us >= 18_000.0 {
            spike_cushion_subframes_with_hal(
                rx.initial_wifi_floor.max(hal_burst_sf + hal_margin_sf),
                summary.raw_arrival_spike_us,
                hal_burst_sf,
                ceiling,
            )
        } else {
            rx.initial_wifi_floor
        };
        let spike_triggers_shield = !usb_link && summary.raw_arrival_spike_us >= 50_000.0;
        if spike_triggers_shield {
            let empty_equiv = ((summary.raw_arrival_spike_us / 2500.0).ceil() as u16).max(20);
            if try_arm_scan_shield(bt_active, empty_equiv, t_ms, now, rx, events) {
                rx.adaptive_wifi_subframes =
                    rx.adaptive_wifi_subframes.max(rx.scan_shield_subframes);
            }
        }
        if summary.raw_arrival_spike_us >= 18_000.0 {
            let hold_dur = spike_hold_duration(usb_link, now, &mut rx.last_spike_instant);
            rx.cushion_hold_until = rx.cushion_hold_until.max(now + hold_dur);
        }
        rx.adaptive_wifi_subframes = rx
            .adaptive_wifi_subframes
            .max(proactive_floor)
            .max(spike_floor)
            .min(ceiling.max(rx.scan_shield_subframes));

        let pre_empty = rx.consecutive_empty_ticks;
        let relock_window_active = rx.medium_blackout_relock_until.is_some_and(|u| now < u);
        if pre_empty >= 16 || relock_window_active {
            let scan_shield_active = rx.scan_shield_until.is_some_and(|u| now < u);
            let cur_target_fifo_sf = fifo_target_subframes(
                rx.adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf),
            ) as i16;
            let relock_cushion = medium_blackout_relock_cushion(
                rx.initial_wifi_floor,
                hal_burst_sf,
                hal_margin_sf,
            );
            let relock_target_sf = fifo_target_subframes(relock_cushion) as i16;
            let fifo_now_sf = rx
                .resampler
                .samples_to_subframes(rx.burst_fifo.available_samples())
                as i16;
            let ahead = resync_ahead_subframes(fifo_now_sf);
            let d_min = summary.min_seq.wrapping_sub(rx.next_play_seq) as i16;
            let d_max = summary.max_end_seq.wrapping_sub(rx.next_play_seq) as i16;
            let pre_batch_rx_silence = pre_batch_audio_rx_instant
                .map_or(Duration::ZERO, |rx_at| now.saturating_duration_since(rx_at));
            let relock_cooldown_active = rx
                .medium_blackout_relock_cooldown_until
                .is_some_and(|u| now < u);
            let medium_relock = should_relock_medium_blackout(
                pre_empty,
                pre_batch_rx_silence,
                relock_window_active,
                rx.pre_blackout_scan_shield_active,
                relock_cooldown_active,
                d_max,
                relock_target_sf,
                ahead,
            );
            let standard_jump = !medium_relock
                && should_jump_live_edge_blackout(
                    pre_empty,
                    pre_batch_latest.wrapping_sub(rx.next_play_seq) as i16,
                    d_min.max(d_max),
                    cur_target_fifo_sf,
                    ahead,
                    scan_shield_active,
                );
            if medium_relock || standard_jump {
                if medium_relock {
                    rx.scan_shield_until = None;
                    rx.scan_shield_subframes = 0.0;
                    rx.adaptive_wifi_subframes = relock_cushion;
                    rx.late_drop_tracker.reset();
                    rx.cushion_hold_until = now + adaptive_hold_duration(usb_link, 2_000);
                    rx.medium_blackout_relock_until = None;
                    rx.medium_blackout_relock_cooldown_until =
                        Some(now + MEDIUM_BLACKOUT_RELOCK_COOLDOWN);
                    rx.pre_blackout_scan_shield_active = false;
                } else if !usb_link {
                    let stall_span = pre_empty.max(d_max.max(0) as u16);
                    if try_arm_scan_shield(bt_active, stall_span, t_ms, now, rx, events) {
                        let ceil = effective_link_ceiling(
                            usb_link,
                            bt_active,
                            rx.last_pkt_subframe_count,
                            now,
                            &mut rx.scan_shield_until,
                            &mut rx.scan_shield_subframes,
                            hal_burst_sf,
                            hal_margin_sf,
                        );
                        rx.adaptive_wifi_subframes = rx
                            .adaptive_wifi_subframes
                            .max(rx.scan_shield_subframes)
                            .min(ceil);
                    }
                }
                let eff_target = fifo_target_subframes(
                    rx.adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf),
                ) as u16;
                let win_start = summary.max_end_seq.wrapping_sub(eff_target);
                let mut target = if (win_start.wrapping_sub(summary.min_seq) as i16) > 0 {
                    win_start
                } else {
                    summary.min_seq
                };
                let mut probe = target;
                loop {
                    let idx = (probe as usize) & (RING_SLOTS - 1);
                    let has_slot =
                        !rx.sequencer.is_slot_missing(probe) || rx.opus_ring[idx].seq == Some(probe);
                    if has_slot || probe == summary.max_end_seq {
                        target = probe;
                        break;
                    }
                    probe = probe.wrapping_add(1);
                }
                let skipped = target.wrapping_sub(rx.next_play_seq) as i16;
                if skipped > 0 {
                    counters.live_jumps += 1;
                    events.push(SimEvent {
                        time_ms: t_ms,
                        seq: rx.next_play_seq,
                        kind: SimEventKind::LiveJump {
                            skipped_subframes: skipped,
                        },
                    });
                    clear_skipped_playhead_slots(
                        rx.next_play_seq,
                        target,
                        &rx.sequencer,
                        &mut rx.opus_ring,
                        &mut rx.slot_codec_mode,
                        &mut rx.opus_decoder,
                    );
                    rx.next_play_seq = target;
                    rx.sequencer.arm_declick();
                    rx.consecutive_empty_ticks = 0;
                    rx.medium_blackout_relock_until = None;
                    rx.pre_blackout_scan_shield_active = false;
                    rx.late_drop_tracker.reset();
                    rx.last_plc_emit_ms = None;
                    rx.resampler.reset_clock_window();
                }
            }
        }
    }
    summary
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn refill_rx_fifo(
    t_ms: f64,
    now: Instant,
    usb_link: bool,
    bt_active: bool,
    hal_burst_samples: usize,
    subframe_cap_ts: &[f64],
    subframe_lookahead_ms: &[f64],
    rx: &mut ClientRxState,
    counters: &mut SimCounters,
    events: &mut Vec<SimEvent>,
) {
    let hal_burst_sf = rx.resampler.samples_to_subframes(hal_burst_samples);
    let hal_margin_sf = hal_burst_margin_for_link(hal_burst_sf, usb_link);
    let cur_underruns = rx.ring_underruns;
    let unready = !rx.stream_initialized || !rx.prebuffer_ready || rx.server_dtx_silent;
    let underrun_delta = if unready {
        0
    } else {
        cur_underruns.wrapping_sub(rx.last_observed_ring_underruns)
    };
    rx.last_observed_ring_underruns = cur_underruns;
    if underrun_delta > 0 {
        let ceil = effective_link_ceiling(
            usb_link,
            bt_active,
            rx.last_pkt_subframe_count,
            now,
            &mut rx.scan_shield_until,
            &mut rx.scan_shield_subframes,
            hal_burst_sf,
            hal_margin_sf,
        )
        .max(rx.initial_wifi_floor);
        let growth_base = rx.adaptive_wifi_subframes.max(hal_burst_sf + hal_margin_sf);
        rx.adaptive_wifi_subframes = (growth_base + 2.0).min(ceil);
        rx.cushion_hold_until = now + adaptive_hold_duration(usb_link, 6_000);
    }

    let relock_cap_active = rx.medium_blackout_relock_until.is_some_and(|u| now < u);
    let effective_adaptive = if relock_cap_active {
        rx.adaptive_wifi_subframes.min(medium_blackout_relock_cushion(
            rx.initial_wifi_floor,
            hal_burst_sf,
            hal_margin_sf,
        ))
    } else {
        rx.adaptive_wifi_subframes
    };
    let base_target = if rx.gaming_mode_hard_lock {
        gaming_base_target_subframes(rx.last_pkt_subframe_count, rx.jitter_estimate_us)
            .max(hal_burst_sf + hal_margin_sf)
    } else {
        effective_adaptive.max(hal_burst_sf + hal_margin_sf)
    };
    let base_fifo_subframes = fifo_target_subframes(base_target);
    if base_fifo_subframes + 2 <= rx.prev_clock_target_subframes {
        rx.resampler.reset_clock_window();
    }
    rx.prev_clock_target_subframes = base_fifo_subframes;

    if rx.stream_initialized && !rx.server_dtx_silent && !rx.prebuffer_ready {
        let net_now =
            (rx.latest_rx_seq.wrapping_add(1).wrapping_sub(rx.next_play_seq) as i16).max(0) as f32;
        let fifo_now = rx.resampler.samples_to_subframes(rx.burst_fifo.available_samples());
        let base_floor_sf =
            fifo_target_subframes(rx.initial_wifi_floor.max(hal_burst_sf + hal_margin_sf));
        let prebuf_gate = (base_floor_sf.min(12)) as f32;
        if net_now + fifo_now >= prebuf_gate {
            rx.prebuffer_ready = true;
            rx.last_observed_ring_underruns = rx.ring_underruns;
            rx.sequencer.arm_fade_in();
        }
    }

    let one_subframe_samples = rx.resampler.subframes_to_samples(1);
    let fifo_capacity = rx
        .burst_fifo
        .capacity_samples()
        .saturating_sub(one_subframe_samples.saturating_add(16).max(2));
    let fifo_watermark = rx
        .resampler
        .subframes_to_samples(base_fifo_subframes)
        .max(hal_burst_samples + one_subframe_samples * (hal_margin_sf as usize))
        .min(fifo_capacity);
    let link_jittering = is_link_jittering(
        rx.adaptive_wifi_subframes,
        rx.initial_wifi_floor,
        hal_burst_sf,
        hal_margin_sf,
    );
    let plc_emergency_watermark = plc_emergency_watermark_samples(
        rx.resampler
            .subframes_to_samples(PLC_EMERGENCY_WATERMARK_SUBFRAMES),
        hal_burst_samples,
        one_subframe_samples,
        fifo_watermark,
        rx.consecutive_empty_ticks,
        link_jittering,
    );
    counters.final_target_buffer_ms = (base_fifo_subframes as f64) * 2.5;

    if rx.stream_initialized && rx.prebuffer_ready {
        let fifo_sf = rx
            .resampler
            .samples_to_subframes(rx.burst_fifo.available_samples());
        let mut net_sf =
            (rx.latest_rx_seq.wrapping_add(1).wrapping_sub(rx.next_play_seq) as i16).max(0) as f32;
        let old_play = rx.next_play_seq;
        let effective_trim_target =
            base_target.max(rx.resampler.samples_to_subframes(fifo_watermark));
        let trimmed_now = if let Some(deadline) = rx.clean_recovery_trim_until {
            if fifo_sf <= effective_trim_target + 1.0 || now >= deadline {
                rx.clean_recovery_trim_until = None;
                trim_clean_recovery_backlog_with_hal(
                    rx.latest_rx_seq,
                    &mut rx.next_play_seq,
                    &mut net_sf,
                    fifo_sf,
                    effective_trim_target,
                    rx.last_pkt_subframe_count,
                )
            } else {
                false
            }
        } else {
            trim_post_stall_backlog_with_hal(
                rx.latest_rx_seq,
                &mut rx.next_play_seq,
                &mut net_sf,
                fifo_sf,
                effective_trim_target,
                rx.last_pkt_subframe_count,
                hal_burst_sf,
            )
        };
        if trimmed_now {
            counters.backlog_trims += 1;
            rx.resampler.reset_clock_window();
            let skipped = rx.next_play_seq.wrapping_sub(old_play) as i16;
            events.push(SimEvent {
                time_ms: t_ms,
                seq: old_play,
                kind: SimEventKind::BacklogTrim {
                    skipped_subframes: skipped,
                    fifo_sf,
                },
            });
            clear_skipped_playhead_slots(
                old_play,
                rx.next_play_seq,
                &rx.sequencer,
                &mut rx.opus_ring,
                &mut rx.slot_codec_mode,
                &mut rx.opus_decoder,
            );
            rx.sequencer.arm_declick();
        }
    }

    let mut resampled_out = [0.0f32; 4096];
    while rx.stream_initialized
        && rx.prebuffer_ready
        && rx.burst_fifo.available_samples() < fifo_watermark
        && rx
            .burst_fifo
            .capacity_samples()
            .saturating_sub(rx.burst_fifo.available_samples())
            >= one_subframe_samples + 32
    {
        let missing_delta = rx.latest_rx_seq.wrapping_sub(rx.next_play_seq) as i16;
        let in_flight_wait =
            in_flight_wait_for_cushion(rx.last_pkt_subframe_count, rx.adaptive_wifi_subframes);
        let opus_slot_idx = (rx.next_play_seq as usize) & (RING_SLOTS - 1);
        let has_opus_slot = rx.opus_ring[opus_slot_idx].seq == Some(rx.next_play_seq);
        let hold_opus_red = has_opus_slot
            && rx.opus_ring[opus_slot_idx].from_red
            && rx.owd_tracker.last_owd_gradient_ms_x10() <= 20;
        let has_primary_slot =
            rx.sequencer.has_primary(rx.next_play_seq) || (has_opus_slot && !hold_opus_red);
        let slot_missing = rx.sequencer.is_slot_missing(rx.next_play_seq) && !has_opus_slot;
        let live_edge_miss = slot_missing && missing_delta < 0;
        let plc_pace_ok = rx
            .last_plc_emit_ms
            .map(|prev| t_ms - prev >= 2.5 - 1e-6)
            .unwrap_or(true);
        if !plc_pace_ok && live_edge_miss {
            break;
        }
        if should_hold_missing_slot(
            !has_primary_slot,
            rx.burst_fifo.available_samples(),
            plc_emergency_watermark,
            missing_delta,
            in_flight_wait,
        ) {
            break;
        }

        let popped_seq = rx.next_play_seq;
        let play_slot_mode = if has_opus_slot {
            Some(CodecMode::OpusRld)
        } else if !slot_missing {
            match rx.slot_codec_mode[opus_slot_idx] {
                Some((seq_tag, mode)) if seq_tag == rx.next_play_seq => Some(mode),
                _ => rx.last_played_codec_mode,
            }
        } else {
            None
        };
        if detect_playhead_codec_switch(&mut rx.last_played_codec_mode, play_slot_mode) {
            rx.sequencer.arm_declick();
        }

        let mut raw_subframe = [0.0f32; SUBFRAME_STEREO_SAMPLES];
        let mut played_from_red = false;
        let status = if has_opus_slot {
            let slot = &mut rx.opus_ring[opus_slot_idx];
            let len = slot.len as usize;
            let from_red = slot.from_red;
            slot.seq = None;
            if rx.opus_decoder.is_none() {
                rx.opus_decoder = OpusStreamDecoder::new();
            }
            let mut decoded_ok = rx
                .opus_decoder
                .as_mut()
                .map(|d| {
                    d.decode_subframe_at_seq(rx.next_play_seq, &slot.data[..len], &mut raw_subframe)
                })
                .unwrap_or(false);
            if decoded_ok
                && rx.consecutive_empty_ticks > 0
                && opus_post_plc_rail_blowup(&raw_subframe)
            {
                if let Some(d) = rx.opus_decoder.as_mut() {
                    let _ = d.reset();
                    decoded_ok = d.decode_subframe_at_seq(
                        rx.next_play_seq,
                        &slot.data[..len],
                        &mut raw_subframe,
                    );
                    if decoded_ok && opus_post_plc_rail_blowup(&raw_subframe) {
                        let _ = d.reset();
                        decoded_ok = false;
                    }
                    if decoded_ok {
                        rx.sequencer.arm_declick();
                    }
                }
            }
            if decoded_ok {
                played_from_red = from_red;
                rx.sequencer.finalize_external_frame(&mut raw_subframe, false);
                STATUS_PRIMARY_LOSSLESS
            } else {
                rx.sequencer.pop_next(rx.next_play_seq, &mut raw_subframe)
            }
        } else if rx.sequencer.is_slot_missing(rx.next_play_seq)
            && rx.last_played_codec_mode == Some(CodecMode::OpusRld)
            && rx.opus_decoder.is_some()
            && should_advance_client_playhead(STATUS_EMPTY, rx.latest_rx_seq, rx.next_play_seq)
        {
            if rx
                .opus_decoder
                .as_mut()
                .map(|d| d.decode_plc(rx.next_play_seq, &mut raw_subframe))
                .unwrap_or(false)
            {
                rx.sequencer.finalize_external_frame(&mut raw_subframe, true);
                STATUS_EMPTY
            } else {
                rx.sequencer.pop_next(rx.next_play_seq, &mut raw_subframe)
            }
        } else {
            let fifo_sf_now =
                rx.resampler.samples_to_subframes(rx.burst_fifo.available_samples());
            let plc_probe_seq = rx.next_play_seq.wrapping_add(128);
            let expand_hold = !usb_link
                && !has_primary_slot
                && !slot_missing
                && plc_pace_ok
                && missing_delta < in_flight_wait
                && rx.sequencer.is_slot_missing(plc_probe_seq)
                && rx
                    .late_drop_tracker
                    .take_expand_step(fifo_sf_now, rx.adaptive_wifi_subframes);
            if expand_hold {
                rx.sequencer.pop_next(plc_probe_seq, &mut raw_subframe);
                rx.opus_decoder = None;
                u32::MAX
            } else {
                let st = rx.sequencer.pop_next(rx.next_play_seq, &mut raw_subframe);
                if st != STATUS_EMPTY {
                    rx.opus_decoder = None;
                }
                st
            }
        };

        let mut was_live_edge = false;
        match status {
            STATUS_PRIMARY_LOSSLESS | STATUS_HEALED_BY_FEC => {
                let played_seq = rx.next_play_seq;
                if rx.consecutive_empty_ticks > 0 {
                    rx.resampler.reset_clock_window();
                }
                rx.next_play_seq = rx.next_play_seq.wrapping_add(1);
                rx.consecutive_empty_ticks = 0;
                rx.pre_blackout_scan_shield_active = false;
                rx.last_plc_emit_ms = None;
                let healed = status == STATUS_HEALED_BY_FEC || played_from_red;
                if healed {
                    rx.late_drop_tracker.record_played_concealed(played_seq);
                } else {
                    rx.late_drop_tracker.record_played_primary(played_seq);
                }
                if healed {
                    rx.loss_window.record_fec();
                    rx.consecutive_fec_heals = rx.consecutive_fec_heals.saturating_add(1);
                    let elev = rx.loss_window.last_permille() > ADAPTIVE_DECAY_MAX_FEC_PERMILLE;
                    let ceil = effective_link_ceiling(
                        usb_link,
                        bt_active,
                        rx.last_pkt_subframe_count,
                        now,
                        &mut rx.scan_shield_until,
                        &mut rx.scan_shield_subframes,
                        hal_burst_sf,
                        hal_margin_sf,
                    )
                    .max(rx.initial_wifi_floor);
                    if rx.consecutive_fec_heals >= 2 || elev {
                        rx.adaptive_wifi_subframes =
                            (rx.adaptive_wifi_subframes + 0.45).min(ceil);
                        rx.cushion_hold_until = now + adaptive_hold_duration(usb_link, 6_000);
                    } else {
                        rx.adaptive_wifi_subframes =
                            (rx.adaptive_wifi_subframes + 0.15).min(ceil);
                    }
                    counters.fec_healed_frames += 1;
                    counters.red_healed_count += 1;
                } else {
                    rx.consecutive_fec_heals = 0;
                    rx.loss_window.record_primary();
                    counters.primary_frames += 1;
                }
            }
            STATUS_EMPTY => {
                if should_advance_client_playhead(STATUS_EMPTY, rx.latest_rx_seq, rx.next_play_seq)
                {
                    rx.late_drop_tracker.record_played_concealed(rx.next_play_seq);
                    rx.next_play_seq = rx.next_play_seq.wrapping_add(1);
                } else {
                    was_live_edge = true;
                }
                rx.consecutive_empty_ticks = rx.consecutive_empty_ticks.saturating_add(1);
                counters.max_consecutive_plc =
                    counters.max_consecutive_plc.max(rx.consecutive_empty_ticks);
                rx.last_plc_emit_ms = if was_live_edge { Some(t_ms) } else { None };
                rx.loss_window.record_plc();
                rx.cushion_hold_until = now + adaptive_hold_duration(usb_link, 4_000);
                if rx.consecutive_empty_ticks == 1 {
                    rx.pre_blackout_scan_shield_active =
                        rx.scan_shield_until.is_some_and(|u| now < u);
                }
                let rx_silence = rx
                    .last_audio_rx_instant
                    .map_or(Duration::ZERO, |rx_at| now.saturating_duration_since(rx_at));
                let relock_cooldown_active = rx
                    .medium_blackout_relock_cooldown_until
                    .is_some_and(|u| now < u);
                if should_arm_medium_blackout_relock(
                    rx.consecutive_empty_ticks,
                    rx_silence,
                    rx.pre_blackout_scan_shield_active,
                    relock_cooldown_active,
                ) {
                    rx.medium_blackout_relock_until = Some(now + MEDIUM_BLACKOUT_RELOCK_WINDOW);
                }
                let shield_armed = if usb_link {
                    false
                } else {
                    try_arm_scan_shield(
                        bt_active,
                        rx.consecutive_empty_ticks,
                        t_ms,
                        now,
                        rx,
                        events,
                    )
                };
                let ceil = effective_link_ceiling(
                    usb_link,
                    bt_active,
                    rx.last_pkt_subframe_count,
                    now,
                    &mut rx.scan_shield_until,
                    &mut rx.scan_shield_subframes,
                    hal_burst_sf,
                    hal_margin_sf,
                )
                .max(rx.initial_wifi_floor);
                rx.adaptive_wifi_subframes = if shield_armed {
                    rx.adaptive_wifi_subframes
                        .max(rx.scan_shield_subframes)
                        .min(ceil)
                } else {
                    let step = if rx.consecutive_empty_ticks >= 4 {
                        1.0
                    } else {
                        0.45
                    };
                    (rx.adaptive_wifi_subframes + step).min(ceil)
                };
                counters.plc_frames += 1;
                if was_live_edge {
                    counters.plc_live_frames += 1;
                } else {
                    counters.plc_gap_frames += 1;
                }

                if rx.consecutive_empty_ticks >= 400 {
                    let empty_ticks = rx.consecutive_empty_ticks;
                    counters.resync_stops += 1;
                    counters.resync_plc_400 += 1;
                    events.push(SimEvent {
                        time_ms: t_ms,
                        seq: rx.next_play_seq,
                        kind: SimEventKind::PlcBurstResync {
                            consecutive_plc: empty_ticks,
                        },
                    });
                    reset_on_plc_burst_resync(
                        &rx.telemetry,
                        &mut rx.sequencer,
                        &rx.burst_fifo,
                        &mut rx.resampler,
                        &mut rx.clock_anchor,
                        &mut rx.opus_decoder,
                        &mut rx.opus_ring,
                        &mut rx.slot_codec_mode,
                    );
                    rx.stream_initialized = false;
                    rx.prebuffer_ready = false;
                    rx.consecutive_empty_ticks = 0;
                    rx.medium_blackout_relock_until = None;
                    rx.pre_blackout_scan_shield_active = false;
                    rx.last_audio_rx_instant = None;
                    rx.last_plc_emit_ms = None;
                    rx.last_played_codec_mode = None;
                    rx.fifo_ts.clear();
                    rx.shadow_phase = 0.0;
                    break;
                }
            }
            u32::MAX => {
                rx.last_plc_emit_ms = Some(t_ms);
            }
            _ => {}
        }

        rx.limiter.process_in_place(&mut raw_subframe);
        let resamp_in_frames = SUBFRAME_FRAMES;
        let out_frames_n = rx.resampler.process(&raw_subframe, &mut resampled_out);
        if out_frames_n > 0 {
            soft_limit_post_resample(&mut resampled_out[..out_frames_n * 2]);
            let ratio_f = rx.resampler.ratio / rx.resampler.base_ratio;
            let base_ts_opt = if status == STATUS_EMPTY {
                None
            } else {
                Some(
                    subframe_cap_ts[popped_seq as usize]
                        - subframe_lookahead_ms[popped_seq as usize],
                )
            };
            let phase_start = rx.shadow_phase;
            let step = (resamp_in_frames as f64) * ratio_f / (out_frames_n as f64);
            let pushed_samples = rx.burst_fifo.push_samples(&resampled_out[..out_frames_n * 2]);
            let pushed_frames = pushed_samples / 2;
            for f in 0..pushed_frames {
                let in_pos = phase_start + (f as f64) * step;
                let frame_ts = base_ts_opt.map(|ts| {
                    let frac = (in_pos / (SUBFRAME_FRAMES as f64)).clamp(0.0, 2.0);
                    ts - (2.5 - frac * 2.5)
                });
                rx.fifo_ts.push_back(frame_ts);
            }
            rx.shadow_phase =
                (phase_start + (out_frames_n as f64) * step - (resamp_in_frames as f64))
                    .clamp(0.0, 1.0);
        }
    }
}

pub(crate) fn step_rx_clock_sample(
    rx: &mut ClientRxState,
    hal_burst_sf_fixed: f32,
    hal_margin_sf_fixed: f32,
) {
    if rx.stream_initialized && rx.prebuffer_ready && !rx.server_dtx_silent {
        let net_subframes =
            (rx.latest_rx_seq.wrapping_add(1).wrapping_sub(rx.next_play_seq) as i16).max(0) as f32;
        let fifo_subframes =
            rx.resampler.samples_to_subframes(rx.burst_fifo.available_samples());
        let cur_base = rx
            .initial_wifi_floor
            .max(hal_burst_sf_fixed + hal_margin_sf_fixed);
        let cur_target = if rx.gaming_mode_hard_lock {
            gaming_base_target_subframes(rx.last_pkt_subframe_count, rx.jitter_estimate_us)
                .max(hal_burst_sf_fixed + hal_margin_sf_fixed)
        } else {
            rx.adaptive_wifi_subframes
                .max(hal_burst_sf_fixed + hal_margin_sf_fixed)
        };
        let bundle_mean_sf = (rx.last_pkt_subframe_count.saturating_sub(1) as f32) * 0.5;
        let base_wm_sf = fifo_target_subframes(cur_base) as f32;
        let base_setpoint = (base_wm_sf - 0.5 * hal_burst_sf_fixed + bundle_mean_sf).max(1.0);
        let cur_wm_sf = fifo_target_subframes(cur_target) as f32;
        if rx.clock_pause_tracker.should_pause(
            fifo_subframes,
            cur_wm_sf,
            net_subframes,
            rx.last_pkt_subframe_count,
            rx.consecutive_empty_ticks > 0,
        ) {
            rx.resampler.reset_clock_window();
            return;
        }
        let raw_setpoint = (cur_wm_sf - 0.5 * hal_burst_sf_fixed + bundle_mean_sf).max(1.0);
        let obs = clock_loop_observation(net_subframes, fifo_subframes);
        rx.resampler.set_low_jitter_fast_acq(
            rx.jitter_estimate_us < 2000.0 && rx.consecutive_empty_ticks == 0,
        );
        if let Some(target_sp) = rx.clock_anchor.update(
            ClockAnchorSample {
                obs,
                raw_setpoint,
                base_setpoint,
                wm_sf: cur_wm_sf,
                hal_burst_sf: hal_burst_sf_fixed,
                pkt_subframes: rx.last_pkt_subframe_count,
            },
            &mut rx.resampler,
        ) {
            rx.resampler.update_clock_loop(obs, target_sp);
        }
    }
}

pub(crate) fn step_rx_feedback_window(
    rx: &mut ClientRxState,
    now: Instant,
    usb_link: bool,
    bt_active: bool,
    configured_floor: f32,
) -> u16 {
    let raw = rx.loss_window.close();
    rx.owd_tracker.close_window();
    if rx.server_dtx_silent {
        rx.scan_shield_until = None;
        rx.scan_shield_subframes = 0.0;
    } else if !usb_link && rx.prebuffer_ready {
        decay_expired_scan_shield(
            bt_active,
            rx.last_pkt_subframe_count,
            now,
            &mut rx.scan_shield_until,
            &mut rx.scan_shield_subframes,
            SCAN_SHIELD_DECAY_STEP_SUBFRAMES,
        );
    }
    if raw > ADAPTIVE_DECAY_MAX_FEC_PERMILLE {
        rx.cushion_hold_until = now + adaptive_hold_duration(usb_link, 6_000);
        rx.clean_recovery_windows = 0;
    } else if !rx.server_dtx_silent && rx.prebuffer_ready && now >= rx.cushion_hold_until {
        if raw == 0 && rx.consecutive_empty_ticks == 0 {
            rx.clean_recovery_windows = rx.clean_recovery_windows.saturating_add(1);
        } else {
            rx.clean_recovery_windows = 0;
        }
        let bt_floor = bt_coex_floor_for_link(configured_floor, bt_active);
        let floor = wifi_floor_for_packet(bt_floor, rx.last_pkt_subframe_count);
        let (next_adaptive, consolidate_trim) = decay_adaptive_cushion_synced(
            rx.adaptive_wifi_subframes,
            floor,
            raw,
            usb_link,
            rx.scan_shield_subframes,
            rx.clean_recovery_windows,
        );
        rx.adaptive_wifi_subframes = next_adaptive;
        if consolidate_trim {
            rx.clean_recovery_trim_until = Some(now + Duration::from_millis(400));
        }
    } else {
        rx.clean_recovery_windows = 0;
    }
    raw
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_rx_hal_output(
    rx: &mut ClientRxState,
    hal_end_ms: f64,
    hal_frames: usize,
    hal_period_ms: f64,
    out_rate_hz: u32,
    hal_out: &mut [f32],
    counters: &mut SimCounters,
    out_frames: &mut Vec<(f32, f32, f64, Option<f64>)>,
    latencies_ms: &mut Vec<f64>,
) {
    let hal_burst_samples = hal_frames * 2;
    let dt_out_ms = 1000.0 / (out_rate_hz as f64);
    let avail_samples = rx.burst_fifo.available_samples();
    if rx.prebuffer_ready && avail_samples > 0 && avail_samples < hal_burst_samples {
        counters.partial_xruns += 1;
        if hal_end_ms >= 1_500.0 {
            counters.cushion_headroom_min_ms = 0.0;
        }
        rx.ring_underruns += 1;
        let partial_frames = avail_samples / 2;
        let _ = rx
            .burst_fifo
            .pop_exact_or_dither(hal_out, &mut rx.dither_rng);
        for f in 0..partial_frames {
            let ts_opt = rx.fifo_ts.pop_front().flatten();
            let out_t = hal_end_ms - ((hal_frames - 1 - f) as f64) * dt_out_ms;
            out_frames.push((hal_out[f * 2], hal_out[f * 2 + 1], out_t, ts_opt));
            if let Some(src_t) = ts_opt {
                latencies_ms.push((out_t - src_t).max(0.0));
            }
        }
        for f in partial_frames..hal_frames {
            let out_t = hal_end_ms - ((hal_frames - 1 - f) as f64) * dt_out_ms;
            out_frames.push((hal_out[f * 2], hal_out[f * 2 + 1], out_t, None));
        }
    } else {
        let ok = rx.prebuffer_ready
            && rx
                .burst_fifo
                .pop_exact_or_dither(hal_out, &mut rx.dither_rng);
        if !ok {
            if rx.prebuffer_ready {
                counters.xruns += 1;
                if hal_end_ms >= 1_500.0 {
                    counters.cushion_headroom_min_ms = 0.0;
                }
                rx.ring_underruns += 1;
            }
            for f in 0..hal_frames {
                let out_t = hal_end_ms - ((hal_frames - 1 - f) as f64) * dt_out_ms;
                out_frames.push((0.0, 0.0, out_t, None));
            }
        } else {
            if hal_end_ms >= 1_500.0 {
                let fifo_post_ms = (rx.burst_fifo.available_samples() as f64 / 2.0) * dt_out_ms;
                let net_post_ms = (rx
                    .latest_rx_seq
                    .wrapping_add(1)
                    .wrapping_sub(rx.next_play_seq) as i16)
                    .max(0) as f64
                    * 2.5;
                let tot_post = fifo_post_ms + net_post_ms;
                if tot_post < counters.post_hal_min_buf_ms {
                    counters.post_hal_min_buf_ms = tot_post;
                }
                if tot_post < counters.cushion_headroom_min_ms {
                    counters.cushion_headroom_min_ms = tot_post;
                }
                if tot_post < hal_period_ms {
                    counters.post_hal_below_burst += 1;
                }
            }
            for f in 0..hal_frames {
                let ts_opt = rx.fifo_ts.pop_front().flatten();
                let out_t = hal_end_ms - ((hal_frames - 1 - f) as f64) * dt_out_ms;
                out_frames.push((hal_out[f * 2], hal_out[f * 2 + 1], out_t, ts_opt));
                if let Some(src_t) = ts_opt {
                    latencies_ms.push((out_t - src_t).max(0.0));
                }
            }
        }
    }
}

/// Deterministic delayed uplink queue modeling client -> host control feedback
/// (`ASULCTR3`) transport latency without perturbing the downlink channel RNG.
#[derive(Clone, Copy)]
struct UplinkFeedbackSample {
    raw_permille: u16,
    true_loss_permille: u16,
    late_drop_permille: u16,
    jitter_p95_us: u16,
    owd_gradient_ms_x10: i16,
}

struct UplinkFeedbackQueue {
    rng: Rng,
    min_delay_ms: f64,
    max_delay_ms: f64,
    in_flight: Vec<(f64, UplinkFeedbackSample)>,
}

impl UplinkFeedbackQueue {
    fn new(min_delay_ms: f64, max_delay_ms: f64) -> Self {
        let lo = min_delay_ms.max(0.0);
        let hi = max_delay_ms.max(lo);
        Self {
            rng: Rng::new(0xFB00_0001_A5E1_1101),
            min_delay_ms: lo,
            max_delay_ms: hi,
            in_flight: Vec::with_capacity(8),
        }
    }

    fn enqueue(&mut self, now_ms: f64, sample: UplinkFeedbackSample) {
        let span = self.max_delay_ms - self.min_delay_ms;
        let delay = self.min_delay_ms + span * self.rng.next_f64();
        self.in_flight.push((now_ms + delay, sample));
    }

    fn next_arr_ms(&self) -> f64 {
        self.in_flight
            .iter()
            .map(|(arr, _)| *arr)
            .fold(f64::MAX, f64::min)
    }

    fn pop_ready(&mut self, now_ms: f64) -> Option<UplinkFeedbackSample> {
        let mut best_idx: Option<usize> = None;
        let mut best_arr = f64::MAX;
        for (i, &(arr, _)) in self.in_flight.iter().enumerate() {
            if arr <= now_ms + 1e-9 && arr < best_arr {
                best_arr = arr;
                best_idx = Some(i);
            }
        }
        best_idx.map(|i| self.in_flight.swap_remove(i).1)
    }
}

/// Run a full closed-loop deterministic simulation against production TX & RX
/// components and return audio quality, latency, counter, WAV buffer, and event data.
pub fn run_sim(config: &SimConfig) -> SimOutcome {
    let t0 = Instant::now();
    let sim_now = |ms: f64| t0 + Duration::from_secs_f64(ms.max(0.0) / 1000.0);

    let key = config.encrypted.then(|| SessionKey::from_pin("4829"));
    let is_usb = config.transport.is_usb();
    let target_buffer_subframes: f32 = if is_usb { 2.0 } else { 3.5 };
    let usb_link = is_usb_link(target_buffer_subframes);
    let configured_floor = configured_wifi_floor(target_buffer_subframes);
    let bt_active = !usb_link && config.bt_coex;
    let use_smart_dtx = config.smart_dtx || config.transport.uses_smart_dtx();

    let mut host = HostTxState::new(config, t0);
    let mut net = NetworkChannel::new(config.transport, bt_active);
    let mut rx = ClientRxState::new(config.out_rate_hz, target_buffer_subframes, bt_active, t0);
    rx.gaming_mode_hard_lock = config.stream_preset.enables_gaming_lock();
    if config.tx_timestamp_offset_us != 0 {
        // Offset RX by -1.5 s relative to TX so TX and RX wrap u32::MAX at distinct times.
        rx.rx_ts_offset_us = config.tx_timestamp_offset_us.wrapping_sub(1_500_000);
    }
    let (fb_min_ms, fb_max_ms) = match config.uplink_feedback_delay_ms {
        Some((lo, hi)) => (lo, hi),
        None if is_usb => (0.5, 1.5),
        None => (5.0, 15.0),
    };
    let mut uplink_fb = UplinkFeedbackQueue::new(fb_min_ms, fb_max_ms);

    let cap_frames = ((config.cap_period_ms * config.cap_rate_hz as f64) / 1000.0)
        .round()
        .max(1.0) as usize;
    let cap_period_host_ms = ((cap_frames as f64) * 1000.0 / config.cap_rate_hz as f64)
        / (1.0 + (config.drift_ppm as f64) * 1e-6);
    let mut next_cap_ms = cap_period_host_ms;

    let hal_frames = ((config.hal_period_ms * config.out_rate_hz as f64) / 1000.0)
        .round()
        .max(1.0) as usize;
    let hal_period_ms = hal_frames as f64 * 1000.0 / config.out_rate_hz as f64;
    let hal_burst_samples = hal_frames * 2;
    let hal_burst_sf_fixed = rx.resampler.samples_to_subframes(hal_burst_samples);
    let hal_margin_sf_fixed = hal_burst_margin_for_link(hal_burst_sf_fixed, usb_link);
    let mut next_hal_ms = hal_period_ms;
    let mut next_rx_poll_ms = 1.0f64;
    let mut next_clock_sample_ms = 2.5f64;
    let mut next_feedback_ms = 500.0f64;

    let mut host_cap_in = vec![0.0f32; cap_frames * 2];
    let mut host_resamp_out = vec![0.0f32; (cap_frames * 2 + 256) * 2];
    let mut hal_out = vec![0.0f32; hal_frames * 2];

    let mut counters = SimCounters {
        post_hal_min_buf_ms: f64::MAX,
        cushion_headroom_min_ms: f64::MAX,
        ..Default::default()
    };
    let mut target_buf_samples: Vec<f64> = Vec::with_capacity(8192);
    let mut events: Vec<SimEvent> = Vec::new();

    let expected_total_out_frames = (config.duration_sec * config.out_rate_hz as f64) as usize;
    let mut out_frames: Vec<(f32, f32, f64, Option<f64>)> =
        Vec::with_capacity(expected_total_out_frames + hal_frames);
    let mut latencies_ms: Vec<f64> =
        Vec::with_capacity(expected_total_out_frames / hal_frames + 16);

    let end_ms = config.duration_sec * 1000.0;
    let mut t_ms = 0.0f64;
    let mut total_cap_frames_generated: u64 = 0;
    let mut track_pause_stage: u8 = 0;

    while t_ms < end_ms {
        let next_arr_ms = net.next_arr_ms();
        t_ms = next_cap_ms
            .min(host.next_tx_wake_ms)
            .min(net.next_usb_flush_ms)
            .min(next_arr_ms)
            .min(next_rx_poll_ms)
            .min(next_clock_sample_ms)
            .min(next_hal_ms)
            .min(next_feedback_ms)
            .min(uplink_fb.next_arr_ms());
        if t_ms >= end_ms {
            break;
        }
        let now = sim_now(t_ms);

        // 1. Host Capture
        if (t_ms - next_cap_ms).abs() < 1e-9 {
            if config.transport == TransportMode::WifiTrackSwitchShortGap {
                let pause_ms = match track_pause_stage {
                    0 if t_ms >= 2_500.0 => Some(40.0),
                    1 if t_ms >= 5_000.0 => Some(150.0),
                    2 if t_ms >= 7_500.0 => Some(800.0),
                    _ => None,
                };
                if let Some(p_ms) = pause_ms {
                    track_pause_stage += 1;
                    let skipped_frames =
                        ((p_ms * config.cap_rate_hz as f64) / 1000.0).round() as u64;
                    total_cap_frames_generated += skipped_frames;
                    next_cap_ms += p_ms;
                    continue;
                }
            }
            for i in 0..cap_frames {
                let sample_t_sec =
                    ((total_cap_frames_generated + i as u64) as f64) / (config.cap_rate_hz as f64);
                let (l, r) = sample_at(config.signal, sample_t_sec, config.duration_sec);
                host_cap_in[i * 2] = l;
                host_cap_in[i * 2 + 1] = r;
            }
            let cap_end_ms = t_ms;
            let n_out = host.resampler.process(&host_cap_in, &mut host_resamp_out);
            let pushed = host.ring.push_samples(&host_resamp_out[..n_out * 2]);
            let pushed_frames = pushed / 2;
            let dt_host_out = 1000.0 / (SAMPLE_RATE as f64);
            for f in 0..pushed_frames {
                let ts = cap_end_ms - ((pushed_frames - 1 - f) as f64) * dt_host_out;
                host.ts_queue.push_back(ts);
            }
            if pushed < n_out * 2 {
                counters.host_drops += 1;
            }
            if host.ring.available_samples() > SUBFRAME_STEREO_SAMPLES * 24 {
                let avail_sf = host.ring.available_samples() / SUBFRAME_STEREO_SAMPLES;
                if avail_sf > 16 {
                    let drop_sf = avail_sf - 4;
                    let mut d = [0.0f32; SUBFRAME_STEREO_SAMPLES];
                    let mut dummy = 1u32;
                    for _ in 0..drop_sf {
                        let _ = host.ring.pop_exact_or_dither(&mut d, &mut dummy);
                        for _ in 0..SUBFRAME_FRAMES {
                            let _ = host.ts_queue.pop_front();
                        }
                    }
                    host.apply_overflow_fade_in = true;
                }
            }
            total_cap_frames_generated += cap_frames as u64;
            next_cap_ms += cap_period_host_ms;

            if host.next_tx_wake_ms == f64::MAX {
                host.next_tx_wake_ms = t_ms.max(host.tx_busy_until_ms);
            }
        }

        // 2. Host TX
        if (t_ms - host.next_tx_wake_ms).abs() < 1e-9 {
            if config.transport == TransportMode::WifiRoamHostRestart
                && t_ms >= 5_350.0
                && !host.roam_restart_done
            {
                host.roam_restart_done = true;
                host.seq = 0;
                host.fec_hist_len = 0;
                host.opus_red.clear();
                host.opus_encoder = None;
                host.has_prev_subframe = false;
            }

            if t_ms - host.last_sweep_ms >= 200.0 {
                host.last_sweep_ms = t_ms;
                let stale = (t_ms - host.last_feedback_rx_ms) > 2_000.0;
                if stale {
                    host.feedback_permille = 0;
                    host.true_loss_permille = 0;
                    host.late_drop_permille = 0;
                    update_smart_auto_governor(
                        0,
                        config.codec.as_profile(),
                        is_usb,
                        &mut host.loss_governor,
                        &mut host.probe_gate,
                        now,
                    );
                    host.high_loss_gate.sync_governor(host.loss_governor.value());
                }
            }

            let (active_tx_codec, subframes_per_pkt) =
                if let Some(toggle_ms) = config.forced_codec_toggle_ms {
                    let phase = ((t_ms / toggle_ms.max(25.0)).floor() as u64) % 2;
                    let codec = if phase == 0 {
                        ActiveTxCodec::Lossless16
                    } else {
                        ActiveTxCodec::OpusRld(192)
                    };
                    (codec, config.subframes_per_pkt.max(1) as usize)
                } else {
                    host.resolve_tx_codec(config, is_usb, bt_active, now)
                };
            let needed_samples = subframes_per_pkt * SUBFRAME_STEREO_SAMPLES;

            if host.ring.available_samples() >= needed_samples {
                let mut can_send = true;
                if !is_usb {
                    let avail_sf = host.ring.available_samples() / SUBFRAME_STEREO_SAMPLES;
                    let min_gap_ms = if avail_sf > CAPTURE_CATCHUP_BACKLOG_SUBFRAMES {
                        (subframes_per_pkt as f64)
                            * (CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US as f64)
                            / 1000.0
                    } else {
                        (subframes_per_pkt as f64)
                            * (CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US as f64)
                            / 1000.0
                    };
                    if t_ms - host.last_tx_ms + 1e-9 < min_gap_ms {
                        host.next_tx_wake_ms = host.last_tx_ms + min_gap_ms;
                        can_send = false;
                    }
                }
                if can_send {
                    if config.codec == CodecChoice::SmartAuto && !is_usb {
                        let tripped_lockout = host.probe_gate.observe_tx_mode(
                            active_tx_codec.wire_mode(),
                            host.loss_governor.value(),
                            now,
                        );
                        if tripped_lockout && !host.was_locked_out {
                            host.was_locked_out = true;
                            counters.fast_collapses = counters.fast_collapses.max(host.probe_gate.fast_collapses() as u64);
                            events.push(SimEvent {
                                time_ms: t_ms,
                                seq: host.seq,
                                kind: SimEventKind::SmartAutoLockout {
                                    fast_collapses: host.probe_gate.fast_collapses(),
                                    lockout_secs: audioshare_host_engine::sim_internals::SMART_AUTO_LOSSLESS_LOCKOUT_SECS,
                                },
                            });
                        } else if host.probe_gate.lockout_until().is_none() {
                            host.was_locked_out = false;
                        }
                    } else {
                        host.probe_gate.reset();
                    }

                    if let Some(prev) = host.prev_tx_codec_tag {
                        if prev != active_tx_codec {
                            counters.codec_switches += 1;
                            events.push(SimEvent {
                                time_ms: t_ms,
                                seq: host.seq,
                                kind: SimEventKind::CodecSwitch {
                                    from: prev.name(),
                                    to: active_tx_codec.name(),
                                    subframes: subframes_per_pkt,
                                    raw_loss_permille: host.feedback_permille,
                                    governed_loss_permille: host.loss_governor.value(),
                                },
                            });
                        }
                    }
                    host.prev_tx_codec_tag = Some(active_tx_codec);
                    match active_tx_codec {
                        ActiveTxCodec::Lossless24 => counters.lossless24_pkts += 1,
                        ActiveTxCodec::Lossless16 => counters.lossless16_pkts += 1,
                        ActiveTxCodec::OpusRld(_) => counters.opus_pkts += 1,
                        _ => {}
                    }

                    let mut f32_subframes = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
                    let mut f32_ts = [t_ms; 4];
                    let mut dummy_rng = 1u32;
                    for sub_idx in 0..subframes_per_pkt {
                        let _ = host
                            .ring
                            .pop_exact_or_dither(&mut f32_subframes[sub_idx], &mut dummy_rng);
                        if host.apply_overflow_fade_in && sub_idx == 0 {
                            apply_fade_in_subframe(&mut f32_subframes[sub_idx], 32);
                            host.apply_overflow_fade_in = false;
                        }
                        let mut last_ts = t_ms;
                        for _ in 0..SUBFRAME_FRAMES {
                            if let Some(ts) = host.ts_queue.pop_front() {
                                last_ts = ts;
                            }
                        }
                        f32_ts[sub_idx] = last_ts;
                    }

                    let mut send_dtx_hb = false;
                    if use_smart_dtx {
                        let mut peak = 0.0f32;
                        for sf in &f32_subframes[..subframes_per_pkt] {
                            for &s in sf {
                                peak = peak.max(s.abs());
                            }
                        }
                        let use_pcm24 = active_tx_codec == ActiveTxCodec::Lossless24;
                        if !is_subframe_audio_active(peak, use_pcm24) {
                            host.smart_dtx_silent_subframes = host
                                .smart_dtx_silent_subframes
                                .saturating_add(subframes_per_pkt as u32);
                            if host.smart_dtx_silent_subframes > SMART_DTX_SILENT_SUBFRAMES {
                                if !host.smart_dtx_active {
                                    host.smart_dtx_active = true;
                                    send_dtx_hb = true;
                                    host.smart_dtx_confirm_pending = true;
                                    host.smart_dtx_last_hb_at = now;
                                    host.opus_encoder = None;
                                    host.has_prev_subframe = false;
                                    events.push(SimEvent {
                                        time_ms: t_ms,
                                        seq: host.seq,
                                        kind: SimEventKind::DtxEnter,
                                    });
                                } else if host.smart_dtx_confirm_pending {
                                    send_dtx_hb = true;
                                    host.smart_dtx_confirm_pending = false;
                                    host.smart_dtx_last_hb_at = now;
                                } else if dtx_heartbeat_due(host.smart_dtx_last_hb_at, now) {
                                    send_dtx_hb = true;
                                    host.smart_dtx_last_hb_at = now;
                                }
                            }
                        } else {
                            if host.smart_dtx_active {
                                events.push(SimEvent {
                                    time_ms: t_ms,
                                    seq: host.seq,
                                    kind: SimEventKind::DtxWake,
                                });
                            }
                            host.smart_dtx_silent_subframes = 0;
                            host.smart_dtx_active = false;
                            host.smart_dtx_confirm_pending = false;
                        }
                    }

                    if use_smart_dtx && host.smart_dtx_active {
                        let base_seq = host.seq;
                        host.seq = host.seq.wrapping_add(subframes_per_pkt as u16);
                        if send_dtx_hb {
                            let hdr = WireHeader {
                                mode: CodecMode::SilenceHeartbeat,
                                subframe_count: subframes_per_pkt as u8,
                                encrypted: key.is_some(),
                                sequence: base_seq,
                                tx_timestamp_us: ((t_ms * 1000.0) as u32).wrapping_add(config.tx_timestamp_offset_us),
                                primary_len: 0,
                                fec_n1_len: 0,
                                fec_n2_len: 0,
                                host_volume: 100,
                                stream_id: 0,
                                header_crc16: 0,
                            };
                            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                            let pkt_len =
                                pack_datagram_with_key(hdr, &[], &[], &[], key.as_ref(), &mut dgram)
                                    .unwrap();
                            counters.dtx_heartbeats_tx += 1;
                            counters.packets_tx += 1;
                            net.transmit_dtx_heartbeat(t_ms, dgram[..pkt_len].to_vec(), &mut counters);
                        }
                        host.last_tx_ms = t_ms;
                        host.tx_busy_until_ms = t_ms;
                        host.next_tx_wake_ms = if host.ring.available_samples() >= needed_samples {
                            t_ms + (subframes_per_pkt as f64)
                                * (CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US as f64)
                                / 1000.0
                        } else {
                            f64::MAX
                        };
                        continue;
                    }

                    let mut i16_subframes = [[0i16; SUBFRAME_STEREO_SAMPLES]; 4];
                    let base_seq = host.seq;
                    for sub_idx in 0..subframes_per_pkt {
                        host.subframe_cap_ts[host.seq as usize] = f32_ts[sub_idx];
                        host.subframe_lookahead_ms[host.seq as usize] =
                            active_tx_codec.lookahead_ms();
                        if active_tx_codec == ActiveTxCodec::Lossless24 {
                            for (dst, &s) in i16_subframes[sub_idx]
                                .iter_mut()
                                .zip(f32_subframes[sub_idx].iter())
                            {
                                *dst = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                            }
                        } else {
                            let _ = host.noise_shaper.quantize_stereo_subframe(
                                &f32_subframes[sub_idx],
                                &mut i16_subframes[sub_idx],
                            );
                        }
                        host.seq = host.seq.wrapping_add(1);
                    }

                    if let ActiveTxCodec::OpusRld(kbps) = active_tx_codec {
                        host.opus_warm_kbps = kbps;
                        if host.opus_encoder.is_none() {
                            host.opus_encoder = OpusStreamEncoder::new(kbps);
                            if host.has_prev_subframe {
                                warm_opus_lookahead(
                                    &mut host.opus_encoder,
                                    &host.prev_f32_subframe,
                                    kbps,
                                );
                            }
                        }
                    }

                    let mut primary_bundle = [0u8; MAX_LOSSLESS_PCM24_BYTES * 4 + 12];
                    let mut primary_cursor = 0usize;
                    let mut subframe_ranges = [(0usize, 0usize); 4];
                    let mut packet_fec = [[0u8; ADPCM_FEC_BYTES]; 4];
                    let prev_hist = host.fec_hist;
                    let suppress_adpcm = active_tx_codec.is_opus();
                    if suppress_adpcm {
                        host.fec_hist_len = 0;
                    }
                    let prev_hist_len = if suppress_adpcm { 0 } else { host.fec_hist_len };
                    let send_n1 = prev_hist_len >= 1;
                    let send_n2 = prev_hist_len >= 2;

                    match active_tx_codec {
                        ActiveTxCodec::OpusRld(kbps) => {
                            for sub_idx in 0..subframes_per_pkt {
                                let entry_start = primary_cursor;
                                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                                let len = host
                                    .opus_encoder
                                    .as_mut()
                                    .and_then(|e| {
                                        e.encode_subframe_f32_for_bundle(
                                            &f32_subframes[sub_idx],
                                            kbps,
                                            subframes_per_pkt as u8,
                                            &mut enc,
                                        )
                                    })
                                    .expect("opus encode");
                                primary_bundle[primary_cursor..primary_cursor + 2]
                                    .copy_from_slice(&(len as u16).to_be_bytes());
                                primary_cursor += 2;
                                primary_bundle[primary_cursor..primary_cursor + len]
                                    .copy_from_slice(&enc[..len]);
                                primary_cursor += len;
                                subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                            }
                            host.opus_last_active_at = Some(now);
                        }
                        ActiveTxCodec::Vbr(kbps) => {
                            for sub_idx in 0..subframes_per_pkt {
                                host.fec_hist.copy_within(0..3, 1);
                                encode_fec_subframe(&i16_subframes[sub_idx], &mut host.fec_hist[0]);
                                host.fec_hist_len = (host.fec_hist_len + 1).min(host.fec_hist.len());
                                packet_fec[sub_idx] = host.fec_hist[0];
                                let entry_start = primary_cursor;
                                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                                let len = encode_vbr_subframe(&i16_subframes[sub_idx], kbps, &mut enc);
                                primary_bundle[primary_cursor..primary_cursor + 2]
                                    .copy_from_slice(&(len as u16).to_be_bytes());
                                primary_cursor += 2;
                                primary_bundle[primary_cursor..primary_cursor + len]
                                    .copy_from_slice(&enc[..len]);
                                primary_cursor += len;
                                subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                            }
                        }
                        ActiveTxCodec::RawPcm16 => {
                            for sub_idx in 0..subframes_per_pkt {
                                host.fec_hist.copy_within(0..3, 1);
                                encode_fec_subframe(&i16_subframes[sub_idx], &mut host.fec_hist[0]);
                                host.fec_hist_len = (host.fec_hist_len + 1).min(host.fec_hist.len());
                                packet_fec[sub_idx] = host.fec_hist[0];
                                let entry_start = primary_cursor;
                                let raw_len = SUBFRAME_STEREO_SAMPLES * 2;
                                primary_bundle[primary_cursor..primary_cursor + 2]
                                    .copy_from_slice(&(raw_len as u16).to_be_bytes());
                                primary_cursor += 2;
                                for &s in &i16_subframes[sub_idx] {
                                    primary_bundle[primary_cursor..primary_cursor + 2]
                                        .copy_from_slice(&s.to_le_bytes());
                                    primary_cursor += 2;
                                }
                                subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                            }
                        }
                        ActiveTxCodec::Lossless16 => {
                            for sub_idx in 0..subframes_per_pkt {
                                if config.codec == CodecChoice::SmartAuto && !is_usb {
                                    warm_opus_lookahead(
                                        &mut host.opus_encoder,
                                        &f32_subframes[sub_idx],
                                        host.opus_warm_kbps,
                                    );
                                }
                                host.fec_hist.copy_within(0..3, 1);
                                encode_fec_subframe(&i16_subframes[sub_idx], &mut host.fec_hist[0]);
                                host.fec_hist_len = (host.fec_hist_len + 1).min(host.fec_hist.len());
                                packet_fec[sub_idx] = host.fec_hist[0];
                                let entry_start = primary_cursor;
                                let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                                let len =
                                    encode_lossless_subframe(&i16_subframes[sub_idx], &mut enc);
                                primary_bundle[primary_cursor..primary_cursor + 2]
                                    .copy_from_slice(&(len as u16).to_be_bytes());
                                primary_cursor += 2;
                                primary_bundle[primary_cursor..primary_cursor + len]
                                    .copy_from_slice(&enc[..len]);
                                primary_cursor += len;
                                subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                            }
                        }
                        ActiveTxCodec::Lossless24 => {
                            for sub_idx in 0..subframes_per_pkt {
                                if config.codec == CodecChoice::SmartAuto && !is_usb {
                                    warm_opus_lookahead(
                                        &mut host.opus_encoder,
                                        &f32_subframes[sub_idx],
                                        host.opus_warm_kbps,
                                    );
                                }
                                host.fec_hist.copy_within(0..3, 1);
                                encode_fec_subframe(&i16_subframes[sub_idx], &mut host.fec_hist[0]);
                                host.fec_hist_len = (host.fec_hist_len + 1).min(host.fec_hist.len());
                                packet_fec[sub_idx] = host.fec_hist[0];
                                let entry_start = primary_cursor;
                                let mut enc = [0u8; MAX_LOSSLESS_PCM24_BYTES];
                                let len =
                                    encode_lossless_pcm24_subframe(&f32_subframes[sub_idx], &mut enc);
                                primary_bundle[primary_cursor..primary_cursor + 2]
                                    .copy_from_slice(&(len as u16).to_be_bytes());
                                primary_cursor += 2;
                                primary_bundle[primary_cursor..primary_cursor + len]
                                    .copy_from_slice(&enc[..len]);
                                primary_cursor += len;
                                subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                            }
                        }
                    }

                    if !active_tx_codec.is_opus() {
                        let keep_warm = config.codec == CodecChoice::SmartAuto
                            && !is_usb
                            && host
                                .opus_last_active_at
                                .is_some_and(|last| now.saturating_duration_since(last) < OPUS_WARM_IDLE_COOLDOWN);
                        if !keep_warm {
                            host.opus_encoder = None;
                            host.opus_last_active_at = None;
                        }
                    }
                    host.prev_f32_subframe = f32_subframes[subframes_per_pkt - 1];
                    host.has_prev_subframe = true;

                    let opus_red_active = active_tx_codec.is_opus() && !is_usb;
                    if !opus_red_active {
                        host.opus_red.clear();
                    }
                    let pair_fec = !active_tx_codec.is_opus()
                        && active_tx_codec != ActiveTxCodec::Lossless24
                        && !(host.probe_gate.should_suppress_pair_fec() && !is_usb)
                        && (subframes_per_pkt == 4
                            || (subframes_per_pkt >= 2
                                && datagram_fits(
                                    primary_cursor,
                                    key.is_some(),
                                    ADPCM_FEC_BYTES * 4,
                                )));
                    let mut fec_pair_1 = [0u8; ADPCM_FEC_BYTES * 2];
                    let mut fec_pair_2 = [0u8; ADPCM_FEC_BYTES * 2];
                    let (full_n1, full_n2): (&[u8], &[u8]) = if opus_red_active {
                        let (red_d1, red_d2) = opus_red_strides_for_link_with_bt(
                            host.loss_governor.value(),
                            subframes_per_pkt,
                            host.jitter_p95_us,
                            host.owd_gradient_ms_x10,
                            bt_active,
                        );
                        host.opus_red.fec_slices_with_strides(red_d1, red_d2)
                    } else if suppress_adpcm {
                        (&[], &[])
                    } else {
                        let (n1_len, n2_len) = pack_fec_history(
                            pair_fec,
                            &prev_hist,
                            prev_hist_len,
                            &mut fec_pair_1,
                            &mut fec_pair_2,
                        );
                        (&fec_pair_1[..n1_len], &fec_pair_2[..n2_len])
                    };

                    let hdr = WireHeader {
                        mode: active_tx_codec.wire_mode(),
                        subframe_count: subframes_per_pkt as u8,
                        encrypted: key.is_some(),
                        sequence: base_seq,
                        tx_timestamp_us: ((t_ms * 1000.0) as u32).wrapping_add(config.tx_timestamp_offset_us),
                        primary_len: 0,
                        fec_n1_len: 0,
                        fec_n2_len: 0,
                        host_volume: 100,
                        stream_id: 0,
                        header_crc16: 0,
                    };

                    let mut tx_end_ms = t_ms;
                    match plan_datagram_with_fec(
                        primary_cursor,
                        key.is_some(),
                        full_n1.len(),
                        full_n2.len(),
                    ) {
                        DatagramPlan::Single { n1, n2 } => {
                            let f1 = if n1 { full_n1 } else { &[] };
                            let f2 = if n2 { full_n2 } else { &[] };
                            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                            let pkt_len = pack_datagram_with_key(
                                hdr,
                                &primary_bundle[..primary_cursor],
                                f1,
                                f2,
                                key.as_ref(),
                                &mut dgram,
                            )
                            .unwrap();
                            net.transmit_audio_packet(
                                t_ms,
                                dgram[..pkt_len].to_vec(),
                                active_tx_codec,
                                &mut counters,
                            );
                        }
                        DatagramPlan::SplitPerSubframe => {
                            counters.mtu_splits += 1;
                            if !is_usb && subframes_per_pkt > 1 {
                                tx_end_ms = t_ms + (subframes_per_pkt - 1) as f64 * 0.02;
                            }
                            for (split_idx, &(start, end)) in subframe_ranges
                                .iter()
                                .enumerate()
                                .take(subframes_per_pkt)
                            {
                                let send_t = if !is_usb {
                                    t_ms + split_idx as f64 * 0.02
                                } else {
                                    t_ms
                                };
                                let mut split_hdr = hdr;
                                split_hdr.subframe_count = 1;
                                split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                                split_hdr.tx_timestamp_us = ((send_t * 1000.0) as u32).wrapping_add(config.tx_timestamp_offset_us);
                                let sf_fec = split_packet_fec(
                                    split_idx,
                                    send_n1,
                                    send_n2,
                                    &prev_hist[0],
                                    &prev_hist[1],
                                    &packet_fec,
                                );
                                let f1_len = if sf_fec.want_n1 { sf_fec.n1.len() } else { 0 };
                                let f2_len = if sf_fec.want_n2 { sf_fec.n2.len() } else { 0 };
                                let (n1, n2) = match plan_datagram_with_fec(
                                    end - start,
                                    key.is_some(),
                                    f1_len,
                                    f2_len,
                                ) {
                                    DatagramPlan::Single { n1, n2 } => (n1, n2),
                                    DatagramPlan::SplitPerSubframe => (false, false),
                                };
                                let f1 = if n1 && sf_fec.want_n1 { sf_fec.n1 } else { &[] };
                                let f2 = if n2 && sf_fec.want_n2 { sf_fec.n2 } else { &[] };
                                let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                                let pkt_len = pack_datagram_with_key(
                                    split_hdr,
                                    &primary_bundle[start..end],
                                    f1,
                                    f2,
                                    key.as_ref(),
                                    &mut dgram,
                                )
                                .unwrap();
                                net.transmit_audio_packet(
                                    send_t,
                                    dgram[..pkt_len].to_vec(),
                                    active_tx_codec,
                                    &mut counters,
                                );
                            }
                        }
                    }

                    if opus_red_active {
                        let mut slices: [&[u8]; 4] = [&[]; 4];
                        for sub_idx in 0..subframes_per_pkt {
                            let (start, end) = subframe_ranges[sub_idx];
                            slices[sub_idx] = &primary_bundle[start + 2..end];
                        }
                        host.opus_red.push_packet(base_seq, &slices[..subframes_per_pkt]);
                    }

                    host.last_tx_ms = t_ms;
                    host.tx_busy_until_ms = tx_end_ms;
                    let rem_samples = host.ring.available_samples();
                    host.next_tx_wake_ms = if rem_samples >= needed_samples {
                        if is_usb {
                            tx_end_ms
                        } else {
                            let rem_sf = rem_samples / SUBFRAME_STEREO_SAMPLES;
                            let gap = if rem_sf > CAPTURE_CATCHUP_BACKLOG_SUBFRAMES {
                                (subframes_per_pkt as f64)
                                    * (CAPTURE_CATCHUP_GAP_PER_SUBFRAME_US as f64)
                                    / 1000.0
                            } else {
                                (subframes_per_pkt as f64)
                                    * (CAPTURE_SMOOTH_GAP_PER_SUBFRAME_US as f64)
                                    / 1000.0
                            };
                            host.last_tx_ms + gap
                        }
                    } else {
                        f64::MAX
                    };
                }
            } else {
                host.next_tx_wake_ms = f64::MAX;
            }
        }

        // 2b. USB TCP flush
        net.flush_usb(t_ms);

        // 3. Client RX & Refill pass
        let has_arrivals = net.next_arr_ms() <= t_ms + 1e-9;
        let is_rx_poll = (t_ms - next_rx_poll_ms).abs() < 1e-9;
        if has_arrivals || is_rx_poll {
            if is_rx_poll {
                next_rx_poll_ms += 1.0;
            }
            let mut arrived = net.pop_arrivals(t_ms, &mut counters);
            ingest_arrived_packets(
                &mut arrived,
                key.as_ref(),
                t_ms,
                now,
                usb_link,
                bt_active,
                configured_floor,
                hal_burst_samples,
                &mut rx,
                &mut counters,
                &mut events,
            );
            refill_rx_fifo(
                t_ms,
                now,
                usb_link,
                bt_active,
                hal_burst_samples,
                &host.subframe_cap_ts,
                &host.subframe_lookahead_ms,
                &mut rx,
                &mut counters,
                &mut events,
            );
            if t_ms >= 1_500.0 {
                target_buf_samples.push(counters.final_target_buffer_ms);
            }
        }

        // 4. Clock drift controller sample
        if (t_ms - next_clock_sample_ms).abs() < 1e-9 {
            next_clock_sample_ms += 2.5;
            step_rx_clock_sample(&mut rx, hal_burst_sf_fixed, hal_margin_sf_fixed);
        }

        // 5. Periodic 500 ms loss window & cushion decay (enqueued onto delayed uplink)
        if (t_ms - next_feedback_ms).abs() < 1e-9 {
            next_feedback_ms += 500.0;
            let raw = step_rx_feedback_window(&mut rx, now, usb_link, bt_active, configured_floor);
            uplink_fb.enqueue(
                t_ms,
                UplinkFeedbackSample {
                    raw_permille: raw,
                    true_loss_permille: rx.loss_window.last_true_loss_permille(),
                    late_drop_permille: rx.loss_window.last_late_drop_permille(),
                    jitter_p95_us: rx.owd_tracker.last_jitter_p95_us(),
                    owd_gradient_ms_x10: rx.owd_tracker.last_owd_gradient_ms_x10(),
                },
            );
        }

        // 5b. Host receives delayed uplink feedback
        while let Some(fb) = uplink_fb.pop_ready(t_ms) {
            let effective_loss = fb
                .raw_permille
                .max(fb.true_loss_permille.saturating_add(fb.late_drop_permille))
                .min(1000);
            host.feedback_permille = effective_loss;
            host.true_loss_permille = fb.true_loss_permille;
            host.late_drop_permille = fb.late_drop_permille;
            host.jitter_p95_us = fb.jitter_p95_us;
            host.owd_gradient_ms_x10 = fb.owd_gradient_ms_x10;
            host.last_feedback_rx_ms = t_ms;
            update_smart_auto_governor(
                effective_loss,
                config.codec.as_profile(),
                is_usb,
                &mut host.loss_governor,
                &mut host.probe_gate,
                now,
            );
            host.high_loss_gate
                .observe(effective_loss, host.loss_governor.value(), now);
            host.high_loss_gate.sync_governor(host.loss_governor.value());
        }

        // 6. Client HAL output callback
        if (t_ms - next_hal_ms).abs() < 1e-9 {
            step_rx_hal_output(
                &mut rx,
                t_ms,
                hal_frames,
                hal_period_ms,
                config.out_rate_hz,
                &mut hal_out,
                &mut counters,
                &mut out_frames,
                &mut latencies_ms,
            );
            next_hal_ms += hal_period_ms;
        }
    }

    counters.final_locked_ppm = rx.effective_ratio_ppm();
    if counters.post_hal_min_buf_ms == f64::MAX {
        counters.post_hal_min_buf_ms = 0.0;
    }
    if counters.cushion_headroom_min_ms == f64::MAX {
        counters.cushion_headroom_min_ms = 0.0;
    }
    if !target_buf_samples.is_empty() {
        target_buf_samples.sort_by(|a, b| a.total_cmp(b));
        counters.target_buf_p95_ms = percentile(&target_buf_samples, 0.95);
        counters.target_buf_max_ms = *target_buf_samples.last().unwrap_or(&0.0);
    }

    let codec_switch_times_ms: Vec<f64> = events
        .iter()
        .filter_map(|ev| matches!(ev.kind, SimEventKind::CodecSwitch { .. }).then_some(ev.time_ms))
        .collect();
    let (report, wavs) = analyze_output_with_events(
        AnalyzeConfig {
            signal: config.signal,
            out_rate_hz: config.out_rate_hz,
            drift_ppm: config.drift_ppm,
            duration_sec: config.duration_sec,
        },
        &out_frames,
        &latencies_ms,
        counters,
        config.capture_wavs,
        &codec_switch_times_ms,
    );

    SimOutcome {
        report,
        events,
        wavs,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn make_pcm16_packet(seq: u16, tx_ts_us: u32, sample_val: i16) -> Vec<u8> {
        let mut prim = Vec::with_capacity(2 + SUBFRAME_STEREO_SAMPLES * 2);
        let raw_len = (SUBFRAME_STEREO_SAMPLES * 2) as u16;
        prim.extend_from_slice(&raw_len.to_be_bytes());
        for _ in 0..SUBFRAME_STEREO_SAMPLES {
            prim.extend_from_slice(&sample_val.to_le_bytes());
        }
        let hdr = WireHeader {
            mode: CodecMode::RawPcm16,
            subframe_count: 1,
            encrypted: false,
            sequence: seq,
            tx_timestamp_us: tx_ts_us,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let n = pack_datagram_with_key(hdr, &prim, &[], &[], None, &mut dgram).unwrap();
        dgram[..n].to_vec()
    }

    #[test]
    fn test_bug02_seq_delta_181_to_252_triggers_stream_resync() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        let mut counters = SimCounters::default();
        let mut events = Vec::new();
        let hal_burst_samples = 480;

        // First packet initializes stream at seq = 100.
        let mut arrived = vec![make_pcm16_packet(100, 0, 1000)];
        ingest_arrived_packets(
            &mut arrived,
            None,
            0.0,
            t0,
            false,
            false,
            3.5,
            hal_burst_samples,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert!(rx.stream_initialized);
        assert_eq!(rx.next_play_seq, 100);
        assert_eq!(counters.resync_stops, 0);

        // Second batch jumps +200 subframes (inside 181..=252, > resync_ahead).
        // Must trigger stream resync, NOT be suppressed as a contiguous clump continuation.
        let mut arrived2 = vec![make_pcm16_packet(300, 500_000, 1000)];
        ingest_arrived_packets(
            &mut arrived2,
            None,
            500.0,
            t0 + Duration::from_millis(500),
            false,
            false,
            3.5,
            hal_burst_samples,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(
            counters.resync_stops, 1,
            "BUG-02: seq_delta=200 must trigger stream resync"
        );
        assert_eq!(counters.resync_seq_ahead, 1);
        assert_eq!(rx.next_play_seq, 300);
    }

    #[test]
    fn test_bug03_plc_records_true_loss_permille() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 0;
        rx.latest_rx_seq = 10;
        let mut counters = SimCounters::default();
        let mut events = Vec::new();
        let cap_ts = vec![0.0; 65_536];
        let lookahead = vec![0.0; 65_536];

        refill_rx_fifo(
            10.0,
            t0 + Duration::from_millis(10),
            false,
            false,
            480,
            &cap_ts,
            &lookahead,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert!(counters.plc_frames > 0, "expected PLC frames on empty sequencer");

        let _raw = step_rx_feedback_window(&mut rx, t0 + Duration::from_millis(500), false, false, 3.5);
        assert!(
            rx.loss_window.last_true_loss_permille() > 0,
            "BUG-03: STATUS_EMPTY must call record_plc() so last_true_loss_permille() > 0"
        );
    }

    #[test]
    fn test_bug05_backwards_resync_drops_single_packet_and_resyncs_on_second() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        let mut counters = SimCounters::default();
        let mut events = Vec::new();

        let mut init = vec![make_pcm16_packet(500, 10_000, 1000)];
        ingest_arrived_packets(
            &mut init,
            None,
            10.0,
            t0 + Duration::from_millis(10),
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        let prev_rx_ms = rx.last_rx_packet_ms;

        // First backwards out-of-window packet (seq=100, delta=-400) must be dropped via `continue`.
        let mut back1 = vec![make_pcm16_packet(100, 30_000, 1000)];
        ingest_arrived_packets(
            &mut back1,
            None,
            30.0,
            t0 + Duration::from_millis(30),
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(counters.resync_stops, 0);
        assert_eq!(
            rx.last_rx_packet_ms, prev_rx_ms,
            "BUG-05: rejected backwards packet must `continue` and not fall through to update RX state"
        );
        assert_eq!(counters.late_dropped_subframes, 1);

        // Second consecutive forward-advancing packet from new epoch (seq=101, >= 20ms since live rx) triggers resync.
        let mut back2 = vec![make_pcm16_packet(101, 32_500, 1000)];
        ingest_arrived_packets(
            &mut back2,
            None,
            32.5,
            t0 + Duration::from_micros(32_500),
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(
            counters.resync_stops, 1,
            "BUG-05: 2 consecutive forward-advancing backwards packets after live silence must trigger resync"
        );
        assert_eq!(rx.next_play_seq, 101);
    }

    #[test]
    fn test_bug05_duplicate_packet_does_not_corrupt_owd_jitter() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        let mut counters = SimCounters::default();
        let mut events = Vec::new();

        for i in 0..4u16 {
            let t_ms = i as f64 * 2.5;
            let mut arrived = vec![make_pcm16_packet(i, (i as u32) * 2_500, 500)];
            ingest_arrived_packets(
                &mut arrived,
                None,
                t_ms,
                t0 + Duration::from_micros((t_ms * 1000.0) as u64),
                false,
                false,
                3.5,
                480,
                &mut rx,
                &mut counters,
                &mut events,
            );
        }
        let jitter_before = rx.jitter_estimate_us;
        assert!(jitter_before < 10.0, "clean link jitter should be near zero");

        // Duplicate of seq=3 arriving 80 ms later must not inflate jitter_estimate_us.
        let mut dup = vec![make_pcm16_packet(3, 3 * 2_500, 500)];
        ingest_arrived_packets(
            &mut dup,
            None,
            87.5,
            t0 + Duration::from_micros(87_500),
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(
            rx.jitter_estimate_us, jitter_before,
            "BUG-05: duplicate packet must not corrupt jitter_estimate_us"
        );
    }

    #[test]
    fn test_bug05_opus_red_records_slot_codec_mode() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        let mut counters = SimCounters::default();
        let mut events = Vec::new();

        // Initialize stream at seq = 5.
        let mut init = vec![make_pcm16_packet(5, 0, 500)];
        ingest_arrived_packets(
            &mut init,
            None,
            0.0,
            t0,
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        // Clear seq=5 from sequencer so RED for seq=5 is accepted into opus_ring.
        rx.sequencer.clear_slot(5);
        rx.slot_codec_mode[5] = None;

        // Encode two Opus subframes (seq 5 and seq 6) and pack seq 5 into RED blob on seq 6 packet.
        let mut enc = OpusStreamEncoder::new(192).expect("opus encoder");
        let pcm = [0.2f32; SUBFRAME_STEREO_SAMPLES];
        let mut enc5 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len5 = enc.encode_subframe_f32(&pcm, 192, &mut enc5).unwrap();
        let mut enc6 = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
        let len6 = enc.encode_subframe_f32(&pcm, 192, &mut enc6).unwrap();

        let mut red_hist = OpusRedHistory::new();
        red_hist.push_packet(5, &[&enc5[..len5]]);
        let (red_n1, _red_n2) = red_hist.fec_slices_with_strides(1, 2);
        assert!(!red_n1.is_empty());

        let mut prim = Vec::with_capacity(2 + len6);
        prim.extend_from_slice(&(len6 as u16).to_be_bytes());
        prim.extend_from_slice(&enc6[..len6]);
        let hdr = WireHeader {
            mode: CodecMode::OpusRld,
            subframe_count: 1,
            encrypted: false,
            sequence: 6,
            tx_timestamp_us: 2_500,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
        let n = pack_datagram_with_key(hdr, &prim, red_n1, &[], None, &mut dgram)
            .unwrap();

        let mut arrived = vec![dgram[..n].to_vec()];
        ingest_arrived_packets(
            &mut arrived,
            None,
            2.5,
            t0 + Duration::from_micros(2_500),
            false,
            false,
            3.5,
            480,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(
            rx.slot_codec_mode[5],
            Some((5, CodecMode::OpusRld)),
            "BUG-05: Opus RED unpack must record slot_codec_mode"
        );
    }

    #[test]
    fn test_bug05_pre_resample_limiter_runs_before_burst_fifo() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(44_100, 3.5, false, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 0;
        rx.latest_rx_seq = 2;

        // Push hot +6 dBFS (2.0) primary subframes.
        let hot = [2.0f32; SUBFRAME_STEREO_SAMPLES];
        rx.sequencer.push_primary(0, &hot);
        rx.sequencer.push_primary(1, &hot);
        rx.sequencer.push_primary(2, &hot);

        let mut counters = SimCounters::default();
        let mut events = Vec::new();
        let cap_ts = vec![0.0; 65_536];
        let lookahead = vec![0.0; 65_536];
        refill_rx_fifo(
            10.0,
            t0 + Duration::from_millis(10),
            false,
            false,
            441 * 2,
            &cap_ts,
            &lookahead,
            &mut rx,
            &mut counters,
            &mut events,
        );

        let avail = rx.burst_fifo.available_samples();
        assert!(avail >= 200, "expected resampled samples in burst_fifo");
        let mut popped = vec![0.0f32; avail];
        let mut rng = 1u32;
        assert!(rx.burst_fifo.pop_exact_or_dither(&mut popped, &mut rng));
        // TruePeakLimiter UNITY_CEILING is 0.995, whereas soft_limit_post_resample
        // alone has an asymptotic ceiling of 0.999 (~0.9989 on 2.0 input).
        let tail_peak = popped[avail / 2..]
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            tail_peak <= 0.995,
            "BUG-05: pre-resample TruePeakLimiter must cap steady-state peak <= 0.995 before burst_fifo (got {tail_peak:.4})"
        );
    }

    #[test]
    fn test_bug05_plc_burst_resync_triggers_at_exactly_400_ticks() {
        let t0 = Instant::now();
        let mut rx = ClientRxState::new(48_000, 3.5, false, t0);
        rx.stream_initialized = true;
        rx.prebuffer_ready = true;
        rx.next_play_seq = 10;
        rx.latest_rx_seq = 9;
        rx.consecutive_empty_ticks = 399;

        let mut counters = SimCounters::default();
        let mut events = Vec::new();
        let cap_ts = vec![0.0; 65_536];
        let lookahead = vec![0.0; 65_536];

        refill_rx_fifo(
            1_000.0,
            t0 + Duration::from_millis(1_000),
            false,
            false,
            480,
            &cap_ts,
            &lookahead,
            &mut rx,
            &mut counters,
            &mut events,
        );
        assert_eq!(
            counters.resync_plc_400, 1,
            "BUG-05: PLC burst resync must trigger at consecutive_empty_ticks >= 400 (matching production)"
        );
        assert!(!rx.stream_initialized);
        assert!(!rx.prebuffer_ready);
    }
}
