//! Audio quality, temporal smoothness, burstiness, latency, and WAV export
//! metrics for closed-loop simulation verification.

use std::f64::consts::TAU;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::signals::{sample_at, SignalKind};

/// Telemetry and protocol-level event counters accumulated during a run.
#[derive(Clone, Debug, Default)]
pub struct SimCounters {
    pub xruns: u64,
    pub partial_xruns: u64,
    pub plc_frames: u64,
    pub plc_live_frames: u64,
    pub plc_gap_frames: u64,
    pub fec_healed_frames: u64,
    pub primary_frames: u64,
    pub late_dropped_subframes: u64,
    pub resync_stops: u64,
    pub resync_plc_400: u64,
    pub resync_seq_ahead: u64,
    pub backlog_trims: u64,
    pub live_jumps: u64,
    pub codec_switches: u64,
    pub fast_collapses: u64,
    pub lossless24_pkts: u64,
    pub lossless16_pkts: u64,
    pub opus_pkts: u64,
    pub dtx_heartbeats_tx: u64,
    pub packets_tx: u64,
    pub packets_lost: u64,
    pub packets_reordered: u64,
    pub mtu_splits: u64,
    pub host_drops: u64,
    pub final_locked_ppm: i32,
    pub max_consecutive_plc: u16,
    pub final_target_buffer_ms: f64,
    pub target_buf_p95_ms: f64,
    pub target_buf_max_ms: f64,
    pub post_hal_min_buf_ms: f64,
    pub post_hal_below_burst: u64,
    pub red_healed_count: u64,
    pub late_arrival_max_ms: f64,
    pub cushion_headroom_min_ms: f64,
}

/// Summary percentiles for end-to-end audio frame latency (milliseconds).
#[derive(Clone, Debug, Default)]
pub struct LatencyStats {
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub mean_ms: f64,
}

/// Full audio quality, flicker/burstiness, and protocol report.
#[derive(Clone, Debug)]
pub struct QualityReport {
    pub snr_db: f64,
    pub tracked_snr_db: f64,
    pub seg_min_snr_db: f64,
    pub thdn_db: f64,
    pub thdn_pct: f64,
    pub error_rms: f64,
    pub error_rms_dbfs: f64,
    pub peak_glitch_err: f64,
    pub max_d2_jump: f64,
    pub click_count_major: u64,
    pub click_count_micro: u64,
    pub d1_spikes: u64,
    pub rms_flickers: u64,
    pub flux_spikes: u64,
    pub hf_err_db: f64,
    pub silence_gaps: u64,
    pub silence_gap_ms: f64,
    pub burst_events: u64,
    pub cadence_burst_pct: f64,
    pub max_skip_ms: f64,
    pub spectral_lsd_db: f64,
    pub out_of_band_noise_dbfs: f64,
    pub dropout_samples: u64,
    pub idle_noise_dbfs: f64,
    pub idle_peak_dbfs: f64,
    pub latency: LatencyStats,
    pub counters: SimCounters,
    pub lat_tail_p50_ms: f64,
    pub lat_jitter_span_ms: f64,
    pub true_peak_dbfs: f64,
    pub clipped_samples: u64,
    pub switch_clicks: u32,
    pub stereo_crosstalk_db: f64,
    pub lat_p95_ms: f64,
    pub lat_p99_ms: f64,
    pub lat_max_ms: f64,
    pub red_healed_count: u64,
    pub late_drop_count: u64,
    pub late_arrival_max_ms: f64,
    pub cushion_headroom_min_ms: f64,
    pub worst_click_dbfs: f64,
    pub stereo_imbalance_db: f64,
}

/// Alias for [`QualityReport`] exposing deep stream diagnostic telemetry.
pub type SimReport = QualityReport;

impl QualityReport {
    /// Pinpoint the dominant quality/reliability bottleneck for a simulation run:
    /// `partial_xruns`, `late_jitter`, `true_loss`, `plc_artifacts`, or `clean`.
    pub fn bottleneck_summary(&self) -> String {
        let tx = self.counters.packets_tx.max(1);
        let loss_pct = (self.counters.packets_lost as f64) * 100.0 / (tx as f64);
        let total_subframes = self
            .counters
            .primary_frames
            .saturating_add(self.counters.fec_healed_frames)
            .saturating_add(self.counters.plc_frames);
        let sf_per_pkt = ((total_subframes as f64) / (tx as f64)).max(1.0);
        let packets_lost_sf = (self.counters.packets_lost as f64 * sf_per_pkt).max(1.0);
        if self.counters.xruns > 0 || self.counters.partial_xruns > 0 {
            format!(
                "partial_xruns (xruns={}, partial={}, headroom_min={:.1}ms, p99={:.1}ms)",
                self.counters.xruns,
                self.counters.partial_xruns,
                self.cushion_headroom_min_ms,
                self.lat_p99_ms,
            )
        } else if self.late_drop_count > 0
            && ((self.late_drop_count as f64) >= packets_lost_sf * 0.5
                || self.late_arrival_max_ms >= 15.0
                || self.lat_jitter_span_ms >= 35.0)
        {
            format!(
                "late_jitter (late_drops={}, late_max={:.1}ms, p95-p50={:.1}ms, p99={:.1}ms)",
                self.late_drop_count,
                self.late_arrival_max_ms,
                self.lat_jitter_span_ms,
                self.lat_p99_ms,
            )
        } else if self.counters.packets_lost > 0
            && (loss_pct >= 2.0
                || (self.counters.plc_frames > 0
                    && packets_lost_sf >= (self.counters.plc_frames as f64) * 0.5))
        {
            format!(
                "true_loss (lost={}/{} [{:.1}%], red_healed={}, plc={}, snr={:.1}dB)",
                self.counters.packets_lost,
                self.counters.packets_tx,
                loss_pct,
                self.red_healed_count,
                self.counters.plc_frames,
                self.tracked_snr_db,
            )
        } else if self.counters.plc_frames > 0
            || self.click_count_major > 0
            || self.switch_clicks > 0
        {
            format!(
                "plc_artifacts (plc={}, max_consec={}, clicks={}, sw_clicks={}, worst_click={:.1}dBFS)",
                self.counters.plc_frames,
                self.counters.max_consecutive_plc,
                self.click_count_major,
                self.switch_clicks,
                self.worst_click_dbfs,
            )
        } else {
            format!(
                "clean (snr={:.1}dB, p95={:.1}ms, p99={:.1}ms, headroom_min={:.1}ms)",
                self.tracked_snr_db,
                self.lat_p95_ms,
                self.lat_p99_ms,
                self.cushion_headroom_min_ms,
            )
        }
    }
}

/// Time-aligned interleaved stereo buffers (reference, output, and error diff).
#[derive(Clone, Debug)]
pub struct AlignedWavBuffers {
    pub ref_stereo: Vec<f32>,
    pub out_stereo: Vec<f32>,
    pub diff_stereo: Vec<f32>,
}

/// Supported WAV sample encodings for [`write_wav`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavFormat {
    Pcm16,
    Float32,
}

/// Write an interleaved `f32` audio buffer to a standard RIFF/WAVE file
/// without external crate dependencies.
pub fn write_wav(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    format: WavFormat,
    samples: &[f32],
) -> io::Result<()> {
    if channels == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "channel count must be >= 1",
        ));
    }
    let file = File::create(path)?;
    let mut w = BufWriter::new(file);
    let (audio_format, bits_per_sample): (u16, u16) = match format {
        WavFormat::Pcm16 => (1, 16),
        WavFormat::Float32 => (3, 32),
    };
    let bytes_per_sample = (bits_per_sample / 8) as u32;
    let data_bytes = (samples.len() as u64)
        .checked_mul(bytes_per_sample as u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "WAV size exceeds 4 GiB"))?;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate
        .saturating_mul(channels as u32)
        .saturating_mul(bytes_per_sample);
    let block_align = channels.saturating_mul(bits_per_sample / 8);

    w.write_all(b"RIFF")?;
    w.write_all(&riff_size.to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&audio_format.to_le_bytes())?;
    w.write_all(&channels.to_le_bytes())?;
    w.write_all(&sample_rate.to_le_bytes())?;
    w.write_all(&byte_rate.to_le_bytes())?;
    w.write_all(&block_align.to_le_bytes())?;
    w.write_all(&bits_per_sample.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;

    match format {
        WavFormat::Pcm16 => {
            for &s in samples {
                let q = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                w.write_all(&q.to_le_bytes())?;
            }
        }
        WavFormat::Float32 => {
            for &s in samples {
                let v = if s.is_finite() { s } else { 0.0 };
                w.write_all(&v.to_le_bytes())?;
            }
        }
    }
    w.flush()
}

/// Simple radix-2 Cooley-Tukey FFT (in-place, power-of-2 length).
fn fft_radix2(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = -TAU / (len as f64);
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        let mut i = 0;
        while i < n {
            let mut w_re = 1.0f64;
            let mut w_im = 0.0f64;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
            }
            i += len;
        }
        len <<= 1;
    }
}

/// Nearest-rank percentile helper on a sorted slice (`p` in `[0.0, 1.0]`).
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Compute latency percentiles and mean from end-to-end sample latencies (ms).
pub fn compute_latency_stats(samples_ms: &[f64]) -> LatencyStats {
    if samples_ms.is_empty() {
        return LatencyStats::default();
    }
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mean_ms = sorted.iter().sum::<f64>() / (sorted.len() as f64);
    LatencyStats {
        min_ms: sorted[0],
        p50_ms: percentile(&sorted, 0.50),
        p95_ms: percentile(&sorted, 0.95),
        p99_ms: percentile(&sorted, 0.99),
        max_ms: sorted[sorted.len() - 1],
        mean_ms,
    }
}

fn compute_dropout_and_idle(
    signal: SignalKind,
    out_rate_hz: u32,
    active: &[(f32, f32, f64, Option<f64>)],
) -> (u64, f64, f64) {
    let mut dropout_samples = 0u64;
    let mut silent_run = 0usize;
    let min_dropout_run = (out_rate_hz as usize / 1000).max(1);
    let mut idle_sq_sum = 0.0f64;
    let mut idle_peak = 0.0f64;
    for &(l, r, _, _) in active {
        let al = (l as f64).abs();
        let ar = (r as f64).abs();
        idle_sq_sum += (l as f64) * (l as f64) + (r as f64) * (r as f64);
        idle_peak = idle_peak.max(al).max(ar);
        if !signal.is_silent_signal() && !matches!(signal, SignalKind::Transient) {
            if al < 1e-4 && ar < 1e-4 {
                silent_run += 1;
            } else {
                if silent_run >= min_dropout_run {
                    dropout_samples += silent_run as u64;
                }
                silent_run = 0;
            }
        }
    }
    if silent_run >= min_dropout_run {
        dropout_samples += silent_run as u64;
    }
    let idle_rms = (idle_sq_sum / ((active.len().max(1) * 2) as f64)).sqrt();
    (
        dropout_samples,
        20.0 * (idle_rms + 1e-12).log10(),
        20.0 * (idle_peak + 1e-12).log10(),
    )
}

fn detect_clicks_and_spikes(
    signal: SignalKind,
    out_rate_hz: u32,
    active: &[(f32, f32, f64, Option<f64>)],
    codec_switch_times_ms: &[f64],
) -> (f64, u64, u64, u64, u32, f64) {
    let d1_thresh = (signal.expected_max_d1(out_rate_hz) * 2.2 + 0.015).max(0.015);
    let expected_d2 = signal.expected_max_d2(out_rate_hz);
    let major_thresh = (expected_d2 * 2.5 + 0.015).max(0.015);
    let micro_thresh = (expected_d2 * 2.0 + 0.0025).max(0.0025);
    let debounce_frames = (out_rate_hz as usize / 1000).max(1);
    let mut max_d2_jump = 0.0f64;
    let mut max_excess_d2 = 0.0f64;
    let mut click_count_major = 0u64;
    let mut click_count_micro = 0u64;
    let mut d1_spikes = 0u64;
    let mut last_major_idx = 0usize;
    let mut last_micro_idx = 0usize;
    let mut last_d1_idx = 0usize;
    let mut last_switch_idx = 0usize;
    let mut switch_clicks = 0u32;

    for i in 2..active.len() {
        let d1 = (active[i].0 as f64 - active[i - 1].0 as f64)
            .abs()
            .max((active[i].1 as f64 - active[i - 1].1 as f64).abs());
        let d2 = (active[i].0 as f64 - 2.0 * active[i - 1].0 as f64 + active[i - 2].0 as f64)
            .abs()
            .max(
                (active[i].1 as f64 - 2.0 * active[i - 1].1 as f64 + active[i - 2].1 as f64)
                    .abs(),
            );
        max_d2_jump = max_d2_jump.max(d2);
        max_excess_d2 = max_excess_d2.max((d2 - expected_d2).max(0.0));
        if !matches!(signal, SignalKind::Transient | SignalKind::Silence) {
            let mut any_glitch = false;
            if d1 > d1_thresh && (last_d1_idx == 0 || i - last_d1_idx >= debounce_frames) {
                d1_spikes += 1;
                last_d1_idx = i;
                any_glitch = true;
            }
            if d2 > major_thresh && (last_major_idx == 0 || i - last_major_idx >= debounce_frames) {
                click_count_major += 1;
                last_major_idx = i;
                any_glitch = true;
            }
            if d2 > micro_thresh && (last_micro_idx == 0 || i - last_micro_idx >= debounce_frames) {
                click_count_micro += 1;
                last_micro_idx = i;
                any_glitch = true;
            }
            if any_glitch
                && !codec_switch_times_ms.is_empty()
                && (last_switch_idx == 0 || i - last_switch_idx >= debounce_frames)
            {
                let t_out = active[i].2;
                let t_src_opt = active[i].3;
                let near_switch = codec_switch_times_ms.iter().any(|&sw_t| {
                    (t_out - sw_t).abs() <= 25.0
                        || t_src_opt.is_some_and(|t_src| (t_src - sw_t).abs() <= 25.0)
                });
                if near_switch {
                    switch_clicks = switch_clicks.saturating_add(1);
                    last_switch_idx = i;
                }
            }
        }
    }
    let worst_click_dbfs = if max_excess_d2 > 1e-6 {
        20.0 * max_excess_d2.log10()
    } else {
        -120.0
    };
    (
        max_d2_jump,
        click_count_major,
        click_count_micro,
        d1_spikes,
        switch_clicks,
        worst_click_dbfs,
    )
}

fn fit_linear_tsrc(
    slice: &[(f32, f32, f64, Option<f64>)],
    fallback_lat_ms: f64,
) -> (f64, f64) {
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut sum_xx = 0.0f64;
    let mut sum_xy = 0.0f64;
    let mut count = 0usize;
    for &(_, _, t_out, t_src_opt) in slice {
        if let Some(t_src) = t_src_opt {
            sum_x += t_out;
            sum_y += t_src;
            sum_xx += t_out * t_out;
            sum_xy += t_out * t_src;
            count += 1;
        }
    }
    if count > 10 {
        let n = count as f64;
        let denom = n * sum_xx - sum_x * sum_x;
        if denom.abs() > 1e-12 {
            let a = (n * sum_xy - sum_x * sum_y) / denom;
            let b = (sum_y - a * sum_x) / n;
            if (a - 1.0).abs() < 0.005 {
                return (a, b);
            }
        }
    }
    (1.0, -fallback_lat_ms)
}

fn refine_phase_offsets(
    signal: SignalKind,
    duration_sec: f64,
    host_clock_scale: f64,
    active: &[(f32, f32, f64, Option<f64>)],
    win_fits: &[(f64, f64)],
    win_frames: usize,
) -> (f64, f64) {
    if signal.is_silent_signal() || active.len() < 4096 {
        return (0.0, 0.0);
    }
    let probe_start = active.len() / 2;
    let probe_len = 2048.min(active.len() - probe_start);
    let probe = &active[probe_start..probe_start + probe_len];
    let (slope, intercept) = win_fits[probe_start / win_frames];

    let search_fit = |steps: std::ops::RangeInclusive<i32>, base: f64, step_ms: f64| -> f64 {
        let mut best_off = base;
        let mut best_corr = f64::MIN;
        for step in steps {
            let off_ms = base + (step as f64) * step_ms;
            let mut err2 = 0.0f64;
            for &(l, r, t_out, _) in probe {
                let t_src_sec = ((slope * t_out + intercept + off_ms) / 1000.0) * host_clock_scale;
                let (rl, rr) = sample_at(signal, t_src_sec, duration_sec);
                let dl = l as f64 - rl as f64;
                let dr = r as f64 - rr as f64;
                err2 += dl * dl + dr * dr;
            }
            if -err2 > best_corr {
                best_corr = -err2;
                best_off = off_ms;
            }
        }
        best_off
    };
    let coarse_fit = search_fit(-120..=120, 0.0, 0.05);
    let best_offset_ms = search_fit(-50..=50, coarse_fit, 0.001);

    let search_tracked = |steps: std::ops::RangeInclusive<i32>, base: f64, step_ms: f64| -> f64 {
        let mut best_off = base;
        let mut best_corr = f64::MIN;
        for step in steps {
            let off_ms = base + (step as f64) * step_ms;
            let mut err2 = 0.0f64;
            for &(l, r, _, t_src_opt) in probe {
                if let Some(t_src) = t_src_opt {
                    let t_src_sec = ((t_src + off_ms) / 1000.0) * host_clock_scale;
                    let (rl, rr) = sample_at(signal, t_src_sec, duration_sec);
                    let dl = l as f64 - rl as f64;
                    let dr = r as f64 - rr as f64;
                    err2 += dl * dl + dr * dr;
                }
            }
            if -err2 > best_corr {
                best_corr = -err2;
                best_off = off_ms;
            }
        }
        best_off
    };
    let coarse_tracked = search_tracked(-100..=100, 0.0, 0.01);
    let best_tracked_off_ms = search_tracked(-20..=20, coarse_tracked, 0.0005);

    (best_offset_ms, best_tracked_off_ms)
}

fn compute_thdn(
    signal: SignalKind,
    out_rate_hz: u32,
    host_clock_scale: f64,
    active: &[(f32, f32, f64, Option<f64>)],
    seg_frames: usize,
) -> (f64, f64) {
    if !matches!(signal, SignalKind::Sine1k | SignalKind::QuietSine1k) || active.len() < seg_frames
    {
        return (0.0, 0.0);
    }
    let mut fund_sq = 0.0f64;
    let mut res_sq = 0.0f64;
    let f_base = 997.0 * host_clock_scale;
    for chunk in active.chunks_exact(seg_frames) {
        let n = chunk.len() as f64;
        let fit_freq = |f_try: f64| -> (f64, f64, f64, f64) {
            let (mut cc, mut ss, mut cs, mut c1, mut s1) = (0.0, 0.0, 0.0, 0.0, 0.0);
            let (mut yc, mut ys, mut y1) = (0.0, 0.0, 0.0);
            let w = TAU * f_try / (out_rate_hz as f64);
            let (dw_s, dw_c) = w.sin_cos();
            let ang0 = TAU * f_try * (chunk[0].2 / 1000.0);
            let (mut s, mut c) = ang0.sin_cos();
            for &(l, _, _, _) in chunk {
                let y = l as f64;
                cc += c * c;
                ss += s * s;
                cs += c * s;
                c1 += c;
                s1 += s;
                yc += y * c;
                ys += y * s;
                y1 += y;
                let nc = c * dw_c - s * dw_s;
                let ns = s * dw_c + c * dw_s;
                c = nc;
                s = ns;
            }
            let mut m = [[cc, cs, c1, yc], [cs, ss, s1, ys], [c1, s1, n, y1]];
            for col in 0..3 {
                let mut piv = col;
                for row in (col + 1)..3 {
                    if m[row][col].abs() > m[piv][col].abs() {
                        piv = row;
                    }
                }
                m.swap(col, piv);
                let diag = m[col][col];
                if diag.abs() < 1e-12 {
                    return (f64::MAX, 0.0, 0.0, 0.0);
                }
                for cell in &mut m[col][col..4] {
                    *cell /= diag;
                }
                let piv_row = m[col];
                for (row_idx, row_vals) in m.iter_mut().enumerate() {
                    if row_idx != col {
                        let f = row_vals[col];
                        for j in col..4 {
                            row_vals[j] -= f * piv_row[j];
                        }
                    }
                }
            }
            let (a, b, dc) = (m[0][3], m[1][3], m[2][3]);
            let mut r2 = 0.0f64;
            let (mut s, mut c) = ang0.sin_cos();
            for &(l, _, _, _) in chunk {
                let res = (l as f64) - (a * c + b * s) - dc;
                r2 += res * res;
                let nc = c * dw_c - s * dw_s;
                let ns = s * dw_c + c * dw_s;
                c = nc;
                s = ns;
            }
            (r2, a, b, dc)
        };
        let mut best_f = f_base;
        let mut best_r2 = f64::MAX;
        let mut best_abc = (0.0, 0.0, 0.0);
        for step in -30..=30 {
            let f_try = f_base * (1.0 + step as f64 * 40e-6);
            let (r2, a, b, dc) = fit_freq(f_try);
            if r2 < best_r2 {
                best_r2 = r2;
                best_f = f_try;
                best_abc = (a, b, dc);
            }
        }
        let f_coarse = best_f;
        for step in -20..=20 {
            let f_try = f_coarse * (1.0 + step as f64 * 2e-6);
            let (r2, a, b, dc) = fit_freq(f_try);
            if r2 < best_r2 {
                best_r2 = r2;
                best_f = f_try;
                best_abc = (a, b, dc);
            }
        }
        let (a, b, dc) = best_abc;
        for &(l, _, t_out, _) in chunk {
            let ang = TAU * best_f * (t_out / 1000.0);
            let fit = a * ang.cos() + b * ang.sin();
            let res = (l as f64) - fit - dc;
            fund_sq += fit * fit;
            res_sq += res * res;
        }
    }
    let ratio = (res_sq / (fund_sq + 1e-18)).sqrt();
    (20.0 * (ratio + 1e-12).log10(), ratio * 100.0)
}

fn compute_spectral_metrics(
    signal: SignalKind,
    out_rate_hz: u32,
    out_aligned: &[f64],
    ref_aligned: &[f64],
    tracked_ref_l: &[f64],
) -> (f64, f64, u64, f64) {
    let fft_n = 2048usize;
    let mut lsd_sum = 0.0f64;
    let mut lsd_frames = 0usize;
    let mut oob_sq = 0.0f64;
    let mut oob_bins = 0usize;
    if out_aligned.len() >= fft_n {
        let hann: Vec<f64> = (0..fft_n)
            .map(|i| 0.5 * (1.0 - (TAU * i as f64 / (fft_n as f64)).cos()))
            .collect();
        let hann_norm: f64 = hann.iter().map(|w| w * w).sum();
        let max_bin = ((20_000.0 * fft_n as f64) / (out_rate_hz as f64))
            .floor()
            .min((fft_n / 2 - 1) as f64) as usize;
        let min_bin = ((20.0 * fft_n as f64) / (out_rate_hz as f64)).ceil() as usize;
        let oob_start_bin = ((20_000.0 * fft_n as f64) / (out_rate_hz as f64))
            .ceil()
            .max(((16_000.0 * fft_n as f64) / (out_rate_hz as f64)).ceil())
            as usize;

        let mut re_out = vec![0.0f64; fft_n];
        let mut im_out = vec![0.0f64; fft_n];
        let mut re_ref = vec![0.0f64; fft_n];
        let mut im_ref = vec![0.0f64; fft_n];

        let mut start = 0usize;
        while start + fft_n <= out_aligned.len() && lsd_frames < 32 {
            for i in 0..fft_n {
                let w = hann[i];
                re_out[i] = out_aligned[start + i] * w;
                im_out[i] = 0.0;
                re_ref[i] = ref_aligned[start + i] * w;
                im_ref[i] = 0.0;
            }
            fft_radix2(&mut re_out, &mut im_out);
            fft_radix2(&mut re_ref, &mut im_ref);

            let mut frame_peak = 0.0f64;
            let mut frame_non_finite = false;
            for k in min_bin..=max_bin {
                let p_ref =
                    (re_ref[k] * re_ref[k] + im_ref[k] * im_ref[k]) / (hann_norm * fft_n as f64);
                if !p_ref.is_finite() {
                    frame_non_finite = true;
                    break;
                }
                if p_ref > frame_peak {
                    frame_peak = p_ref;
                }
            }
            let bin_floor = (frame_peak * 1e-8).max(1e-12);
            let mut bin_diff_sq = 0.0f64;
            let mut bin_count = 0usize;
            if frame_non_finite {
                bin_diff_sq = f64::NAN;
                bin_count = 1;
            } else {
                for k in min_bin..=max_bin {
                    let p_out = (re_out[k] * re_out[k] + im_out[k] * im_out[k])
                        / (hann_norm * fft_n as f64);
                    let p_ref = (re_ref[k] * re_ref[k] + im_ref[k] * im_ref[k])
                        / (hann_norm * fft_n as f64);
                    if !p_out.is_finite() || !p_ref.is_finite() {
                        bin_diff_sq = f64::NAN;
                        bin_count = 1;
                        break;
                    }
                    let d =
                        10.0 * p_out.max(bin_floor).log10() - 10.0 * p_ref.max(bin_floor).log10();
                    bin_diff_sq += d * d;
                    bin_count += 1;
                }
            }
            if bin_count > 0 {
                lsd_sum += (bin_diff_sq / (bin_count as f64)).sqrt();
                lsd_frames += 1;
            }
            if oob_start_bin < fft_n / 2 {
                for k in oob_start_bin..(fft_n / 2) {
                    let p_out = (re_out[k] * re_out[k] + im_out[k] * im_out[k])
                        / (hann_norm * fft_n as f64);
                    oob_sq += p_out;
                    oob_bins += 1;
                }
            }
            start += fft_n;
        }
    }
    let spectral_lsd_db = if lsd_frames > 0 {
        lsd_sum / (lsd_frames as f64)
    } else {
        0.0
    };
    let out_of_band_noise_dbfs = if oob_bins > 0 {
        10.0 * (oob_sq / (lsd_frames.max(1) as f64) + 1e-14).log10()
    } else {
        -140.0
    };

    let mut flux_spikes = 0u64;
    let mut hf_err_sum = 0.0f64;
    let mut hf_ref_sum = 0.0f64;
    let mut tot_ref_sum = 0.0f64;
    let flux_n = 256usize;
    if !signal.is_silent_signal()
        && !matches!(signal, SignalKind::Transient)
        && out_aligned.len() >= flux_n * 2
    {
        let hann256: Vec<f64> = (0..flux_n)
            .map(|i| 0.5 * (1.0 - (TAU * i as f64 / (flux_n as f64)).cos()))
            .collect();
        let hf_lo = ((2_000.0 * flux_n as f64) / (out_rate_hz as f64)).ceil() as usize;
        let hf_hi = ((18_000.0 * flux_n as f64) / (out_rate_hz as f64))
            .floor()
            .min((flux_n / 2 - 1) as f64) as usize;
        let mut prev_out_mag = vec![0.0f64; flux_n / 2];
        let mut prev_ref_mag = vec![0.0f64; flux_n / 2];
        let mut have_prev = false;
        let mut re_e = vec![0.0f64; flux_n];
        let mut im_e = vec![0.0f64; flux_n];
        let mut re_r = vec![0.0f64; flux_n];
        let mut im_r = vec![0.0f64; flux_n];
        let mut re_o = vec![0.0f64; flux_n];
        let mut im_o = vec![0.0f64; flux_n];

        let mut start = 0usize;
        while start + flux_n <= out_aligned.len() {
            for i in 0..flux_n {
                let w = hann256[i];
                let o = out_aligned[start + i];
                let r = tracked_ref_l[start + i];
                re_o[i] = o * w;
                im_o[i] = 0.0;
                re_r[i] = r * w;
                im_r[i] = 0.0;
                re_e[i] = (o - r) * w;
                im_e[i] = 0.0;
            }
            fft_radix2(&mut re_o, &mut im_o);
            fft_radix2(&mut re_r, &mut im_r);
            fft_radix2(&mut re_e, &mut im_e);

            for k in 1..(flux_n / 2) {
                let pr = (re_r[k] * re_r[k] + im_r[k] * im_r[k]) / ((flux_n * flux_n) as f64);
                tot_ref_sum += pr;
            }
            let mut flux_o = 0.0f64;
            let mut flux_r = 0.0f64;
            for k in hf_lo..=hf_hi {
                let mo = (re_o[k] * re_o[k] + im_o[k] * im_o[k]).sqrt() / (flux_n as f64);
                let mr = (re_r[k] * re_r[k] + im_r[k] * im_r[k]).sqrt() / (flux_n as f64);
                let pe = (re_e[k] * re_e[k] + im_e[k] * im_e[k]) / ((flux_n * flux_n) as f64);
                let pr = (re_r[k] * re_r[k] + im_r[k] * im_r[k]) / ((flux_n * flux_n) as f64);
                hf_err_sum += pe;
                hf_ref_sum += pr;
                if have_prev {
                    flux_o += (mo - prev_out_mag[k]).abs();
                    flux_r += (mr - prev_ref_mag[k]).abs();
                }
                prev_out_mag[k] = mo;
                prev_ref_mag[k] = mr;
            }
            if have_prev && flux_o > flux_r * 3.0 + 0.012 {
                flux_spikes += 1;
            }
            have_prev = true;
            start += flux_n;
        }
    }
    let hf_denom = if hf_ref_sum > 0.01 * tot_ref_sum {
        hf_ref_sum
    } else {
        tot_ref_sum
    };
    let hf_err_db = if hf_denom > 1e-12 {
        10.0 * (hf_err_sum / (hf_denom + 1e-18) + 1e-12).log10()
    } else {
        -120.0
    };
    (
        spectral_lsd_db,
        out_of_band_noise_dbfs,
        flux_spikes,
        hf_err_db,
    )
}

/// Metadata describing the signal and sample rate for [`analyze_output_with_buffers`].
#[derive(Clone, Copy, Debug)]
pub struct AnalyzeConfig {
    pub signal: SignalKind,
    pub out_rate_hz: u32,
    pub drift_ppm: i32,
    pub duration_sec: f64,
}

/// Evaluate rendered stereo output frames against `cfg.signal` and optionally
/// emit aligned stereo WAV buffers (`ref`, `out`, `diff`).
pub fn analyze_output_with_buffers(
    cfg: AnalyzeConfig,
    out_frames: &[(f32, f32, f64, Option<f64>)],
    latencies_ms: &[f64],
    counters: SimCounters,
    capture_wavs: bool,
) -> (QualityReport, Option<AlignedWavBuffers>) {
    analyze_output_with_events(cfg, out_frames, latencies_ms, counters, capture_wavs, &[])
}

/// Evaluate rendered stereo output frames against `cfg.signal`, incorporating
/// `CodecSwitch` timestamps (ms) for switch-click attribution.
pub fn analyze_output_with_events(
    cfg: AnalyzeConfig,
    out_frames: &[(f32, f32, f64, Option<f64>)],
    latencies_ms: &[f64],
    counters: SimCounters,
    capture_wavs: bool,
    codec_switch_times_ms: &[f64],
) -> (QualityReport, Option<AlignedWavBuffers>) {
    let signal = cfg.signal;
    let out_rate_hz = cfg.out_rate_hz;
    let drift_ppm = cfg.drift_ppm;
    let duration_sec = cfg.duration_sec;
    let host_clock_scale = 1.0 + (drift_ppm as f64) * 1e-6;
    let latency = compute_latency_stats(latencies_ms);
    let total = out_frames.len();
    let warmup_frames = ((1.5 * out_rate_hz as f64) as usize).min(total / 4);
    let active = &out_frames[warmup_frames..];

    let (dropout_samples, idle_noise_dbfs, idle_peak_dbfs) =
        compute_dropout_and_idle(signal, out_rate_hz, active);
    let (
        max_d2_jump,
        click_count_major,
        click_count_micro,
        d1_spikes,
        switch_clicks,
        worst_click_dbfs,
    ) = detect_clicks_and_spikes(signal, out_rate_hz, active, codec_switch_times_ms);

    let mut peak_abs = 0.0f64;
    let mut clipped_samples = 0u64;
    for &(l, r, _, _) in out_frames {
        let al = (l as f64).abs();
        let ar = (r as f64).abs();
        peak_abs = peak_abs.max(al).max(ar);
        if al >= 0.9995 {
            clipped_samples += 1;
        }
        if ar >= 0.9995 {
            clipped_samples += 1;
        }
    }
    let true_peak_dbfs = 20.0 * (peak_abs + 1e-12).log10();

    let lat_tail_p50_ms = if let Some(last) = out_frames.last() {
        let tail_start_ms = (last.2 - 3_000.0).max(0.0);
        let mut tail_lats: Vec<f64> = out_frames
            .iter()
            .filter_map(|&(_, _, out_t, ts_opt)| {
                if out_t >= tail_start_ms {
                    ts_opt.map(|src_t| (out_t - src_t).max(0.0))
                } else {
                    None
                }
            })
            .collect();
        if tail_lats.is_empty() {
            latency.p50_ms
        } else {
            tail_lats.sort_by(|a, b| a.total_cmp(b));
            percentile(&tail_lats, 0.50)
        }
    } else {
        0.0
    };
    let lat_jitter_span_ms = (latency.p95_ms - latency.p50_ms).max(0.0);

    let win_frames = (out_rate_hz as usize / 2).max(1);
    let mut win_fits: Vec<(f64, f64)> = Vec::with_capacity(active.len() / win_frames + 1);
    for chunk in active.chunks(win_frames) {
        win_fits.push(fit_linear_tsrc(chunk, latency.p50_ms));
    }
    let (best_offset_ms, best_tracked_off_ms) = refine_phase_offsets(
        signal,
        duration_sec,
        host_clock_scale,
        active,
        &win_fits,
        win_frames,
    );

    let mut sig_sq = 0.0f64;
    let mut err_sq = 0.0f64;
    let mut tracked_sig_sq = 0.0f64;
    let mut tracked_err_sq = 0.0f64;
    let mut peak_glitch_err = 0.0f64;
    let seg_frames = (out_rate_hz as usize / 10).max(1);
    let mut seg_min_snr_db = f64::INFINITY;
    let mut seg_sig_sq = 0.0f64;
    let mut seg_err_sq = 0.0f64;
    let mut seg_count = 0usize;

    let mut ref_aligned = Vec::with_capacity(active.len());
    let mut out_aligned = Vec::with_capacity(active.len());
    let mut tracked_ref_l = Vec::with_capacity(active.len());

    let mut wav_bufs = if capture_wavs {
        Some(AlignedWavBuffers {
            ref_stereo: Vec::with_capacity(active.len() * 2),
            out_stereo: Vec::with_capacity(active.len() * 2),
            diff_stereo: Vec::with_capacity(active.len() * 2),
        })
    } else {
        None
    };

    let slot_frames = ((out_rate_hz as f64) * 0.0025).round().max(1.0) as usize;
    let mut slot_out_sq = 0.0f64;
    let mut slot_ref_sq = 0.0f64;
    let mut slot_count = 0usize;
    let mut rms_flickers = 0u64;
    let mut silence_gaps = 0u64;
    let mut silence_gap_ms = 0.0f64;
    let mut in_silence_gap = false;
    let mut in_deep_fade = false;
    let mut burst_events = 0u64;

    let mut max_skip_ms = 0.0f64;
    let mut prev_valid_pair: Option<(f64, f64)> = None;
    let cadence_frames = (out_rate_hz as usize / 100).max(1);
    let mut cad_start: Option<(f64, f64)> = None;
    let mut cad_end: Option<(f64, f64)> = None;
    let mut cad_valid_count = 0usize;
    let mut cad_frame_idx = 0usize;
    let mut cad_total_blocks = 0u64;
    let mut cad_burst_blocks = 0u64;
    let mut xtalk_active_sq = 0.0f64;
    let mut xtalk_bleed_sq = 0.0f64;
    let mut xtalk_frames = 0u64;
    let mut out_l_sq = 0.0f64;
    let mut out_r_sq = 0.0f64;
    let mut ref_l_sq = 0.0f64;
    let mut ref_r_sq = 0.0f64;

    for (idx, &(l, r, t_out, t_src_opt)) in active.iter().enumerate() {
        let (slope, intercept) = win_fits[idx / win_frames];
        let t_src_sec = ((slope * t_out + intercept + best_offset_ms) / 1000.0) * host_clock_scale;
        let (rl, rr) = sample_at(signal, t_src_sec, duration_sec);
        ref_aligned.push(rl as f64);
        out_aligned.push(l as f64);

        let dl = l as f64 - rl as f64;
        let dr = r as f64 - rr as f64;
        if let Some(ref mut wb) = wav_bufs {
            wb.ref_stereo.push(rl);
            wb.ref_stereo.push(rr);
            wb.out_stereo.push(l);
            wb.out_stereo.push(r);
            wb.diff_stereo.push(l - rl);
            wb.diff_stereo.push(r - rr);
        }
        out_l_sq += (l as f64) * (l as f64);
        out_r_sq += (r as f64) * (r as f64);
        ref_l_sq += (rl as f64) * (rl as f64);
        ref_r_sq += (rr as f64) * (rr as f64);
        let s2 = (rl as f64) * (rl as f64) + (rr as f64) * (rr as f64);
        let e2 = dl * dl + dr * dr;
        sig_sq += s2;
        err_sq += e2;
        peak_glitch_err = peak_glitch_err.max(dl.abs()).max(dr.abs());

        let (trl, trr) = if let Some(t_src) = t_src_opt {
            let t_exact = ((t_src + best_tracked_off_ms) / 1000.0) * host_clock_scale;
            let (trl, trr) = sample_at(signal, t_exact, duration_sec);
            let trl_abs = (trl as f64).abs();
            let trr_abs = (trr as f64).abs();
            if trl_abs > 0.05 && trr_abs < 1e-6 {
                let (_, r_prev) = sample_at(signal, t_exact - 0.015, duration_sec);
                let (_, r_next) = sample_at(signal, t_exact + 0.015, duration_sec);
                if (r_prev as f64).abs() < 1e-6 && (r_next as f64).abs() < 1e-6 {
                    xtalk_active_sq += (l as f64) * (l as f64);
                    xtalk_bleed_sq += (r as f64) * (r as f64);
                    xtalk_frames += 1;
                }
            } else if trr_abs > 0.05 && trl_abs < 1e-6 {
                let (l_prev, _) = sample_at(signal, t_exact - 0.015, duration_sec);
                let (l_next, _) = sample_at(signal, t_exact + 0.015, duration_sec);
                if (l_prev as f64).abs() < 1e-6 && (l_next as f64).abs() < 1e-6 {
                    xtalk_active_sq += (r as f64) * (r as f64);
                    xtalk_bleed_sq += (l as f64) * (l as f64);
                    xtalk_frames += 1;
                }
            }
            let tdl = l as f64 - trl as f64;
            let tdr = r as f64 - trr as f64;
            tracked_sig_sq += (trl as f64) * (trl as f64) + (trr as f64) * (trr as f64);
            tracked_err_sq += tdl * tdl + tdr * tdr;

            if let Some((prev_out, prev_src)) = prev_valid_pair {
                let dt_out = t_out - prev_out;
                let dt_src = t_src - prev_src;
                if dt_out > 0.0 {
                    let jump = dt_src - dt_out;
                    if jump > 2.5 && jump > max_skip_ms {
                        max_skip_ms = jump;
                    }
                }
            }
            prev_valid_pair = Some((t_out, t_src));
            if cad_start.is_none() {
                cad_start = Some((t_out, t_src));
            }
            cad_end = Some((t_out, t_src));
            cad_valid_count += 1;
            (trl, trr)
        } else {
            tracked_sig_sq += s2;
            tracked_err_sq += (l as f64) * (l as f64) + (r as f64) * (r as f64) + 1e-6;
            (rl, rr)
        };
        tracked_ref_l.push(trl as f64);

        slot_out_sq += (l as f64) * (l as f64) + (r as f64) * (r as f64);
        slot_ref_sq += (trl as f64) * (trl as f64) + (trr as f64) * (trr as f64);
        slot_count += 1;
        if slot_count >= slot_frames {
            if !signal.is_silent_signal() && !matches!(signal, SignalKind::Transient) {
                let denom = (slot_count * 2) as f64;
                let out_rms = (slot_out_sq / denom).sqrt();
                let ref_rms = (slot_ref_sq / denom).sqrt();
                if ref_rms > 0.002 {
                    let ratio_db = 20.0 * ((out_rms + 1e-6) / (ref_rms + 1e-6)).log10();
                    if !(-6.0..=3.5).contains(&ratio_db) {
                        rms_flickers += 1;
                    }
                    let is_silent_slot = out_rms < 0.0005;
                    if is_silent_slot {
                        if !in_silence_gap {
                            silence_gaps += 1;
                            in_silence_gap = true;
                        }
                        silence_gap_ms += (slot_count as f64) * 1000.0 / (out_rate_hz as f64);
                    } else {
                        in_silence_gap = false;
                    }
                    if out_rms < 0.00125 {
                        in_deep_fade = true;
                    } else if in_deep_fade && out_rms >= 0.0056 {
                        burst_events += 1;
                        in_deep_fade = false;
                    } else if out_rms >= 0.003 {
                        in_deep_fade = false;
                    }
                } else {
                    in_silence_gap = false;
                }
            }
            slot_out_sq = 0.0;
            slot_ref_sq = 0.0;
            slot_count = 0;
        }

        cad_frame_idx += 1;
        if cad_frame_idx >= cadence_frames {
            if !signal.is_silent_signal() {
                cad_total_blocks += 1;
                let bursty = if cad_valid_count < cadence_frames / 2 {
                    true
                } else if let (Some((o0, s0)), Some((o1, s1))) = (cad_start, cad_end) {
                    let dt_out = o1 - o0;
                    if dt_out > 1.0 {
                        (((s1 - s0) / dt_out) - 1.0).abs() > 0.15
                    } else {
                        false
                    }
                } else {
                    true
                };
                if bursty {
                    cad_burst_blocks += 1;
                }
            }
            cad_start = None;
            cad_end = None;
            cad_valid_count = 0;
            cad_frame_idx = 0;
        }

        seg_sig_sq += s2;
        seg_err_sq += e2;
        seg_count += 1;
        if seg_count >= seg_frames {
            if !signal.is_silent_signal() && seg_sig_sq > 1e-6 {
                let s_db = 10.0 * (seg_sig_sq / (seg_err_sq + 1e-18)).log10();
                seg_min_snr_db = seg_min_snr_db.min(s_db);
            }
            seg_sig_sq = 0.0;
            seg_err_sq = 0.0;
            seg_count = 0;
        }
    }
    if seg_min_snr_db == f64::INFINITY {
        seg_min_snr_db = 0.0;
    }

    let cadence_burst_pct = if cad_total_blocks > 0 {
        (cad_burst_blocks as f64) * 100.0 / (cad_total_blocks as f64)
    } else {
        0.0
    };
    let n_samples = (active.len().max(1) * 2) as f64;
    let error_rms = (err_sq / n_samples).sqrt();
    let error_rms_dbfs = 20.0 * (error_rms + 1e-12).log10();
    let snr_db = if signal.is_silent_signal() {
        0.0
    } else {
        10.0 * (sig_sq / (err_sq + 1e-18)).log10()
    };
    let tracked_snr_db = if signal.is_silent_signal() {
        0.0
    } else {
        10.0 * (tracked_sig_sq / (tracked_err_sq + 1e-18)).log10()
    };

    let (thdn_db, thdn_pct) =
        compute_thdn(signal, out_rate_hz, host_clock_scale, active, seg_frames);
    let (spectral_lsd_db, out_of_band_noise_dbfs, flux_spikes, hf_err_db) =
        compute_spectral_metrics(
            signal,
            out_rate_hz,
            &out_aligned,
            &ref_aligned,
            &tracked_ref_l,
        );

    let n_frames_f = active.len().max(1) as f64;
    let out_rms_l = (out_l_sq / n_frames_f).sqrt();
    let out_rms_r = (out_r_sq / n_frames_f).sqrt();
    let ref_rms_l = (ref_l_sq / n_frames_f).sqrt();
    let ref_rms_r = (ref_r_sq / n_frames_f).sqrt();
    let stereo_imbalance_db = if !signal.is_silent_signal() && ref_rms_l > 1e-4 && ref_rms_r > 1e-4 {
        let out_lr_db = 20.0 * ((out_rms_l + 1e-9) / (out_rms_r + 1e-9)).log10();
        let ref_lr_db = 20.0 * ((ref_rms_l + 1e-9) / (ref_rms_r + 1e-9)).log10();
        (out_lr_db - ref_lr_db).abs()
    } else {
        0.0
    };
    let lat_p95_ms = latency.p95_ms;
    let lat_p99_ms = latency.p99_ms;
    let lat_max_ms = latency.max_ms;
    let red_healed_count = counters.red_healed_count;
    let late_drop_count = counters.late_dropped_subframes;
    let late_arrival_max_ms = counters.late_arrival_max_ms;
    let cushion_headroom_min_ms = counters.cushion_headroom_min_ms;

    let report = QualityReport {
        snr_db,
        tracked_snr_db,
        seg_min_snr_db,
        thdn_db,
        thdn_pct,
        error_rms,
        error_rms_dbfs,
        peak_glitch_err,
        max_d2_jump,
        click_count_major,
        click_count_micro,
        d1_spikes,
        rms_flickers,
        flux_spikes,
        hf_err_db,
        silence_gaps,
        silence_gap_ms,
        burst_events,
        cadence_burst_pct,
        max_skip_ms,
        spectral_lsd_db,
        out_of_band_noise_dbfs,
        dropout_samples,
        idle_noise_dbfs,
        idle_peak_dbfs,
        latency,
        counters,
        lat_tail_p50_ms,
        lat_jitter_span_ms,
        true_peak_dbfs,
        clipped_samples,
        switch_clicks,
        stereo_crosstalk_db: if xtalk_frames >= 100 && xtalk_active_sq > 1e-9 {
            10.0 * ((xtalk_bleed_sq / xtalk_active_sq) + 1e-14).log10()
        } else {
            -140.0
        },
        lat_p95_ms,
        lat_p99_ms,
        lat_max_ms,
        red_healed_count,
        late_drop_count,
        late_arrival_max_ms,
        cushion_headroom_min_ms,
        worst_click_dbfs,
        stereo_imbalance_db,
    };
    (report, wav_bufs)
}

/// Evaluate rendered stereo output frames against `signal`.
pub fn analyze_output(
    signal: SignalKind,
    out_rate_hz: u32,
    drift_ppm: i32,
    duration_sec: f64,
    out_frames: &[(f32, f32, f64, Option<f64>)],
    latencies_ms: &[f64],
    counters: SimCounters,
) -> QualityReport {
    analyze_output_with_buffers(
        AnalyzeConfig {
            signal,
            out_rate_hz,
            drift_ppm,
            duration_sec,
        },
        out_frames,
        latencies_ms,
        counters,
        false,
    )
    .0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_wav_emits_valid_pcm16_and_float32_headers() {
        let dir = std::env::temp_dir().join("audioshare_sim_tests_wav_unit");
        std::fs::create_dir_all(&dir).unwrap();

        let pcm_path = dir.join("test_pcm16.wav");
        let f32_path = dir.join("test_f32.wav");
        let samples = [0.0f32, 0.5, -0.5, 0.25];

        write_wav(&pcm_path, 48_000, 2, WavFormat::Pcm16, &samples).unwrap();
        let pcm_bytes = std::fs::read(&pcm_path).unwrap();
        assert_eq!(&pcm_bytes[0..4], b"RIFF");
        assert_eq!(&pcm_bytes[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([pcm_bytes[20], pcm_bytes[21]]), 1);
        assert_eq!(pcm_bytes.len(), 44 + samples.len() * 2);

        write_wav(&f32_path, 48_000, 2, WavFormat::Float32, &samples).unwrap();
        let f32_bytes = std::fs::read(&f32_path).unwrap();
        assert_eq!(&f32_bytes[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([f32_bytes[20], f32_bytes[21]]), 3);
        assert_eq!(f32_bytes.len(), 44 + samples.len() * 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spectral_lsd_propagates_nan_instead_of_swallowing_with_bin_floor() {
        let n = 4096usize;
        let reference: Vec<f64> = (0..n)
            .map(|i| 0.5 * (TAU * 1000.0 * i as f64 / 48_000.0).sin())
            .collect();
        let mut output = reference.clone();
        output[1024] = f64::NAN;
        let (lsd_db, _, _, _) =
            compute_spectral_metrics(SignalKind::Sine1k, 48_000, &output, &reference, &reference);
        assert!(
            lsd_db.is_nan(),
            "NaN output sample must not be masked by bin_floor (got {lsd_db})"
        );
        let mut bad_ref = reference.clone();
        bad_ref[1024] = f64::NAN;
        let (lsd_ref, _, _, _) =
            compute_spectral_metrics(SignalKind::Sine1k, 48_000, &reference, &bad_ref, &bad_ref);
        assert!(lsd_ref.is_nan(), "NaN ref sample must propagate (got {lsd_ref})");

        let mut inf_out = reference.clone();
        inf_out[1024] = f64::INFINITY;
        let (lsd_inf, _, _, _) =
            compute_spectral_metrics(SignalKind::Sine1k, 48_000, &inf_out, &reference, &reference);
        assert!(lsd_inf.is_nan(), "Inf output sample must propagate (got {lsd_inf})");
    }

    #[test]
    fn bottleneck_summary_aligns_subframes_with_packets() {
        let make_report = |counters: SimCounters, late_drop_count: u64| QualityReport {
            snr_db: 90.0,
            tracked_snr_db: 90.0,
            seg_min_snr_db: 90.0,
            thdn_db: -90.0,
            thdn_pct: 0.0,
            error_rms: 0.0,
            error_rms_dbfs: -90.0,
            peak_glitch_err: 0.0,
            max_d2_jump: 0.0,
            click_count_major: 0,
            click_count_micro: 0,
            d1_spikes: 0,
            rms_flickers: 0,
            flux_spikes: 0,
            hf_err_db: -90.0,
            silence_gaps: 0,
            silence_gap_ms: 0.0,
            burst_events: 0,
            cadence_burst_pct: 0.0,
            max_skip_ms: 0.0,
            spectral_lsd_db: 0.0,
            out_of_band_noise_dbfs: -90.0,
            dropout_samples: 0,
            idle_noise_dbfs: -90.0,
            idle_peak_dbfs: -90.0,
            latency: LatencyStats::default(),
            counters,
            lat_tail_p50_ms: 0.0,
            lat_jitter_span_ms: 0.0,
            true_peak_dbfs: -1.0,
            clipped_samples: 0,
            switch_clicks: 0,
            stereo_crosstalk_db: -90.0,
            lat_p95_ms: 10.0,
            lat_p99_ms: 12.0,
            lat_max_ms: 14.0,
            red_healed_count: 0,
            late_drop_count,
            late_arrival_max_ms: 2.0,
            cushion_headroom_min_ms: 5.0,
            worst_click_dbfs: -90.0,
            stereo_imbalance_db: 0.0,
        };

        // 4 subframes/packet (4000 subframes over 1000 packets):
        // 50 lost packets = 200 lost subframes. 30 late subframes is only 15% of lost
        // subframes, so it must classify as true_loss rather than late_jitter.
        let r_loss = make_report(
            SimCounters {
                packets_tx: 1000,
                packets_lost: 50,
                primary_frames: 3770,
                plc_frames: 230,
                ..SimCounters::default()
            },
            30,
        );
        assert!(
            r_loss.bottleneck_summary().starts_with("true_loss"),
            "expected true_loss, got {}",
            r_loss.bottleneck_summary()
        );

        // Low loss (10/1000 = 1.0%, 40 lost subframes) with 40 PLC subframes:
        // packets_lost_sf (40) >= plc_frames / 2 (20), so classify as true_loss.
        let r_plc_from_loss = make_report(
            SimCounters {
                packets_tx: 1000,
                packets_lost: 10,
                primary_frames: 3960,
                plc_frames: 40,
                ..SimCounters::default()
            },
            0,
        );
        assert!(
            r_plc_from_loss.bottleneck_summary().starts_with("true_loss"),
            "expected true_loss, got {}",
            r_plc_from_loss.bottleneck_summary()
        );
    }
}
