//! Container crate for deterministic simulation, trace replay, and
//! adversarial regression tests.

pub mod engine_sim;
pub mod metrics;
pub mod signals;
pub mod trace_replay;

use crate::engine_sim::{
    build_preset, presets, CodecChoice, ScenarioPreset, SimConfig, TransportMode,
};
use crate::signals::SignalKind;

/// Build the 30% Gilbert-Elliott bursty Wi-Fi packet loss + 85 ms jitter stress
/// scenario (`wifi_loss_30pct`) backed by [`TransportMode::WifiExtreme28`].
pub fn wifi_loss_30pct_preset() -> ScenarioPreset {
    ScenarioPreset {
        id: "wifi_loss_30pct",
        description: "30% Gilbert-Elliott bursty Wi-Fi packet loss (~32% actual) + 85ms jitter (SmartAuto, 16s)",
        config: SimConfig {
            name: "wifi_loss_30pct".into(),
            signal: SignalKind::MusicLike,
            transport: TransportMode::WifiExtreme28,
            codec: CodecChoice::SmartAuto,
            duration_sec: 16.0,
            ..Default::default()
        },
    }
}

/// Return all built-in [`ScenarioPreset`] entries, including `wifi_loss_30pct`.
pub fn all_scenario_presets() -> Vec<ScenarioPreset> {
    let mut all = presets();
    all.push(wifi_loss_30pct_preset());
    all
}

/// Look up a [`ScenarioPreset`] by `id`, including `wifi_loss_30pct`.
pub fn resolve_scenario_preset(id: &str) -> Option<ScenarioPreset> {
    let norm = id.trim().to_ascii_lowercase();
    if norm == "wifi_loss_30pct" {
        return Some(wifi_loss_30pct_preset());
    }
    build_preset(&norm)
}

#[cfg(test)]
mod extreme_loss_tests {
    use super::*;
    use crate::engine_sim::run_sim;

    #[test]
    fn wifi_loss_30pct_preset_resolves_and_is_listed() {
        let resolved = resolve_scenario_preset("wifi_loss_30pct")
            .expect("wifi_loss_30pct preset must resolve");
        assert_eq!(resolved.id, "wifi_loss_30pct");
        assert_eq!(resolved.config.transport, TransportMode::WifiExtreme28);
        assert_eq!(resolved.config.codec, CodecChoice::SmartAuto);
        assert_eq!(resolved.config.signal, SignalKind::MusicLike);
        assert!((resolved.config.duration_sec - 16.0).abs() < 1e-6);
        assert!(
            all_scenario_presets().iter().any(|p| p.id == "wifi_loss_30pct"),
            "wifi_loss_30pct must appear in all_scenario_presets()"
        );
    }

    #[test]
    fn wifi_loss_30pct_all_codecs_zero_click_and_bounded_resilience() {
        let base = wifi_loss_30pct_preset().config;
        let codecs = [
            CodecChoice::SmartAuto,
            CodecChoice::OpusRld(160),
            CodecChoice::MaxStability96k,
            CodecChoice::Lossless16,
        ];

        for codec in codecs {
            let mut cfg = base.clone();
            cfg.codec = codec;
            cfg.name = format!("wifi_loss_30pct_{}", codec.name());
            let outcome = run_sim(&cfg);
            let r = &outcome.report;
            let c = &r.counters;

            assert!(c.packets_tx > 1000, "{}: expected >1000 tx packets", cfg.name);
            let loss_ratio = (c.packets_lost as f64) / (c.packets_tx as f64);
            assert!(
                (0.25..=0.38).contains(&loss_ratio),
                "{}: expected extreme 25%-38% packet loss, got {:.2}% ({}/{})",
                cfg.name,
                loss_ratio * 100.0,
                c.packets_lost,
                c.packets_tx
            );

            // Zero clicks, zero hard xruns, zero runaway resyncs, zero clipping.
            assert_eq!(r.click_count_major, 0, "{}: unexpected major clicks", cfg.name);
            assert_eq!(r.click_count_micro, 0, "{}: unexpected micro clicks", cfg.name);
            assert_eq!(r.d1_spikes, 0, "{}: unexpected d1 spikes", cfg.name);
            assert_eq!(r.switch_clicks, 0, "{}: unexpected switch clicks", cfg.name);
            assert_eq!(r.clipped_samples, 0, "{}: unexpected clipped samples", cfg.name);
            assert_eq!(c.xruns, 0, "{}: unexpected hard xruns", cfg.name);
            assert_eq!(c.resync_stops, 0, "{}: unexpected stream resyncs", cfg.name);
            assert_eq!(c.fast_collapses, 0, "{}: unexpected fast collapses", cfg.name);

            // Active FEC/RED healing, bounded buffer trims/jumps, intelligible audio.
            assert!(
                c.fec_healed_frames >= 500,
                "{}: expected >=500 FEC/RED healed frames, got {}",
                cfg.name,
                c.fec_healed_frames
            );
            // With W8-4 keeping deep cushions at 150-175 ms instead of ratcheting to 275 ms,
            // max_stab_96k handles 16 s of 30% bursty loss with (trims=4, jumps=0); cap both
            // individual counts and the combined total (trims + jumps <= 4) strictly.
            assert!(
                c.backlog_trims <= 4 && c.live_jumps <= 3 && c.backlog_trims + c.live_jumps <= 4,
                "{}: buffer thrashing detected (trims={}, jumps={})",
                cfg.name,
                c.backlog_trims,
                c.live_jumps
            );
            assert!(
                r.tracked_snr_db.is_finite() && r.tracked_snr_db >= 5.5,
                "{}: TrackedSNR too low ({:.2} dB)",
                cfg.name,
                r.tracked_snr_db
            );
            assert!(
                r.latency.p95_ms <= 310.0,
                "{}: p95 latency runaway ({:.2} ms)",
                cfg.name,
                r.latency.p95_ms
            );

            if codec == CodecChoice::SmartAuto {
                assert!(
                    c.codec_switches >= 1 && c.opus_pkts > 1000,
                    "smart_auto must adapt to Opus under 30% loss (switches={}, opus_pkts={})",
                    c.codec_switches,
                    c.opus_pkts
                );
            }
        }
    }
}
