//! Deterministic continuous-time test signals for closed-loop audio and
//! network simulations.

use std::f64::consts::TAU;

/// Analytical stereo test waveforms covering pure tones, sweeps, music-like
/// polyphony, quiet fades, high-frequency harmonics, and DTX silence transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalKind {
    Silence,
    Sine1k,
    QuietSine1k,
    SineSweep,
    MusicLike,
    Transient,
    SlowMelody,
    HighMelody,
    SlowHighDuo,
    MelodyThenSilence,
    TrackFadeAndAttack,
    HardPannedStereo,
    HotMaster0dbfs,
}

impl SignalKind {
    /// Parse a CLI or preset name into a [`SignalKind`].
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "silence" => Some(Self::Silence),
            "sine_1k" | "sine1k" => Some(Self::Sine1k),
            "quiet_sine_1k" | "quiet" => Some(Self::QuietSine1k),
            "sine_sweep" | "sweep" => Some(Self::SineSweep),
            "music_like" | "music" => Some(Self::MusicLike),
            "transient" => Some(Self::Transient),
            "slow_melody" | "slow" => Some(Self::SlowMelody),
            "high_melody" | "high" => Some(Self::HighMelody),
            "slow_high_duo" | "duo" => Some(Self::SlowHighDuo),
            "melody_then_silence" | "dtx" => Some(Self::MelodyThenSilence),
            "track_fade_and_attack" | "track_fade" => Some(Self::TrackFadeAndAttack),
            "hard_panned_stereo" | "hard_pan" => Some(Self::HardPannedStereo),
            "hot_master_0dbfs" | "hot_master" => Some(Self::HotMaster0dbfs),
            _ => None,
        }
    }

    /// Stable identifier used in CSV output, logs, and CLI presets.
    pub fn name(self) -> &'static str {
        match self {
            Self::Silence => "silence",
            Self::Sine1k => "sine_1k",
            Self::QuietSine1k => "quiet_sine_1k",
            Self::SineSweep => "sine_sweep",
            Self::MusicLike => "music_like",
            Self::Transient => "transient",
            Self::SlowMelody => "slow_melody",
            Self::HighMelody => "high_melody",
            Self::SlowHighDuo => "slow_high_duo",
            Self::MelodyThenSilence => "melody_then_silence",
            Self::TrackFadeAndAttack => "track_fade_and_attack",
            Self::HardPannedStereo => "hard_panned_stereo",
            Self::HotMaster0dbfs => "hot_master_0dbfs",
        }
    }

    /// Returns `true` when the waveform is identically zero for the full run.
    pub fn is_silent_signal(self) -> bool {
        matches!(self, Self::Silence)
    }

    /// Expected maximum first difference `|x[n] - x[n-1]|` at `out_rate_hz`.
    pub fn expected_max_d1(self, out_rate_hz: u32) -> f64 {
        let dt = 1.0 / (out_rate_hz as f64);
        match self {
            Self::Silence => 0.0,
            Self::Sine1k => 0.5 * TAU * 997.0 * dt,
            Self::QuietSine1k => 0.01 * TAU * 997.0 * dt,
            Self::SineSweep => 0.5 * TAU * 20_000.0 * dt,
            Self::MusicLike => {
                0.25 * TAU * 110.0 * dt
                    + 0.40 * TAU * 880.0 * dt
                    + 0.05 * TAU * 2_200.0 * dt
                    + 0.03 * TAU * 5_500.0 * dt
                    + 0.02 * TAU * 11_000.0 * dt
                    + 0.015
            }
            Self::Transient => 0.85,
            Self::SlowMelody => 0.20 * (0.80 * TAU * 310.0 * dt + 0.20 * TAU * 620.0 * dt) + 0.002,
            Self::HighMelody => {
                0.18 * TAU * 3_500.0 * dt
                    + 0.07 * TAU * 7_000.0 * dt
                    + 0.03 * TAU * 8_810.0 * dt
                    + 0.002
            }
            Self::SlowHighDuo | Self::MelodyThenSilence => {
                0.28 * TAU * 255.0 * dt
                    + 0.08 * TAU * 5_350.0 * dt
                    + 0.03 * TAU * 8_810.0 * dt
                    + 0.002
            }
            Self::TrackFadeAndAttack => {
                0.35 * TAU * 440.0 * dt
                    + 0.15 * TAU * 880.0 * dt
                    + 0.42 * TAU * 2_400.0 * dt
                    + 0.30 * TAU * 330.0 * dt
                    + 0.02
            }
            Self::HardPannedStereo => 0.5 * TAU * 1_320.0 * dt + 0.002,
            Self::HotMaster0dbfs => {
                0.45 * TAU * 55.0 * dt
                    + 0.25 * TAU * 220.0 * dt
                    + 0.18 * TAU * 1_760.0 * dt
                    + 0.097 * TAU * 7_040.0 * dt
                    + 0.005
            }
        }
    }

    /// Expected maximum second difference `|x[n] - 2*x[n-1] + x[n-2]|` at `out_rate_hz`.
    pub fn expected_max_d2(self, out_rate_hz: u32) -> f64 {
        let dt = 1.0 / (out_rate_hz as f64);
        match self {
            Self::Silence => 0.0,
            Self::Sine1k => {
                let w = TAU * 997.0 * dt;
                0.5 * w * w
            }
            Self::QuietSine1k => {
                let w = TAU * 997.0 * dt;
                0.01 * w * w
            }
            Self::SineSweep => {
                let w = TAU * 20_000.0 * dt;
                0.5 * w * w
            }
            Self::MusicLike => {
                let w_2k = TAU * 2_200.0 * dt;
                let w_5k = TAU * 5_500.0 * dt;
                let w_11k = TAU * 11_000.0 * dt;
                0.05 * w_2k * w_2k + 0.03 * w_5k * w_5k + 0.02 * w_11k * w_11k + 0.005
            }
            Self::Transient => 0.6,
            Self::SlowMelody => {
                let w1 = TAU * 310.0 * dt;
                let w2 = TAU * 620.0 * dt;
                0.20 * (0.80 * w1 * w1 + 0.20 * w2 * w2) + 0.0005
            }
            Self::HighMelody => {
                let w1 = TAU * 3_500.0 * dt;
                let w2 = TAU * 7_000.0 * dt;
                let w3 = TAU * 8_810.0 * dt;
                0.18 * w1 * w1 + 0.07 * w2 * w2 + 0.03 * w3 * w3 + 0.001
            }
            Self::SlowHighDuo | Self::MelodyThenSilence => {
                let w1 = TAU * 255.0 * dt;
                let w2 = TAU * 5_350.0 * dt;
                let w3 = TAU * 8_810.0 * dt;
                0.28 * w1 * w1 + 0.08 * w2 * w2 + 0.03 * w3 * w3 + 0.001
            }
            Self::TrackFadeAndAttack => {
                let w_att = TAU * 2_400.0 * dt;
                let w_hi = TAU * 880.0 * dt;
                0.42 * w_att * w_att + 0.15 * w_hi * w_hi + 0.005
            }
            Self::HardPannedStereo => {
                let w = TAU * 1_320.0 * dt;
                0.5 * w * w + 0.001
            }
            Self::HotMaster0dbfs => {
                let w1 = TAU * 1_760.0 * dt;
                let w2 = TAU * 7_040.0 * dt;
                0.18 * w1 * w1 + 0.097 * w2 * w2 + 0.002
            }
        }
    }
}

#[inline]
fn eval_slow_high_duo(t_sec: f64) -> (f32, f32) {
    let ph_lo = TAU * (206.0 * t_sec - (41.0 / (TAU * 0.22)) * ((TAU * 0.22 * t_sec).cos() - 1.0));
    let ph_hi =
        TAU * (4290.0 * t_sec - (990.0 / (TAU * 0.18)) * ((TAU * 0.18 * t_sec).cos() - 1.0));
    let dyn_env = 0.52 - 0.48 * (TAU * t_sec / 5.0).cos();
    let l = dyn_env
        * (0.28 * ph_lo.sin() + 0.08 * ph_hi.sin() + 0.03 * (TAU * 8800.0 * t_sec).sin());
    let r = dyn_env
        * (0.28 * (ph_lo + 0.2).sin()
            + 0.08 * (ph_hi + 0.4).sin()
            + 0.03 * (TAU * 8800.0 * t_sec + 0.6).sin());
    (l as f32, r as f32)
}

/// Evaluate continuous-time stereo test signal at time `t_sec`.
#[inline]
pub fn sample_at(kind: SignalKind, t_sec: f64, duration_sec: f64) -> (f32, f32) {
    if t_sec < 0.0 {
        return (0.0, 0.0);
    }
    match kind {
        SignalKind::Silence => (0.0, 0.0),
        SignalKind::Sine1k => {
            let ph = TAU * 997.0 * t_sec;
            ((0.5 * ph.sin()) as f32, (0.5 * (ph + 0.25).sin()) as f32)
        }
        SignalKind::QuietSine1k => {
            let ph = TAU * 997.0 * t_sec;
            ((0.01 * ph.sin()) as f32, (0.01 * (ph + 0.25).sin()) as f32)
        }
        SignalKind::SineSweep => {
            let f0 = 20.0f64;
            let f1 = 20_000.0f64;
            let dur = duration_sec.max(1.0);
            let t_mod = t_sec % dur;
            let k = (f1 / f0).ln() / dur;
            let phase = TAU * f0 * ((k * t_mod).exp() - 1.0) / k;
            (
                (0.5 * phase.sin()) as f32,
                (0.5 * (phase + 0.15).sin()) as f32,
            )
        }
        SignalKind::MusicLike => {
            let env = 0.55 + 0.35 * (TAU * 2.0 * t_sec).sin() + 0.10 * (TAU * 0.5 * t_sec).cos();
            let beat_t = t_sec % 0.25;
            let perc_env = if beat_t < 0.04 {
                (-beat_t * 90.0).exp() * (TAU * 180.0 * beat_t).sin() * 0.25
            } else {
                0.0
            };
            let bass = 0.25 * (TAU * 55.0 * t_sec).sin() + 0.15 * (TAU * 110.0 * t_sec).sin();
            let mid_l = 0.14 * (TAU * 220.0 * t_sec).sin()
                + 0.11 * (TAU * 330.0 * t_sec + 0.3).sin()
                + 0.09 * (TAU * 440.0 * t_sec + 0.7).sin()
                + 0.06 * (TAU * 880.0 * t_sec + 1.1).sin();
            let mid_r = 0.14 * (TAU * 220.0 * t_sec + 0.5).sin()
                + 0.11 * (TAU * 330.0 * t_sec + 1.2).sin()
                + 0.09 * (TAU * 440.0 * t_sec + 0.1).sin()
                + 0.06 * (TAU * 880.0 * t_sec + 2.0).sin();
            let hi_l = 0.05 * (TAU * 2200.0 * t_sec).sin()
                + 0.03 * (TAU * 5500.0 * t_sec + 0.4).sin()
                + 0.02 * (TAU * 11000.0 * t_sec).sin();
            let hi_r = 0.05 * (TAU * 2200.0 * t_sec + 0.8).sin()
                + 0.03 * (TAU * 5500.0 * t_sec + 1.5).sin()
                + 0.02 * (TAU * 11000.0 * t_sec + 0.9).sin();
            let l = ((bass + mid_l + hi_l) * env + perc_env).clamp(-0.9, 0.9);
            let r = ((bass + mid_r + hi_r) * env + perc_env * 0.85).clamp(-0.9, 0.9);
            (l as f32, r as f32)
        }
        SignalKind::Transient => {
            let cycle = t_sec % 0.200;
            if cycle < 0.010 {
                let win = 0.5 * (1.0 - (TAU * cycle / 0.010).cos());
                let carrier = (TAU * 3000.0 * cycle).sin();
                let v = 0.75 * win * carrier;
                (v as f32, (v * 0.9) as f32)
            } else if (0.100..0.1006).contains(&cycle) {
                (0.80, -0.75)
            } else {
                let bed = 0.00025 * (TAU * 250.0 * t_sec).sin();
                (bed as f32, (-bed) as f32)
            }
        }
        SignalKind::SlowMelody => {
            let phase = TAU
                * (240.0 * t_sec
                    - (60.0 / (TAU * 0.20)) * ((TAU * 0.20 * t_sec).cos() - 1.0)
                    - (3.0 / (TAU * 5.0)) * ((TAU * 5.0 * t_sec).cos() - 1.0));
            let env = 0.1025 - 0.0975 * (TAU * t_sec / 6.0).cos();
            let l = env * (0.80 * phase.sin() + 0.20 * (2.0 * phase + 0.3).sin());
            let r = env * (0.80 * (phase + 0.25).sin() + 0.20 * (2.0 * phase + 0.7).sin());
            (l as f32, r as f32)
        }
        SignalKind::HighMelody => {
            let phase_hi =
                TAU * (2500.0 * t_sec - (900.0 / (TAU * 0.25)) * ((TAU * 0.25 * t_sec).cos() - 1.0));
            let chime_env = 0.5 * (1.0 - (TAU * 0.5 * t_sec).cos());
            let l = 0.18 * phase_hi.sin()
                + 0.07 * (2.0 * phase_hi + 0.2).sin()
                + 0.03 * chime_env * (TAU * 8800.0 * t_sec).sin();
            let r = 0.18 * (phase_hi + 0.35).sin()
                + 0.07 * (2.0 * phase_hi + 0.85).sin()
                + 0.03 * chime_env * (TAU * 8800.0 * t_sec + 0.5).sin();
            (l as f32, r as f32)
        }
        SignalKind::SlowHighDuo => eval_slow_high_duo(t_sec),
        SignalKind::MelodyThenSilence => {
            if (4.0..12.0).contains(&t_sec) {
                (0.0, 0.0)
            } else {
                eval_slow_high_duo(t_sec)
            }
        }
        SignalKind::TrackFadeAndAttack => {
            // Song 1 (440 + 880 Hz) plays [0..2.5s), fades down to -60 dBFS over [2.5..3.5s),
            // drops to digital silence for [3.5..9.5s) (6.0s gap > 3.0s Smart DTX threshold),
            // then Song 2 opens at 9.5s with a sharp -3 dBFS (~0.707) transient attack + bass note.
            if t_sec < 3.5 {
                let gain = if t_sec < 2.5 {
                    1.0
                } else {
                    let frac = (t_sec - 2.5).clamp(0.0, 1.0);
                    10.0f64.powf(-3.0 * frac)
                };
                let l = gain
                    * (0.35 * (TAU * 440.0 * t_sec).sin()
                        + 0.15 * (TAU * 880.0 * t_sec + 0.2).sin());
                let r = gain
                    * (0.35 * (TAU * 440.0 * t_sec + 0.3).sin()
                        + 0.15 * (TAU * 880.0 * t_sec + 0.7).sin());
                (l as f32, r as f32)
            } else if t_sec < 9.5 {
                (0.0, 0.0)
            } else {
                let dt = t_sec - 9.5;
                let ramp = if dt < 0.002 {
                    0.5 * (1.0 - (std::f64::consts::PI * dt / 0.002).cos())
                } else {
                    1.0
                };
                let attack = 0.42 * (-dt * 45.0).exp() * (TAU * 2_400.0 * dt).sin();
                let bass_l = 0.30 * (TAU * 82.41 * dt).sin()
                    + 0.18 * (TAU * 164.81 * dt + 0.2).sin()
                    + 0.08 * (TAU * 329.63 * dt + 0.4).sin();
                let bass_r = 0.30 * (TAU * 82.41 * dt + 0.15).sin()
                    + 0.18 * (TAU * 164.81 * dt + 0.5).sin()
                    + 0.08 * (TAU * 329.63 * dt + 0.9).sin();
                let l = (ramp * (attack + bass_l)).clamp(-0.707, 0.707);
                let r = (ramp * (attack * 0.95 + bass_r)).clamp(-0.707, 0.707);
                (l as f32, r as f32)
            }
        }
        SignalKind::HardPannedStereo => {
            // First half: Left = 440 Hz sine (-6 dBFS = 0.5), Right = 0.0.
            // Second half: Left = 0.0, Right = 1320 Hz sine (-6 dBFS = 0.5).
            // 5 ms cosine edge taper around midpoint prevents an artificial step click.
            let half = duration_sec.max(2.0) * 0.5;
            let taper = 0.005;
            if t_sec < half {
                let env = if t_sec > half - taper {
                    let frac = ((half - t_sec) / taper).clamp(0.0, 1.0);
                    0.5 * (1.0 - (std::f64::consts::PI * frac).cos())
                } else {
                    1.0
                };
                let l = 0.5 * env * (TAU * 440.0 * t_sec).sin();
                (l as f32, 0.0)
            } else {
                let env = if t_sec < half + taper {
                    let frac = ((t_sec - half) / taper).clamp(0.0, 1.0);
                    0.5 * (1.0 - (std::f64::consts::PI * frac).cos())
                } else {
                    1.0
                };
                let r = 0.5 * env * (TAU * 1_320.0 * t_sec).sin();
                (0.0, r as f32)
            }
        }
        SignalKind::HotMaster0dbfs => {
            // -0.2 dBFS (~0.9772) multi-tone bass + mid + treble master.
            let l = 0.45 * (TAU * 55.0 * t_sec).sin()
                + 0.25 * (TAU * 220.0 * t_sec + 0.1).sin()
                + 0.18 * (TAU * 1_760.0 * t_sec + 0.3).sin()
                + 0.097 * (TAU * 7_040.0 * t_sec + 0.5).sin();
            let r = 0.45 * (TAU * 55.0 * t_sec + 0.2).sin()
                + 0.25 * (TAU * 220.0 * t_sec + 0.6).sin()
                + 0.18 * (TAU * 1_760.0 * t_sec + 0.9).sin()
                + 0.097 * (TAU * 7_040.0 * t_sec + 1.2).sin();
            (l as f32, r as f32)
        }
    }
}
