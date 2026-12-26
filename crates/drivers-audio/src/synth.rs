//! Pure Rust deterministic fixed-point PCM audio synthesizer (48 kHz, 16-bit stereo).
//!
//! Uses zero floating-point operations: all waveforms, harmonics, ADSR envelopes, stereo
//! panning, and soft-limiting are computed with deterministic fixed-point integer arithmetic
//! backed by a compile-time Q15 quarter-wave sine lookup table.
//!
//! Built-in procedural system chimes:
//! - [`SoundEffect::StartupChime`]: Warm, airy Windows Vista/7-inspired D-major-9th
//!   crystalline bloom with gentle stereo shimmer.
//! - [`SoundEffect::UiClick`]: Crisp, damped glass interface click.
//! - [`SoundEffect::WindowChime`]: Gentle ascending two-note Aero glass notification chime.
//! - [`SoundEffect::ErrorTone`]: Refined double muted harmonic error tone.
//! - [`SoundEffect::UpdateReady`]: Uplifting 3-note major-9th crystalline update fanfare.

use alloc::vec;
use alloc::vec::Vec;

/// Native PCM synthesis sample rate (48 kHz).
pub const SAMPLE_RATE_HZ: u32 = 48_000;

/// Native PCM synthesis channel count (2 = interleaved stereo `[L, R]`).
pub const CHANNELS: u8 = 2;

/// Unity amplitude in Q15 fixed-point format (`1.0 == 32767`).
pub const Q15_ONE: i32 = 32_767;

/// Soft limiter linear knee threshold (`~79%` of full scale).
const LIMITER_KNEE: i32 = 26_000;

/// Maximum peak amplitude allowed after soft limiting (leaves clean headroom below `i16::MAX`).
pub const MAX_SAFE_PEAK: i16 = 31_000;

/// `(pi / 2)` scaled by `2^40` (`round(1.5707963267948966 * 2^40)`).
const PI_HALF_Q40: i128 = 1_727_108_826_177;

/// Compile-time `sin(x)` on `[0, pi/2]` in Q40 fixed-point using a 7-term Taylor polynomial
/// (error `< 6e-8`, exact to within 0.5 LSB when rounded to Q15).
const fn sin_q40(x: i128) -> i128 {
    let x2 = (x * x) >> 40;
    let mut sum = x;
    let mut term = x;
    let mut n: i128 = 1;
    while n <= 6 {
        term = -((term * x2) >> 40) / ((2 * n) * (2 * n + 1));
        sum += term;
        n += 1;
    }
    sum
}

/// Builds the 257-entry quarter-wave sine LUT covering `[0, pi/2]` in Q15 (`0..=32767`).
const fn build_quarter_sine_lut() -> [i16; 257] {
    let mut lut = [0i16; 257];
    let mut i = 0usize;
    while i <= 256 {
        let x = (PI_HALF_Q40 * (i as i128)) / 256;
        let s = sin_q40(x);
        let mut q15 = ((s * 32_767) + (1i128 << 39)) >> 40;
        if q15 < 0 {
            q15 = 0;
        } else if q15 > 32_767 {
            q15 = 32_767;
        }
        lut[i] = q15 as i16;
        i += 1;
    }
    lut[0] = 0;
    lut[256] = 32_767;
    lut
}

/// 257-entry Q15 quarter-wave sine lookup table (`[0, pi/2]` inclusive).
pub const SINE_LUT_QUARTER: [i16; 257] = build_quarter_sine_lut();

/// Evaluates `sin(2 * pi * phase / 2^32)` in Q15 fixed-point (`-32767..=32767`)
/// using linear interpolation over [`SINE_LUT_QUARTER`].
#[inline]
pub const fn sine_q15(phase: u32) -> i16 {
    let quadrant = phase >> 30;
    let sub = phase & 0x3FFF_FFFF;

    // Mirror odd quadrants so `u` is always in `0..=0x4000_0000` corresponding to `[0, pi/2]`.
    let u = if (quadrant & 1) == 0 {
        sub
    } else {
        0x4000_0000u32.wrapping_sub(sub)
    };

    let idx = (u >> 22) as usize;
    let mag = if idx >= 256 {
        SINE_LUT_QUARTER[256] as i32
    } else {
        let frac = ((u >> 14) & 0xFF) as i32;
        let y0 = SINE_LUT_QUARTER[idx] as i32;
        let y1 = SINE_LUT_QUARTER[idx + 1] as i32;
        y0 + (((y1 - y0) * frac + 128) >> 8)
    };

    if quadrant >= 2 {
        (-mag) as i16
    } else {
        mag as i16
    }
}

/// Computes the 32-bit phase accumulator increment per sample for frequency `freq_centihz`
/// (in hundredths of a Hz, e.g. `44_000` = 440.00 Hz) at `sample_rate_hz`.
#[inline]
pub const fn phase_inc_centihz(freq_centihz: u32, sample_rate_hz: u32) -> u32 {
    if sample_rate_hz == 0 || freq_centihz == 0 {
        return 0;
    }
    let denom = (sample_rate_hz as u64) * 100;
    let numer = ((freq_centihz as u64) << 32) + (denom / 2);
    (numer / denom) as u32
}

/// Soft-limiting saturator mapping accumulated `i32` sample sums cleanly into
/// `[-MAX_SAFE_PEAK, +MAX_SAFE_PEAK]` without harsh digital clipping or wrap-around.
#[inline]
pub const fn soft_limit_i16(sample: i32) -> i16 {
    let sign = if sample < 0 { -1 } else { 1 };
    let mag = if sample < 0 {
        sample.saturating_neg()
    } else {
        sample
    };

    if mag <= LIMITER_KNEE {
        return sample as i16;
    }

    let headroom = (MAX_SAFE_PEAK as i32) - LIMITER_KNEE; // 5000
    let excess = (mag - LIMITER_KNEE) as i64;
    // Smooth rational knee: knee + headroom * excess / (excess + headroom)
    let compressed = (headroom as i64 * excess) / (excess + headroom as i64);
    let out = LIMITER_KNEE + (compressed as i32);
    let clamped = if out > MAX_SAFE_PEAK as i32 {
        MAX_SAFE_PEAK as i32
    } else {
        out
    };
    (sign * clamped) as i16
}

/// Scales a single signed 16-bit PCM sample by `volume_percent` (`0..=100`) and `muted`.
#[inline]
pub const fn scale_sample_i16(sample: i16, volume_percent: u8, muted: bool) -> i16 {
    if muted || volume_percent == 0 {
        return 0;
    }
    let vol = if volume_percent > 100 {
        100
    } else {
        volume_percent
    };
    if vol == 100 {
        return sample;
    }
    let prod = (sample as i32) * (vol as i32);
    let rounded = if prod >= 0 {
        (prod + 50) / 100
    } else {
        (prod - 50) / 100
    };
    if rounded > i16::MAX as i32 {
        i16::MAX
    } else if rounded < i16::MIN as i32 {
        i16::MIN
    } else {
        rounded as i16
    }
}

/// Applies volume percentage (`0..=100`) and mute in place across an interleaved PCM slice.
pub fn scale_pcm_i16(samples: &mut [i16], volume_percent: u8, muted: bool) {
    if muted || volume_percent == 0 {
        samples.fill(0);
        return;
    }
    if volume_percent >= 100 {
        return;
    }
    for s in samples.iter_mut() {
        *s = scale_sample_i16(*s, volume_percent, false);
    }
}

/// ADSR amplitude envelope with smooth concave exponential-like decay & release curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdsrEnvelope {
    /// Attack ramp duration in milliseconds (`0 -> Q15_ONE`).
    pub attack_ms: u32,
    /// Decay duration in milliseconds (`Q15_ONE -> sustain_q15`).
    pub decay_ms: u32,
    /// Sustain amplitude level in Q15 (`0..=32767`).
    pub sustain_q15: u16,
    /// Sustain hold duration in milliseconds before release begins.
    pub hold_ms: u32,
    /// Release duration in milliseconds (`sustain_q15 -> 0`).
    pub release_ms: u32,
}

impl AdsrEnvelope {
    /// Total active duration of this envelope in milliseconds.
    pub const fn total_ms(&self) -> u32 {
        self.attack_ms
            .saturating_add(self.decay_ms)
            .saturating_add(self.hold_ms)
            .saturating_add(self.release_ms)
    }

    /// Evaluates the Q15 envelope gain (`0..=32767`) at frame index `frame` for `sample_rate_hz`.
    pub fn gain_q15(&self, frame: u32, sample_rate_hz: u32) -> u16 {
        let sr = sample_rate_hz as u64;
        let attack_frames = ((self.attack_ms as u64) * sr / 1000) as u32;
        let decay_frames = ((self.decay_ms as u64) * sr / 1000) as u32;
        let hold_frames = ((self.hold_ms as u64) * sr / 1000) as u32;
        let release_frames = ((self.release_ms as u64) * sr / 1000) as u32;

        let f = frame;
        if attack_frames > 0 && f < attack_frames {
            // Smooth ease-out attack: 1 - (1 - t)^2 feels soft and click-free.
            let rem = (attack_frames - f) as u64;
            let af = attack_frames as u64;
            let rem_q15 = (rem * 32_768) / af;
            let curve = 32_768u64.saturating_sub((rem_q15 * rem_q15) >> 15);
            return curve.min(32_767) as u16;
        }

        let after_attack = f.saturating_sub(attack_frames);
        if decay_frames > 0 && after_attack < decay_frames {
            // Concave quadratic decay from Q15_ONE down to sustain_q15.
            let rem = (decay_frames - after_attack) as u64;
            let df = decay_frames as u64;
            let rem_q15 = (rem * 32_768) / df;
            let factor = (rem_q15 * rem_q15) >> 15;
            let delta = (32_767u64).saturating_sub(self.sustain_q15 as u64);
            let val = (self.sustain_q15 as u64) + ((delta * factor) >> 15);
            return val.min(32_767) as u16;
        }

        let after_decay = after_attack.saturating_sub(decay_frames);
        if after_decay < hold_frames {
            return self.sustain_q15.min(32_767);
        }

        let after_hold = after_decay.saturating_sub(hold_frames);
        if release_frames > 0 && after_hold < release_frames {
            // Smooth concave release down to exact zero.
            let rem = (release_frames - after_hold) as u64;
            let rf = release_frames as u64;
            let rem_q15 = (rem * 32_768) / rf;
            let factor = (rem_q15 * rem_q15) >> 15;
            let val = ((self.sustain_q15 as u64) * factor) >> 15;
            return val.min(32_767) as u16;
        }

        0
    }
}

/// Built-in Astralis OS procedural system sound effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundEffect {
    /// Warm, airy Windows Vista/7-inspired D-major-9th crystalline startup chord.
    StartupChime,
    /// Subtle, crisp glassy UI click.
    UiClick,
    /// Gentle ascending two-note Aero window / notification chime.
    WindowChime,
    /// Refined double muted harmonic error alert.
    ErrorTone,
    /// Uplifting crystalline major-9th fanfare when an A/B update is staged and ready.
    UpdateReady,
}

impl SoundEffect {
    /// All built-in Astralis sound effects.
    pub const ALL: [Self; 5] = [
        Self::StartupChime,
        Self::UiClick,
        Self::WindowChime,
        Self::ErrorTone,
        Self::UpdateReady,
    ];

    /// Total synthesized duration in milliseconds.
    pub const fn duration_ms(self) -> u32 {
        match self {
            Self::StartupChime => 1_800,
            Self::UiClick => 22,
            Self::WindowChime => 300,
            Self::ErrorTone => 380,
            Self::UpdateReady => 780,
        }
    }

    /// Fallback legacy PC Speaker `(frequency_hz, duration_ms)` note sequence used when no
    /// HDA codec is attached. A frequency of `0` represents a silent pause.
    pub const fn fallback_beeps(self) -> &'static [(u32, u32)] {
        match self {
            // D-major-9th crystalline arpeggio: F#4 -> A4 -> C#5 -> E5 -> D5
            Self::StartupChime => &[(370, 90), (440, 90), (554, 100), (659, 120), (587, 180)],
            Self::UiClick => &[(1800, 12)],
            Self::WindowChime => &[(880, 75), (1319, 110)],
            Self::ErrorTone => &[(330, 95), (0, 35), (247, 130)],
            Self::UpdateReady => &[(523, 95), (784, 95), (1175, 160)],
        }
    }
}

/// Single harmonic partial: `(frequency_multiplier, amplitude_q15)`.
#[derive(Debug, Clone, Copy)]
struct Partial {
    /// Integer harmonic multiplier (`1` = fundamental, `2` = octave, `3` = 12th, `4` = 2 octaves).
    mult: u8,
    /// Optional detune in centihertz (`0` for pure harmonic, subtle shimmer otherwise).
    detune_chz: i32,
    /// Relative partial weight in Q15 (`0..=32767`).
    amp_q15: u16,
}

/// Procedural additive synthesis voice descriptor.
#[derive(Debug, Clone, Copy)]
struct VoiceSpec {
    /// Voice start offset relative to effect start (ms).
    start_ms: u32,
    /// Starting fundamental pitch in centihertz (`44_000` = 440.00 Hz).
    freq_start_chz: u32,
    /// Ending fundamental pitch in centihertz (for subtle pitch envelopes).
    freq_end_chz: u32,
    /// Voice mix gain in Q15 (`0..=32767`).
    gain_q15: u16,
    /// Stereo pan (`-100` = full left, `0` = center, `+100` = full right).
    pan: i16,
    /// Up to 3 additive partials per voice.
    partials: [Partial; 3],
    /// ADSR amplitude envelope.
    env: AdsrEnvelope,
}

/// Computes stereo `(left_gain_q15, right_gain_q15)` from `pan` in `-100..=100`
/// using a smooth constant-power-approximating curve (centered around ~0.75 Q15).
#[inline]
const fn stereo_pan_gains(pan: i16) -> (i32, i32) {
    let p = if pan < -100 {
        -100
    } else if pan > 100 {
        100
    } else {
        pan
    } as i32;
    // Map p in [-100, 100] -> left in [0.25..1.0], right in [0.25..1.0] (center = ~0.78 each)
    let left_pct = 78 - (p * 52) / 100;
    let right_pct = 78 + (p * 52) / 100;
    let left_clamped = if left_pct > 100 { 100 } else { left_pct };
    let right_clamped = if right_pct > 100 { 100 } else { right_pct };
    let left_q15 = (left_clamped * Q15_ONE) / 100;
    let right_q15 = (right_clamped * Q15_ONE) / 100;
    (left_q15, right_q15)
}

/// Renders a slice of [`VoiceSpec`]s into 48 kHz 16-bit interleaved stereo PCM (`[L, R, ...]`).
fn render_voices(total_ms: u32, voices: &[VoiceSpec]) -> Vec<i16> {
    let total_frames = ((total_ms as u64) * (SAMPLE_RATE_HZ as u64) / 1000) as usize;
    if total_frames == 0 {
        return Vec::new();
    }

    let mut mix_l = vec![0i32; total_frames];
    let mut mix_r = vec![0i32; total_frames];

    for v in voices {
        let start_frame = ((v.start_ms as u64) * (SAMPLE_RATE_HZ as u64) / 1000) as usize;
        let voice_ms = v.env.total_ms();
        let voice_frames = ((voice_ms as u64) * (SAMPLE_RATE_HZ as u64) / 1000) as usize;
        if start_frame >= total_frames || voice_frames == 0 {
            continue;
        }
        let active_frames = voice_frames.min(total_frames - start_frame);
        let (pan_l, pan_r) = stereo_pan_gains(v.pan);

        let mut phases = [0u32; 3];
        let static_pitch = v.freq_start_chz == v.freq_end_chz;
        let mut static_incs = [0u32; 3];
        if static_pitch {
            for (p_idx, partial) in v.partials.iter().enumerate() {
                if partial.amp_q15 > 0 && partial.mult > 0 {
                    let f = ((v.freq_start_chz as i64) * (partial.mult as i64)
                        + (partial.detune_chz as i64))
                        .max(100) as u32;
                    static_incs[p_idx] = phase_inc_centihz(f, SAMPLE_RATE_HZ);
                }
            }
        }

        let denom = (voice_frames.saturating_sub(1)).max(1) as i64;
        let freq_delta = (v.freq_end_chz as i64) - (v.freq_start_chz as i64);

        for local_f in 0..active_frames {
            let env_q15 = v.env.gain_q15(local_f as u32, SAMPLE_RATE_HZ) as i32;
            if env_q15 == 0 {
                continue;
            }

            let cur_base_chz = if static_pitch {
                v.freq_start_chz
            } else {
                ((v.freq_start_chz as i64) + (freq_delta * (local_f as i64)) / denom).max(100)
                    as u32
            };

            let mut osc_sum: i32 = 0;
            for (p_idx, partial) in v.partials.iter().enumerate() {
                if partial.amp_q15 == 0 || partial.mult == 0 {
                    continue;
                }
                let s = sine_q15(phases[p_idx]) as i32;
                osc_sum += (s * (partial.amp_q15 as i32)) >> 15;

                let inc = if static_pitch {
                    static_incs[p_idx]
                } else {
                    let f = ((cur_base_chz as i64) * (partial.mult as i64)
                        + (partial.detune_chz as i64))
                        .max(100) as u32;
                    phase_inc_centihz(f, SAMPLE_RATE_HZ)
                };
                phases[p_idx] = phases[p_idx].wrapping_add(inc);
            }

            // Apply ADSR envelope and voice gain in Q15.
            let env_applied = (osc_sum * env_q15) >> 15;
            let voice_out = (env_applied * (v.gain_q15 as i32)) >> 15;

            let dst = start_frame + local_f;
            mix_l[dst] = mix_l[dst].saturating_add((voice_out * pan_l) >> 15);
            mix_r[dst] = mix_r[dst].saturating_add((voice_out * pan_r) >> 15);
        }
    }

    // Apply tiny fade-in/fade-out guards (first & last 2 ms = 96 frames) so buffers
    // ALWAYS start and terminate cleanly at zero with zero DC click.
    let edge_frames = 96usize.min(total_frames / 4);
    for i in 0..edge_frames {
        let ramp = ((i as i64) * (Q15_ONE as i64) / (edge_frames as i64)) as i32;
        mix_l[i] = (mix_l[i] * ramp) >> 15;
        mix_r[i] = (mix_r[i] * ramp) >> 15;

        let tail = total_frames - 1 - i;
        mix_l[tail] = (mix_l[tail] * ramp) >> 15;
        mix_r[tail] = (mix_r[tail] * ramp) >> 15;
    }

    let mut out = Vec::with_capacity(total_frames * 2);
    for i in 0..total_frames {
        out.push(soft_limit_i16(mix_l[i]));
        out.push(soft_limit_i16(mix_r[i]));
    }
    out
}

/// Synthesizes the **Astralis Startup Chime** (48 kHz, 16-bit interleaved stereo PCM).
///
/// Musical design: Warm, airy Windows Vista/7-inspired **D major 9** crystalline bloom
/// (`D3 + A3` lush stereo shimmer pad underneath staggered glass bell arpeggios
/// `F#4 -> A4 -> C#5 -> E5 -> D5/D6`).
pub fn synthesize_startup_chime() -> Vec<i16> {
    const VOICES: [VoiceSpec; 7] = [
        // 1. Warm foundational D3 pad (146.83 Hz) with soft octave bloom, panned slightly left.
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 14_683,
            freq_end_chz: 14_683,
            gain_q15: 7_200,
            pan: -18,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: -60, amp_q15: 8_500 },
                Partial { mult: 3, detune_chz: 40, amp_q15: 2_600 },
            ],
            env: AdsrEnvelope {
                attack_ms: 180,
                decay_ms: 420,
                sustain_q15: 19_000,
                hold_ms: 300,
                release_ms: 880,
            },
        },
        // 2. Airy fifth pad A3 (220.00 Hz) with gentle stereo chorus shimmer, panned slightly right.
        VoiceSpec {
            start_ms: 40,
            freq_start_chz: 22_000,
            freq_end_chz: 22_000,
            gain_q15: 6_200,
            pan: 18,
            partials: [
                Partial { mult: 1, detune_chz: 50, amp_q15: 24_500 },
                Partial { mult: 2, detune_chz: -80, amp_q15: 7_200 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 2_000 },
            ],
            env: AdsrEnvelope {
                attack_ms: 200,
                decay_ms: 400,
                sustain_q15: 17_500,
                hold_ms: 280,
                release_ms: 860,
            },
        },
        // 3. Crystalline glass bell #1: F#4 (369.99 Hz, major 3rd), pan left.
        VoiceSpec {
            start_ms: 30,
            freq_start_chz: 36_999,
            freq_end_chz: 36_999,
            gain_q15: 7_800,
            pan: -34,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: 35, amp_q15: 8_200 },
                Partial { mult: 4, detune_chz: -45, amp_q15: 2_400 },
            ],
            env: AdsrEnvelope {
                attack_ms: 14,
                decay_ms: 340,
                sustain_q15: 10_500,
                hold_ms: 180,
                release_ms: 1_050,
            },
        },
        // 4. Crystalline glass bell #2: A4 (440.00 Hz, perfect 5th), pan right.
        VoiceSpec {
            start_ms: 125,
            freq_start_chz: 44_000,
            freq_end_chz: 44_000,
            gain_q15: 8_000,
            pan: 26,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_500 },
                Partial { mult: 2, detune_chz: -30, amp_q15: 8_800 },
                Partial { mult: 3, detune_chz: 50, amp_q15: 2_800 },
            ],
            env: AdsrEnvelope {
                attack_ms: 12,
                decay_ms: 340,
                sustain_q15: 11_000,
                hold_ms: 180,
                release_ms: 1_020,
            },
        },
        // 5. Crystalline glass bell #3: C#5 (554.37 Hz, major 7th), pan mid-left.
        VoiceSpec {
            start_ms: 230,
            freq_start_chz: 55_437,
            freq_end_chz: 55_437,
            gain_q15: 7_600,
            pan: -22,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_000 },
                Partial { mult: 2, detune_chz: 45, amp_q15: 9_000 },
                Partial { mult: 4, detune_chz: 0, amp_q15: 2_200 },
            ],
            env: AdsrEnvelope {
                attack_ms: 10,
                decay_ms: 360,
                sustain_q15: 10_000,
                hold_ms: 160,
                release_ms: 980,
            },
        },
        // 6. Crystalline glass bell #4: E5 (659.25 Hz, major 9th!), pan right.
        VoiceSpec {
            start_ms: 345,
            freq_start_chz: 65_925,
            freq_end_chz: 65_925,
            gain_q15: 8_200,
            pan: 36,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_000 },
                Partial { mult: 2, detune_chz: -40, amp_q15: 9_200 },
                Partial { mult: 3, detune_chz: 60, amp_q15: 2_500 },
            ],
            env: AdsrEnvelope {
                attack_ms: 10,
                decay_ms: 380,
                sustain_q15: 11_000,
                hold_ms: 150,
                release_ms: 880,
            },
        },
        // 7. Crown bell resolve: D5 (587.33 Hz) + airy D6 (1174.66 Hz) sparkle, center.
        VoiceSpec {
            start_ms: 470,
            freq_start_chz: 58_733,
            freq_end_chz: 58_733,
            gain_q15: 8_600,
            pan: 0,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 22_000 },
                Partial { mult: 2, detune_chz: 25, amp_q15: 11_500 },
                Partial { mult: 4, detune_chz: -30, amp_q15: 3_200 },
            ],
            env: AdsrEnvelope {
                attack_ms: 12,
                decay_ms: 400,
                sustain_q15: 9_500,
                hold_ms: 120,
                release_ms: 780,
            },
        },
    ];

    render_voices(SoundEffect::StartupChime.duration_ms(), &VOICES)
}

/// Synthesizes a subtle, crisp Aero glass UI click (48 kHz, 16-bit stereo).
pub fn synthesize_ui_click() -> Vec<i16> {
    const VOICES: [VoiceSpec; 2] = [
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 195_000,
            freq_end_chz: 92_000,
            gain_q15: 14_500,
            pan: 0,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 26_000 },
                Partial { mult: 2, detune_chz: 0, amp_q15: 9_000 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 3_000 },
            ],
            env: AdsrEnvelope {
                attack_ms: 1,
                decay_ms: 10,
                sustain_q15: 2_000,
                hold_ms: 0,
                release_ms: 10,
            },
        },
        VoiceSpec {
            start_ms: 2,
            freq_start_chz: 320_000,
            freq_end_chz: 240_000,
            gain_q15: 5_500,
            pan: 8,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 28_000 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 1,
                decay_ms: 6,
                sustain_q15: 0,
                hold_ms: 0,
                release_ms: 4,
            },
        },
    ];
    render_voices(SoundEffect::UiClick.duration_ms(), &VOICES)
}

/// Synthesizes a gentle ascending two-note Aero window chime (`A5 -> E6`, 48 kHz stereo).
pub fn synthesize_window_chime() -> Vec<i16> {
    const VOICES: [VoiceSpec; 2] = [
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 88_000, // A5 = 880 Hz
            freq_end_chz: 88_000,
            gain_q15: 11_500,
            pan: -20,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: 25, amp_q15: 7_500 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 1_800 },
            ],
            env: AdsrEnvelope {
                attack_ms: 8,
                decay_ms: 90,
                sustain_q15: 5_000,
                hold_ms: 10,
                release_ms: 120,
            },
        },
        VoiceSpec {
            start_ms: 75,
            freq_start_chz: 131_851, // E6 = 1318.51 Hz
            freq_end_chz: 131_851,
            gain_q15: 11_000,
            pan: 22,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: -20, amp_q15: 6_800 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 8,
                decay_ms: 95,
                sustain_q15: 4_500,
                hold_ms: 15,
                release_ms: 105,
            },
        },
    ];
    render_voices(SoundEffect::WindowChime.duration_ms(), &VOICES)
}

/// Synthesizes a refined double muted Aero error tone (48 kHz stereo).
pub fn synthesize_error_tone() -> Vec<i16> {
    const VOICES: [VoiceSpec; 4] = [
        // First soft chord: E4 (329.63 Hz) + Bb3 (233.08 Hz)
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 32_963,
            freq_end_chz: 32_200,
            gain_q15: 10_500,
            pan: -12,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: 0, amp_q15: 6_500 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 2_200 },
            ],
            env: AdsrEnvelope {
                attack_ms: 6,
                decay_ms: 65,
                sustain_q15: 5_000,
                hold_ms: 15,
                release_ms: 60,
            },
        },
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 23_308,
            freq_end_chz: 22_900,
            gain_q15: 9_500,
            pan: 12,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 26_000 },
                Partial { mult: 2, detune_chz: 0, amp_q15: 5_000 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 6,
                decay_ms: 65,
                sustain_q15: 5_000,
                hold_ms: 15,
                release_ms: 60,
            },
        },
        // Second descending thud: C4 (261.63 Hz) + G3 (196.00 Hz)
        VoiceSpec {
            start_ms: 145,
            freq_start_chz: 26_163,
            freq_end_chz: 25_200,
            gain_q15: 11_000,
            pan: -8,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: 0, amp_q15: 6_000 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 1_800 },
            ],
            env: AdsrEnvelope {
                attack_ms: 6,
                decay_ms: 95,
                sustain_q15: 4_500,
                hold_ms: 20,
                release_ms: 110,
            },
        },
        VoiceSpec {
            start_ms: 145,
            freq_start_chz: 19_600,
            freq_end_chz: 19_000,
            gain_q15: 10_000,
            pan: 8,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 27_000 },
                Partial { mult: 2, detune_chz: 0, amp_q15: 4_500 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 6,
                decay_ms: 95,
                sustain_q15: 4_500,
                hold_ms: 20,
                release_ms: 110,
            },
        },
    ];
    render_voices(SoundEffect::ErrorTone.duration_ms(), &VOICES)
}

/// Synthesizes an uplifting crystalline update-ready chime (`C5 -> G5 -> D6` over warm `E5` pad).
pub fn synthesize_update_ready() -> Vec<i16> {
    const VOICES: [VoiceSpec; 4] = [
        // Warm E4/C4 harmonic bed
        VoiceSpec {
            start_ms: 0,
            freq_start_chz: 32_963, // E4
            freq_end_chz: 32_963,
            gain_q15: 6_800,
            pan: 0,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_000 },
                Partial { mult: 2, detune_chz: 35, amp_q15: 7_500 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 60,
                decay_ms: 220,
                sustain_q15: 11_000,
                hold_ms: 120,
                release_ms: 360,
            },
        },
        // Bell 1: C5 (523.25 Hz)
        VoiceSpec {
            start_ms: 10,
            freq_start_chz: 52_325,
            freq_end_chz: 52_325,
            gain_q15: 9_600,
            pan: -30,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 25_000 },
                Partial { mult: 2, detune_chz: 30, amp_q15: 8_500 },
                Partial { mult: 3, detune_chz: 0, amp_q15: 2_200 },
            ],
            env: AdsrEnvelope {
                attack_ms: 8,
                decay_ms: 170,
                sustain_q15: 7_000,
                hold_ms: 40,
                release_ms: 320,
            },
        },
        // Bell 2: G5 (783.99 Hz)
        VoiceSpec {
            start_ms: 135,
            freq_start_chz: 78_399,
            freq_end_chz: 78_399,
            gain_q15: 9_800,
            pan: 25,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_500 },
                Partial { mult: 2, detune_chz: -25, amp_q15: 8_800 },
                Partial { mult: 3, detune_chz: 40, amp_q15: 2_000 },
            ],
            env: AdsrEnvelope {
                attack_ms: 8,
                decay_ms: 180,
                sustain_q15: 7_500,
                hold_ms: 50,
                release_ms: 340,
            },
        },
        // Bell 3: D6 (1174.66 Hz — radiant major 9th!)
        VoiceSpec {
            start_ms: 270,
            freq_start_chz: 117_466,
            freq_end_chz: 117_466,
            gain_q15: 9_400,
            pan: 0,
            partials: [
                Partial { mult: 1, detune_chz: 0, amp_q15: 24_000 },
                Partial { mult: 2, detune_chz: 30, amp_q15: 8_000 },
                Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
            ],
            env: AdsrEnvelope {
                attack_ms: 8,
                decay_ms: 190,
                sustain_q15: 6_500,
                hold_ms: 60,
                release_ms: 250,
            },
        },
    ];
    render_voices(SoundEffect::UpdateReady.duration_ms(), &VOICES)
}

/// Synthesizes any built-in [`SoundEffect`] into 48 kHz 16-bit interleaved stereo PCM.
pub fn synthesize_effect(effect: SoundEffect) -> Vec<i16> {
    match effect {
        SoundEffect::StartupChime => synthesize_startup_chime(),
        SoundEffect::UiClick => synthesize_ui_click(),
        SoundEffect::WindowChime => synthesize_window_chime(),
        SoundEffect::ErrorTone => synthesize_error_tone(),
        SoundEffect::UpdateReady => synthesize_update_ready(),
    }
}

/// Synthesizes a smooth, click-free 48 kHz 16-bit stereo sine tone at `freq_hz` for `duration_ms`.
pub fn synthesize_tone(freq_hz: u32, duration_ms: u32) -> Vec<i16> {
    if freq_hz == 0 || duration_ms == 0 {
        return Vec::new();
    }
    let attack_ms = (duration_ms / 10).clamp(2, 20);
    let release_ms = (duration_ms / 6).clamp(4, 40);
    let hold_ms = duration_ms.saturating_sub(attack_ms + release_ms);

    let voice = [VoiceSpec {
        start_ms: 0,
        freq_start_chz: freq_hz.saturating_mul(100),
        freq_end_chz: freq_hz.saturating_mul(100),
        gain_q15: 18_000,
        pan: 0,
        partials: [
            Partial { mult: 1, detune_chz: 0, amp_q15: 29_000 },
            Partial { mult: 2, detune_chz: 0, amp_q15: 3_200 },
            Partial { mult: 0, detune_chz: 0, amp_q15: 0 },
        ],
        env: AdsrEnvelope {
            attack_ms,
            decay_ms: 0,
            sustain_q15: 32_767,
            hold_ms,
            release_ms,
        },
    }];
    render_voices(duration_ms, &voice)
}

/// Computes the peak absolute amplitude (`0..=32767`) across an `i16` PCM slice.
pub fn peak_abs_i16(samples: &[i16]) -> u16 {
    let mut peak: u16 = 0;
    for &s in samples {
        let a = s.unsigned_abs();
        if a > peak {
            peak = a;
        }
    }
    peak
}

/// Computes integer root-mean-square (RMS) energy across an `i16` PCM slice using pure integer math.
pub fn rms_i16(samples: &[i16]) -> u16 {
    if samples.is_empty() {
        return 0;
    }
    let mut sum_sq: u128 = 0;
    for &s in samples {
        let v = s.unsigned_abs() as u128;
        sum_sq += v * v;
    }
    let mean_sq = (sum_sq / (samples.len() as u128)) as u64;
    isqrt_u64(mean_sq).min(u16::MAX as u64) as u16
}

/// Exact integer square root `floor(sqrt(n))` without floating point.
#[inline]
const fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((64 - n.leading_zeros() + 1) / 2);
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}
