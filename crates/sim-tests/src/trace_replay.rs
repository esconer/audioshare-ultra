//! Deterministic packet-arrival trace parser, synthetic Samsung `rc.3`-style
//! trace generators, and RX state-machine trace replayer.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use audioshare_client_engine::sim_internals::{
    configured_wifi_floor, is_usb_link,
};
use audioshare_host_engine::sim_internals::{
    datagram_fits, encode_fec_subframe, encode_lossless_pcm24_subframe, encode_lossless_subframe,
    pack_fec_history, plan_datagram_with_fec, CodecMode, DatagramPlan, NoiseShapedQuantizer,
    OpusRedHistory, OpusStreamEncoder, ADPCM_FEC_BYTES, MAX_LOSSLESS_PCM24_BYTES,
    MAX_LOSSLESS_SUBFRAME_BYTES,
};
use audioshare_protocol::crypto::SessionKey;
use audioshare_protocol::opus_codec::OPUS_LOOKAHEAD_MS;
use audioshare_protocol::wire::{pack_datagram_with_key, WireHeader};
use audioshare_protocol::{
    MAX_SAFE_UDP_PAYLOAD, SAMPLE_RATE, SUBFRAME_FRAMES, SUBFRAME_STEREO_SAMPLES,
};

use crate::engine_sim::{
    ingest_arrived_packets, refill_rx_fifo, step_rx_clock_sample, step_rx_feedback_window,
    step_rx_hal_output, ClientRxState, SimEvent,
};
use crate::metrics::{
    analyze_output_with_buffers, percentile, AlignedWavBuffers, AnalyzeConfig, QualityReport,
    SimCounters,
};
use crate::signals::{sample_at, SignalKind};

/// Codec selector parsed from a trace line (`codec_mode` column).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceCodecMode {
    Lossless16,
    Lossless24,
    OpusRld(u16),
    RawPcm16,
    SilenceHeartbeat,
}

impl TraceCodecMode {
    /// Parse a trace `codec_mode` token such as `lossless_16`, `opus_160k`,
    /// `OpusRld`, `StudioLosslessLpc`, or `SilenceHeartbeat`.
    pub fn parse(token: &str) -> Result<Self, String> {
        let norm = token.trim().to_ascii_lowercase();
        match norm.as_str() {
            "lossless16" | "lossless_16" | "studiolosslesslpc" | "lossless" => {
                Ok(Self::Lossless16)
            }
            "lossless24" | "lossless_24" | "pcm24" => Ok(Self::Lossless24),
            "rawpcm16" | "raw_pcm16" | "pcm16" => Ok(Self::RawPcm16),
            "silenceheartbeat" | "silence_heartbeat" | "dtx" | "heartbeat" => {
                Ok(Self::SilenceHeartbeat)
            }
            "opusrld" | "opus_rld" | "opus" => Ok(Self::OpusRld(160)),
            _ if norm.starts_with("opus") => {
                let digits: String = norm.chars().filter(|c| c.is_ascii_digit()).collect();
                let kbps = if digits.is_empty() {
                    160
                } else {
                    digits
                        .parse::<u16>()
                        .map_err(|_| format!("invalid Opus bitrate in '{token}'"))?
                };
                Ok(Self::OpusRld(kbps.clamp(32, 510)))
            }
            _ => Err(format!("unknown trace codec_mode '{token}'")),
        }
    }

    /// Canonical string name written into serialized CSV traces.
    pub fn as_str(self) -> String {
        match self {
            Self::Lossless16 => "lossless_16".to_string(),
            Self::Lossless24 => "lossless_24".to_string(),
            Self::OpusRld(k) => format!("opus_{k}k"),
            Self::RawPcm16 => "raw_pcm16".to_string(),
            Self::SilenceHeartbeat => "silence_heartbeat".to_string(),
        }
    }
}

/// One packet entry in a deterministic packet-arrival trace:
/// `seq,send_ms,arrival_ms,lost,subframes,codec_mode`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TracePacketRecord {
    pub seq: u16,
    pub send_ms: f64,
    pub arrival_ms: f64,
    pub lost: bool,
    pub subframes: u8,
    pub codec_mode: TraceCodecMode,
}

fn parse_bool_flag(tok: &str) -> Result<bool, String> {
    match tok.trim().to_ascii_lowercase().as_str() {
        "0" | "false" | "no" => Ok(false),
        "1" | "true" | "yes" => Ok(true),
        _ => Err(format!("invalid lost flag '{tok}' (expected 0/1/true/false)")),
    }
}

/// Parse CSV/whitespace lines of `seq,send_ms,arrival_ms,lost,subframes,codec_mode`.
/// Empty lines, `#` comments, and a header line starting with `seq` are skipped.
pub fn parse_trace_str(text: &str) -> Result<Vec<TracePacketRecord>, String> {
    let mut out = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("seq,") || lower.starts_with("seq ") || lower.starts_with("seq\t") {
            continue;
        }
        let parts: Vec<&str> = if trimmed.contains(',') {
            trimmed.split(',').map(str::trim).collect()
        } else {
            trimmed.split_whitespace().collect()
        };
        if parts.len() != 6 {
            return Err(format!(
                "line {line_no}: expected 6 fields (seq,send_ms,arrival_ms,lost,subframes,codec_mode), got {}",
                parts.len()
            ));
        }
        let seq = parts[0]
            .parse::<u16>()
            .map_err(|e| format!("line {line_no}: bad seq '{}': {e}", parts[0]))?;
        let send_ms = parts[1]
            .parse::<f64>()
            .map_err(|e| format!("line {line_no}: bad send_ms '{}': {e}", parts[1]))?;
        let arrival_ms = parts[2]
            .parse::<f64>()
            .map_err(|e| format!("line {line_no}: bad arrival_ms '{}': {e}", parts[2]))?;
        let lost = parse_bool_flag(parts[3]).map_err(|e| format!("line {line_no}: {e}"))?;
        let subframes = parts[4]
            .parse::<u8>()
            .map_err(|e| format!("line {line_no}: bad subframes '{}': {e}", parts[4]))?;
        let codec_mode =
            TraceCodecMode::parse(parts[5]).map_err(|e| format!("line {line_no}: {e}"))?;

        if !send_ms.is_finite() || send_ms < 0.0 || !arrival_ms.is_finite() || arrival_ms < 0.0 {
            return Err(format!(
                "line {line_no}: negative or non-finite timestamps ({send_ms}, {arrival_ms})"
            ));
        }
        if subframes > 4 && codec_mode != TraceCodecMode::SilenceHeartbeat {
            return Err(format!(
                "line {line_no}: subframes {subframes} out of range (0..=4)"
            ));
        }
        out.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms,
            lost,
            subframes,
            codec_mode,
        });
    }
    if out.is_empty() {
        return Err("trace contains zero packet records".to_string());
    }
    Ok(out)
}

/// Alias for [`parse_trace_str`] for CSV packet trace text.
pub fn parse_trace_csv(text: &str) -> Result<Vec<TracePacketRecord>, String> {
    parse_trace_str(text)
}

/// Read and parse a trace file from disk.
pub fn parse_trace_file(path: &Path) -> Result<Vec<TracePacketRecord>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("failed reading {}: {e}", path.display()))?;
    parse_trace_str(&text)
}

/// Format packet trace records back to canonical CSV text.
pub fn format_trace_csv(records: &[TracePacketRecord]) -> String {
    let mut s = String::from("seq,send_ms,arrival_ms,lost,subframes,codec_mode\n");
    for r in records {
        use std::fmt::Write;
        let _ = writeln!(
            s,
            "{},{:.3},{:.3},{},{},{}",
            r.seq,
            r.send_ms,
            r.arrival_ms,
            u8::from(r.lost),
            r.subframes,
            r.codec_mode.as_str()
        );
    }
    s
}

/// Write packet trace records to `path`.
pub fn write_trace_file(path: &Path, records: &[TracePacketRecord]) -> io::Result<()> {
    fs::write(path, format_trace_csv(records))
}

/// Replay parameters controlling signal synthesis and RX hardware playback.
#[derive(Clone, Debug)]
pub struct ReplayConfig {
    pub signal: SignalKind,
    pub out_rate_hz: u32,
    pub hal_period_ms: f64,
    pub is_usb: bool,
    pub bt_coex: bool,
    pub encrypted: bool,
    pub capture_wavs: bool,
    pub gaming: bool,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            signal: SignalKind::SlowHighDuo,
            out_rate_hz: 48_000,
            hal_period_ms: 5.0,
            is_usb: false,
            bt_coex: false,
            encrypted: true,
            capture_wavs: false,
            gaming: false,
        }
    }
}

/// Complete replay outcome returning audio quality, counters, timeline events, and optional WAVs.
#[derive(Clone, Debug)]
pub struct ReplayOutcome {
    pub report: QualityReport,
    pub events: Vec<SimEvent>,
    pub wavs: Option<AlignedWavBuffers>,
}

/// Deterministically replay a recorded or synthetic packet arrival trace against
/// the production `audioshare-client-engine::sim_internals` RX state machine.
pub fn replay_trace(records: &[TracePacketRecord], config: &ReplayConfig) -> ReplayOutcome {
    let t0 = Instant::now();
    let sim_now = |ms: f64| t0 + Duration::from_secs_f64(ms.max(0.0) / 1000.0);
    let key = config.encrypted.then(|| SessionKey::from_pin("4829"));

    let target_buffer_subframes: f32 = if config.is_usb { 2.0 } else { 3.5 };
    let usb_link = is_usb_link(target_buffer_subframes);
    let configured_floor = configured_wifi_floor(target_buffer_subframes);
    let bt_active = !usb_link && config.bt_coex;

    let max_time_ms = records
        .iter()
        .map(|r| {
            let tail = (r.subframes.max(1) as f64) * 2.5;
            (r.send_ms + tail).max(if r.lost { 0.0 } else { r.arrival_ms })
        })
        .fold(0.0f64, f64::max);
    let duration_sec = (max_time_ms / 1000.0).max(2.0);
    let end_ms = max_time_ms.max(2_000.0);

    // Synthesize wire datagrams for every packet in send order so FEC/RED/Opus
    // histories match what arrived over the air, then schedule non-lost datagrams
    // onto their recorded `arrival_ms`.
    let mut tx_ordered: Vec<&TracePacketRecord> = records.iter().collect();
    tx_ordered.sort_by(|a, b| a.send_ms.total_cmp(&b.send_ms));

    let mut subframe_cap_ts = vec![0.0f64; 65_536];
    let mut subframe_lookahead_ms = vec![0.0f64; 65_536];
    let mut noise_shaper = NoiseShapedQuantizer::new();
    let mut opus_encoder: Option<OpusStreamEncoder> = None;
    let mut opus_kbps: u16 = 0;
    let mut opus_red = OpusRedHistory::new();
    let mut fec_hist = [[0u8; ADPCM_FEC_BYTES]; 4];
    let mut fec_hist_len = 0usize;

    let mut arrival_bins: BTreeMap<u64, Vec<Vec<u8>>> = BTreeMap::new();
    let mut counters = SimCounters {
        post_hal_min_buf_ms: f64::MAX,
        cushion_headroom_min_ms: f64::MAX,
        ..Default::default()
    };

    for rec in tx_ordered {
        counters.packets_tx += 1;
        if rec.codec_mode == TraceCodecMode::SilenceHeartbeat || rec.subframes == 0 {
            counters.dtx_heartbeats_tx += 1;
            if rec.lost {
                counters.packets_lost += 1;
                continue;
            }
            let hdr = WireHeader {
                mode: CodecMode::SilenceHeartbeat,
                subframe_count: rec.subframes,
                encrypted: key.is_some(),
                sequence: rec.seq,
                tx_timestamp_us: (rec.send_ms * 1000.0) as u32,
                primary_len: 0,
                fec_n1_len: 0,
                fec_n2_len: 0,
                host_volume: 100,
                stream_id: 0,
                header_crc16: 0,
            };
            let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
            let pkt_len =
                pack_datagram_with_key(hdr, &[], &[], &[], key.as_ref(), &mut dgram).unwrap();
            let bin = (rec.arrival_ms * 1000.0).round().max(0.0) as u64;
            arrival_bins
                .entry(bin)
                .or_default()
                .push(dgram[..pkt_len].to_vec());
            continue;
        }

        let sf_count = (rec.subframes as usize).clamp(1, 4);
        let base_seq = rec.seq;
        let mut f32_subframes = [[0.0f32; SUBFRAME_STEREO_SAMPLES]; 4];
        let mut i16_subframes = [[0i16; SUBFRAME_STEREO_SAMPLES]; 4];
        let lookahead = match rec.codec_mode {
            TraceCodecMode::OpusRld(_) => OPUS_LOOKAHEAD_MS as f64,
            _ => 0.0,
        };
        for sub_idx in 0..sf_count {
            let s = base_seq.wrapping_add(sub_idx as u16);
            let sf_end_ms = rec.send_ms + ((sub_idx + 1) as f64) * 2.5;
            subframe_cap_ts[s as usize] = sf_end_ms;
            subframe_lookahead_ms[s as usize] = lookahead;
            for i in 0..SUBFRAME_FRAMES {
                let t_sec = (sf_end_ms - ((SUBFRAME_FRAMES - 1 - i) as f64) * (1000.0 / SAMPLE_RATE as f64))
                    / 1000.0;
                let (l, r) = sample_at(config.signal, t_sec, duration_sec);
                f32_subframes[sub_idx][i * 2] = l;
                f32_subframes[sub_idx][i * 2 + 1] = r;
            }
            if rec.codec_mode == TraceCodecMode::Lossless24 {
                for (dst, &v) in i16_subframes[sub_idx]
                    .iter_mut()
                    .zip(f32_subframes[sub_idx].iter())
                {
                    *dst = (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                }
            } else {
                let _ = noise_shaper
                    .quantize_stereo_subframe(&f32_subframes[sub_idx], &mut i16_subframes[sub_idx]);
            }
        }

        let mut primary_bundle = [0u8; MAX_LOSSLESS_PCM24_BYTES * 4 + 12];
        let mut primary_cursor = 0usize;
        let mut subframe_ranges = [(0usize, 0usize); 4];
        let prev_hist = fec_hist;
        let prev_hist_len = fec_hist_len;

        let wire_mode = match rec.codec_mode {
            TraceCodecMode::OpusRld(k) => {
                counters.opus_pkts += 1;
                fec_hist_len = 0;
                if opus_encoder.is_none() || opus_kbps != k {
                    opus_encoder = OpusStreamEncoder::new(k);
                    opus_kbps = k;
                }
                for sub_idx in 0..sf_count {
                    let entry_start = primary_cursor;
                    let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                    let len = opus_encoder
                        .as_mut()
                        .and_then(|e| {
                            e.encode_subframe_f32_for_bundle(
                                &f32_subframes[sub_idx],
                                k,
                                sf_count as u8,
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
                CodecMode::OpusRld
            }
            TraceCodecMode::Lossless16 => {
                counters.lossless16_pkts += 1;
                opus_encoder = None;
                for (sub_idx, sf_pcm) in i16_subframes.iter().take(sf_count).enumerate() {
                    let entry_start = primary_cursor;
                    fec_hist.copy_within(0..3, 1);
                    encode_fec_subframe(sf_pcm, &mut fec_hist[0]);
                    fec_hist_len = (fec_hist_len + 1).min(fec_hist.len());
                    let mut enc = [0u8; MAX_LOSSLESS_SUBFRAME_BYTES];
                    let len = encode_lossless_subframe(sf_pcm, &mut enc);
                    primary_bundle[primary_cursor..primary_cursor + 2]
                        .copy_from_slice(&(len as u16).to_be_bytes());
                    primary_cursor += 2;
                    primary_bundle[primary_cursor..primary_cursor + len]
                        .copy_from_slice(&enc[..len]);
                    primary_cursor += len;
                    subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                }
                CodecMode::StudioLosslessLpc
            }
            TraceCodecMode::Lossless24 => {
                counters.lossless24_pkts += 1;
                opus_encoder = None;
                for sub_idx in 0..sf_count {
                    let entry_start = primary_cursor;
                    fec_hist.copy_within(0..3, 1);
                    encode_fec_subframe(&i16_subframes[sub_idx], &mut fec_hist[0]);
                    fec_hist_len = (fec_hist_len + 1).min(fec_hist.len());
                    let mut enc = [0u8; MAX_LOSSLESS_PCM24_BYTES];
                    let len = encode_lossless_pcm24_subframe(&f32_subframes[sub_idx], &mut enc);
                    primary_bundle[primary_cursor..primary_cursor + 2]
                        .copy_from_slice(&(len as u16).to_be_bytes());
                    primary_cursor += 2;
                    primary_bundle[primary_cursor..primary_cursor + len]
                        .copy_from_slice(&enc[..len]);
                    primary_cursor += len;
                    subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                }
                CodecMode::StudioLosslessLpc
            }
            TraceCodecMode::RawPcm16 => {
                opus_encoder = None;
                for (sub_idx, sf_pcm) in i16_subframes.iter().take(sf_count).enumerate() {
                    let entry_start = primary_cursor;
                    fec_hist.copy_within(0..3, 1);
                    encode_fec_subframe(sf_pcm, &mut fec_hist[0]);
                    fec_hist_len = (fec_hist_len + 1).min(fec_hist.len());
                    let raw_len = SUBFRAME_STEREO_SAMPLES * 2;
                    primary_bundle[primary_cursor..primary_cursor + 2]
                        .copy_from_slice(&(raw_len as u16).to_be_bytes());
                    primary_cursor += 2;
                    for &s in sf_pcm {
                        primary_bundle[primary_cursor..primary_cursor + 2]
                            .copy_from_slice(&s.to_le_bytes());
                        primary_cursor += 2;
                    }
                    subframe_ranges[sub_idx] = (entry_start, primary_cursor);
                }
                CodecMode::RawPcm16
            }
            TraceCodecMode::SilenceHeartbeat => CodecMode::SilenceHeartbeat,
        };

        let opus_red_active = wire_mode == CodecMode::OpusRld && !usb_link;
        if !opus_red_active {
            opus_red.clear();
        }
        let mut fec_pair_1 = [0u8; ADPCM_FEC_BYTES * 2];
        let mut fec_pair_2 = [0u8; ADPCM_FEC_BYTES * 2];
        let (full_n1, full_n2): (&[u8], &[u8]) = if opus_red_active {
            opus_red.fec_slices()
        } else {
            let pair_fec = rec.codec_mode == TraceCodecMode::Lossless16
                && (sf_count == 4
                    || (sf_count >= 2
                        && datagram_fits(primary_cursor, key.is_some(), ADPCM_FEC_BYTES * 4)));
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
            mode: wire_mode,
            subframe_count: sf_count as u8,
            encrypted: key.is_some(),
            sequence: base_seq,
            tx_timestamp_us: (rec.send_ms * 1000.0) as u32,
            primary_len: 0,
            fec_n1_len: 0,
            fec_n2_len: 0,
            host_volume: 100,
            stream_id: 0,
            header_crc16: 0,
        };
        match plan_datagram_with_fec(
            primary_cursor,
            key.is_some(),
            full_n1.len(),
            full_n2.len(),
        ) {
            DatagramPlan::Single { n1, n2 } => {
                if !rec.lost {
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
                    let bin = (rec.arrival_ms * 1000.0).round().max(0.0) as u64;
                    arrival_bins
                        .entry(bin)
                        .or_default()
                        .push(dgram[..pkt_len].to_vec());
                } else {
                    counters.packets_lost += 1;
                }
            }
            DatagramPlan::SplitPerSubframe => {
                counters.mtu_splits += 1;
                if !rec.lost {
                    let bin = (rec.arrival_ms * 1000.0).round().max(0.0) as u64;
                    let entry = arrival_bins.entry(bin).or_default();
                    for (split_idx, &(start, end)) in
                        subframe_ranges.iter().enumerate().take(sf_count)
                    {
                        let mut split_hdr = hdr;
                        split_hdr.subframe_count = 1;
                        split_hdr.sequence = base_seq.wrapping_add(split_idx as u16);
                        let mut dgram = [0u8; MAX_SAFE_UDP_PAYLOAD];
                        let pkt_len = pack_datagram_with_key(
                            split_hdr,
                            &primary_bundle[start..end],
                            &[],
                            &[],
                            key.as_ref(),
                            &mut dgram,
                        )
                        .unwrap();
                        entry.push(dgram[..pkt_len].to_vec());
                    }
                } else {
                    counters.packets_lost += 1;
                }
            }
        }

        if opus_red_active {
            let mut slices: [&[u8]; 4] = [&[]; 4];
            for sub_idx in 0..sf_count {
                let (start, end) = subframe_ranges[sub_idx];
                slices[sub_idx] = &primary_bundle[start + 2..end];
            }
            opus_red.push_packet(base_seq, &slices[..sf_count]);
        }
    }

    let mut rx = ClientRxState::new(config.out_rate_hz, target_buffer_subframes, bt_active, t0);
    rx.gaming_mode_hard_lock = config.gaming;
    rx.core.gaming_lock = rx.gaming_mode_hard_lock;
    let hal_frames = ((config.hal_period_ms * config.out_rate_hz as f64) / 1000.0)
        .round()
        .max(1.0) as usize;
    let hal_period_ms = hal_frames as f64 * 1000.0 / config.out_rate_hz as f64;
    let hal_burst_samples = hal_frames * 2;
    let hal_burst_sf_fixed = rx.samples_to_subframes(hal_burst_samples);
    let hal_margin_sf_fixed = audioshare_client_engine::sim_internals::hal_burst_margin_for_mode(hal_burst_sf_fixed, usb_link, rx.gaming_mode_hard_lock);

    let mut hal_out = vec![0.0f32; hal_burst_samples];
    let mut out_frames: Vec<(f32, f32, f64, Option<f64>)> = Vec::new();
    let mut latencies_ms: Vec<f64> = Vec::new();
    let mut events: Vec<SimEvent> = Vec::new();
    let mut target_buf_samples: Vec<f64> = Vec::with_capacity(8192);

    let mut next_rx_poll_ms = 1.0f64;
    let mut next_clock_sample_ms = 2.5f64;
    let mut next_feedback_ms = 500.0f64;
    let mut next_hal_ms = hal_period_ms;
    let mut arr_iter = arrival_bins.into_iter().peekable();

    loop {
        let next_arr_ms = arr_iter
            .peek()
            .map(|(us, _)| (*us as f64) / 1000.0)
            .unwrap_or(f64::MAX);
        let t_ms = next_arr_ms
            .min(next_rx_poll_ms)
            .min(next_clock_sample_ms)
            .min(next_feedback_ms)
            .min(next_hal_ms);
        if t_ms >= end_ms {
            break;
        }
        let now = sim_now(t_ms);

        let is_rx_poll = (t_ms - next_rx_poll_ms).abs() < 1e-9;
        let has_arr = next_arr_ms <= t_ms + 1e-9;
        if is_rx_poll || has_arr {
            if is_rx_poll {
                next_rx_poll_ms += 1.0;
            }
            let mut batch = Vec::new();
            while let Some(&(us, _)) = arr_iter.peek() {
                if (us as f64) / 1000.0 <= t_ms + 1e-9 {
                    if let Some((_, mut pkts)) = arr_iter.next() {
                        batch.append(&mut pkts);
                    }
                } else {
                    break;
                }
            }
            ingest_arrived_packets(
                &mut batch,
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
                &subframe_cap_ts,
                &subframe_lookahead_ms,
                &mut rx,
                &mut counters,
                &mut events,
            );
            if t_ms >= 1_500.0 {
                target_buf_samples.push(counters.final_target_buffer_ms);
            }
        }

        if (t_ms - next_clock_sample_ms).abs() < 1e-9 {
            next_clock_sample_ms += 2.5;
            step_rx_clock_sample(&mut rx, now, hal_burst_sf_fixed, hal_margin_sf_fixed);
        }

        if (t_ms - next_feedback_ms).abs() < 1e-9 {
            next_feedback_ms += 500.0;
            let _ = step_rx_feedback_window(&mut rx, now, usb_link, bt_active, configured_floor);
        }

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

    let (report, wavs) = analyze_output_with_buffers(
        AnalyzeConfig {
            signal: config.signal,
            out_rate_hz: config.out_rate_hz,
            drift_ppm: 0,
            duration_sec,
        },
        &out_frames,
        &latencies_ms,
        counters,
        config.capture_wavs,
    );

    ReplayOutcome {
        report,
        events,
        wavs,
    }
}

/// Build a synthetic Samsung SM-M356B `v1.0.0-rc.3`-style Wi-Fi trace (`sf=4`,
/// Opus 160k, designed for `HAL=26.67 ms` / `1280`-frame Dolby speaker output):
/// - `[0..3.0s)`: clean 28 ms baseline (`~2 ms` one-way transit + jitter)
/// - `[3.0..4.25s)`: `1250 ms` radio blackout triggering 400-tick `PLC burst resync`
/// - `[6.0..6.12s)`: `120 ms` scan stall arming `scan_shield`
/// - `[6.3..6.82s)` & `[10.0..10.52s)`: `520 ms` AP buffering clumps (`52` `sf=4` packets
///   = `208` subframes dumped in one arrival wave hitting `seq_delta >= 184`)
pub fn synthetic_samsung_rc3_clump_trace(duration_sec: f64) -> Vec<TracePacketRecord> {
    let mut records = Vec::new();
    let total_pkts = ((duration_sec * 100.0).round() as usize).max(1);
    let mut seq: u16 = 0;
    for i in 0..total_pkts {
        let send_ms = (i as f64) * 10.0;
        let in_blackout = (3000.0..4250.0).contains(&send_ms);
        let arrival_ms = if (6000.0..6120.0).contains(&send_ms) {
            6120.5
        } else if (6300.0..6820.0).contains(&send_ms) {
            6820.5
        } else if (10000.0..10520.0).contains(&send_ms) {
            10520.5
        } else {
            let jitter = ((i % 5) as f64) * 0.4;
            send_ms + 1.5 + jitter
        };
        records.push(TracePacketRecord {
            seq,
            send_ms,
            arrival_ms,
            lost: in_blackout,
            subframes: 4,
            codec_mode: TraceCodecMode::OpusRld(160),
        });
        seq = seq.wrapping_add(4);
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_roundtrip_and_synthetic_clump_parse() {
        let synth = synthetic_samsung_rc3_clump_trace(14.0);
        let csv_text = format_trace_csv(&synth);
        let parsed = parse_trace_str(&csv_text).expect("parse formatted trace");
        assert_eq!(parsed.len(), synth.len());
        assert_eq!(parsed[0], synth[0]);
        assert!(parsed.iter().any(|p| p.lost));
        assert!(parsed.iter().any(|p| (p.arrival_ms - p.send_ms) >= 500.0));
    }

    #[test]
    fn parse_trace_rejects_bad_lines() {
        assert!(parse_trace_str("# only comment\n").is_err());
        assert!(parse_trace_str("1,2,3\n").is_err());
        assert!(parse_trace_str("0,10.0,12.0,0,5,opus_160k\n").is_err());
    }
}
