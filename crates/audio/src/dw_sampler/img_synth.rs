//! Bounded additive resynthesis for the sample-linked IMG controls.
//!
//! This is Honeydew's own spectral model, not Harmor's proprietary resynthesizer. The controls act on spectral
//! amplitudes and frequency offsets: Mix never crossfades back to a dry PCM cursor. One [`Analyzer`] is shared by
//! all voices; each [`Synthesis`] retains only a fixed oscillator bank and its spectral envelope.

use std::f32::consts::{PI, TAU};

use crate::slicer::fft;

pub(super) const WINDOW: usize = 1024;
pub(super) const HOP: usize = 256;
const BINS: usize = WINDOW / 2 + 1;
const PARTIALS: usize = 64;
const ENVELOPE: usize = 32;
const TICK: usize = 16;

/// Physical control values. Frequency Scale multiplies deviations from the nearest source-root harmonic,
/// rather than transposing every partial. The note's pitch is supplied separately to [`Synthesis::frame`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Controls {
    pub gain_scale: f32,
    pub gain_mix: f32,
    pub freq_scale: f32,
    /// Octave / Hz / Wide Hz / Unison. Wide Hz uses the caller's expanded Scale range.
    pub freq_mode: usize,
    pub form_shift: f32,
    pub form_mix: f32,
    /// Negative enhances transients; positive adds frequency-dependent phase dispersion.
    pub sharp: f32,
    pub gain_curve: usize,
    pub freq_curve: usize,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            gain_scale: 1.0,
            gain_mix: 1.0,
            freq_scale: 1.0,
            freq_mode: 1,
            form_shift: 1.0,
            form_mix: 0.0,
            sharp: 0.0,
            gain_curve: 4,
            freq_curve: 4,
        }
    }
}

fn bounded(v: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        fallback
    }
}

impl Controls {
    fn bounded(self) -> Self {
        Self {
            gain_scale: bounded(self.gain_scale, 0.0, 8.0, 1.0),
            gain_mix: bounded(self.gain_mix, 0.0, 1.0, 1.0),
            freq_scale: bounded(self.freq_scale, 0.0, 16.0, 1.0),
            freq_mode: self.freq_mode.min(3),
            form_shift: bounded(self.form_shift, 0.25, 4.0, 1.0),
            form_mix: bounded(self.form_mix, 0.0, 1.0, 0.0),
            sharp: bounded(self.sharp, -1.0, 1.0, 0.0),
            gain_curve: self.gain_curve.min(6),
            freq_curve: self.freq_curve.min(6),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Partial {
    source_hz: f32,
    from_hz: f32,
    to_hz: f32,
    from_gain: [f32; 2],
    to_gain: [f32; 2],
    sin: [f32; 2],
    cos: [f32; 2],
    rotation: [f32; 2],
    form: [f32; 2],
    spread: [f32; 2],
}

impl Partial {
    fn active(&self) -> bool {
        self.from_gain
            .iter()
            .chain(&self.to_gain)
            .any(|&v| v.abs() > 1e-9)
    }
}

/// Copyable oscillator state: clearing or recycling a voice allocates nothing.
#[derive(Clone, Copy)]
pub(super) struct Synthesis {
    partials: [Partial; PARTIALS],
    envelope: [[f32; ENVELOPE]; 2],
    source_rate: f32,
    controls: Controls,
    age: usize,
    tick: usize,
    last_pitch: f64,
    energy: f32,
    initialized: bool,
}

impl Default for Synthesis {
    fn default() -> Self {
        Self {
            partials: [Partial::default(); PARTIALS],
            envelope: [[0.0; ENVELOPE]; 2],
            source_rate: 48_000.0,
            controls: Controls::default(),
            age: HOP,
            tick: 0,
            last_pitch: f64::NAN,
            energy: 0.0,
            initialized: false,
        }
    }
}

fn curve(kind: usize, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match kind {
        0 => 1.0,
        1 => (t * (2.0 - t)).sqrt(),
        2 => 0.5 - 0.5 * (PI * t).cos(),
        4 => t * t * (3.0 - 2.0 * t),
        _ => t,
    }
}

fn target(from: f32, to: f32, kind: usize) -> f32 {
    match kind {
        5 => to.max(from), // Rise: falling values hold.
        6 => to.min(from), // Fall: rising values hold.
        _ => to,
    }
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn envelope_at(envelope: &[f32; ENVELOPE], hz: f32, rate: f32) -> f32 {
    let low = 20.0_f32.min(rate * 0.125);
    let high = rate * 0.5;
    let p = ((hz.max(low) / low).ln() / (high / low).ln() * (ENVELOPE - 1) as f32)
        .clamp(0.0, (ENVELOPE - 1) as f32);
    let i = p as usize;
    lerp(
        envelope[i],
        envelope[(i + 1).min(ENVELOPE - 1)],
        p - i as f32,
    )
}

impl Synthesis {
    /// A one-shot may retire once the last spectral targets have faded out.
    pub(super) fn finished(&self) -> bool {
        !self.initialized
            || (self.age >= HOP
                && self
                    .partials
                    .iter()
                    .all(|p| p.to_gain.iter().all(|v| v.abs() <= 1e-9)))
    }

    pub(super) fn started(&self) -> bool {
        self.initialized
    }

    /// Fade the current spectrum to silence without analysing an artificial zero window.
    pub(super) fn silence(&mut self) {
        let t = curve(
            self.controls.gain_curve,
            self.age.min(HOP) as f32 / HOP as f32,
        );
        for partial in &mut self.partials {
            for c in 0..2 {
                partial.from_gain[c] = lerp(partial.from_gain[c], partial.to_gain[c], t);
            }
            partial.to_gain = [0.0; 2];
        }
        self.age = 0;
    }

    /// One output frame. The frequency and gain trajectories are independent; frozen source analyses keep
    /// oscillating at the played pitch. Oscillator rotations are recalculated at most once per 16 samples.
    pub(super) fn frame(&mut self, pitch_ratio: f64, output_rate: f32) -> (f32, f32) {
        if !self.initialized {
            return (0.0, 0.0);
        }
        let rate = bounded(output_rate, 1000.0, 768_000.0, 48_000.0);
        let pitch = if pitch_ratio.is_finite() {
            pitch_ratio.clamp(0.0001, 256.0) as f32
        } else {
            1.0
        };
        let age = self.age.min(HOP) as f32 / HOP as f32;
        let gain_t = curve(self.controls.gain_curve, age);
        let freq_t = curve(self.controls.freq_curve, age);
        if self.tick == 0 || !self.last_pitch.is_finite() {
            for partial in &mut self.partials {
                if !partial.active() {
                    continue;
                }
                let hz = lerp(partial.from_hz, partial.to_hz, freq_t) * pitch;
                partial.rotation = (TAU * hz / rate).sin_cos().into();
                let spread = self.controls.sharp.max(0.0)
                    * PI
                    * (partial.source_hz / self.source_rate * 63.0).sin();
                let (sin, cos) = spread.sin_cos();
                partial.spread = [sin, cos];
                for channel in 0..2 {
                    partial.form[channel] =
                        if self.controls.form_mix == 0.0 || partial.source_hz <= 0.0 {
                            1.0
                        } else {
                            let original = envelope_at(
                                &self.envelope[channel],
                                partial.source_hz,
                                self.source_rate,
                            );
                            let shifted = envelope_at(
                                &self.envelope[channel],
                                hz / self.controls.form_shift,
                                self.source_rate,
                            );
                            let ratio = if original > 1e-8 {
                                (shifted / original).clamp(0.0, 4.0)
                            } else {
                                0.0
                            };
                            lerp(1.0, ratio, self.controls.form_mix)
                        };
                    // Keep recurrence rounding from accumulating over arbitrarily long held notes.
                    let norm = (partial.sin[channel] * partial.sin[channel]
                        + partial.cos[channel] * partial.cos[channel])
                        .sqrt();
                    if norm > 0.0 {
                        partial.sin[channel] /= norm;
                        partial.cos[channel] /= norm;
                    }
                }
            }
            self.last_pitch = f64::from(pitch);
        }
        let mut out = [0.0; 2];
        for partial in &mut self.partials {
            if !partial.active() {
                continue;
            }
            let hz = lerp(partial.from_hz, partial.to_hz, freq_t) * pitch;
            let audible = hz < rate * 0.49;
            let [rs, rc] = partial.rotation;
            let [ss, sc] = partial.spread;
            for channel in 0..2 {
                if audible {
                    let wave = if hz < 0.5 {
                        partial.cos[channel]
                    } else {
                        partial.cos[channel] * sc - partial.sin[channel] * ss
                    };
                    out[channel] += wave
                        * lerp(partial.from_gain[channel], partial.to_gain[channel], gain_t)
                        * partial.form[channel];
                }
                let (sin, cos) = (partial.sin[channel], partial.cos[channel]);
                partial.sin[channel] = sin * rc + cos * rs;
                partial.cos[channel] = cos * rc - sin * rs;
            }
        }
        self.age = self.age.saturating_add(1).min(HOP);
        self.tick = (self.tick + 1) % TICK;
        (out[0], out[1])
    }
}

#[derive(Clone, Copy, Default)]
struct Peak {
    hz: f32,
    gain: [f32; 2],
    phase: [f32; 2],
    strength: f32,
}

struct Workspace {
    re: [f64; WINDOW],
    im: [f64; WINDOW],
    window: [f32; WINDOW],
    magnitudes: [[f32; BINS]; 2],
    phases: [[f32; BINS]; 2],
    peaks: [Peak; PARTIALS],
}

/// One shared, preallocated FFT workspace. All analysis and synthesis calls are allocation-free.
pub(super) struct Analyzer(Box<Workspace>);

impl Analyzer {
    pub(super) fn new() -> Self {
        let mut workspace = Box::new(Workspace {
            re: [0.0; WINDOW],
            im: [0.0; WINDOW],
            window: [0.0; WINDOW],
            magnitudes: [[0.0; BINS]; 2],
            phases: [[0.0; BINS]; 2],
            peaks: [Peak::default(); PARTIALS],
        });
        for (i, value) in workspace.window.iter_mut().enumerate() {
            *value = 0.5 - 0.5 * (TAU * i as f32 / WINDOW as f32).cos();
        }
        Self(workspace)
    }

    pub(super) fn analyze(
        &mut self,
        synthesis: &mut Synthesis,
        left: &[f32; WINDOW],
        right: &[f32; WINDOW],
        source_rate: f32,
        root_hz: f32,
        controls: Controls,
    ) {
        let controls = controls.bounded();
        let rate = bounded(source_rate, 1000.0, 768_000.0, 48_000.0);
        let root = bounded(root_hz, 1.0, rate * 0.49, 261.6256);
        let work = &mut self.0;
        for (channel, input) in [left, right].into_iter().enumerate() {
            for i in 0..WINDOW {
                work.re[i] = f64::from(if input[i].is_finite() { input[i] } else { 0.0 })
                    * f64::from(work.window[i]);
                work.im[i] = 0.0;
            }
            fft(&mut work.re, &mut work.im);
            for k in 0..BINS {
                work.magnitudes[channel][k] = ((work.re[k] * work.re[k] + work.im[k] * work.im[k])
                    .sqrt()
                    * (4.0 / WINDOW as f64)) as f32;
                work.phases[channel][k] = work.im[k].atan2(work.re[k]) as f32;
            }
            work.magnitudes[channel][0] *= 0.5;
        }
        let strength = |k: usize| work.magnitudes[0][k].hypot(work.magnitudes[1][k]);
        let maximum = (0..BINS).map(strength).fold(0.0_f32, f32::max);
        let threshold = (maximum * 0.001).max(1e-7);
        let mut count = 0;
        work.peaks.fill(Peak::default());
        for k in 0..BINS - 1 {
            let value = strength(k);
            if value < threshold || (k > 0 && strength(k - 1) >= value) || strength(k + 1) > value {
                continue;
            }
            let (delta, correction) = if k > 0 {
                let (a, b, c) = (
                    strength(k - 1).max(1e-15).ln(),
                    value.max(1e-15).ln(),
                    strength(k + 1).max(1e-15).ln(),
                );
                let denom = a - 2.0 * b + c;
                let delta = if denom.abs() > 1e-8 {
                    (0.5 * (a - c) / denom).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                let correction = (-0.25 * (a - c) * delta).exp();
                (delta, correction)
            } else {
                (0.0, 1.0)
            };
            let peak = Peak {
                hz: (k as f32 + delta) * rate / WINDOW as f32,
                gain: std::array::from_fn(|c| work.magnitudes[c][k] * correction),
                phase: std::array::from_fn(|c| work.phases[c][k] - PI * delta),
                strength: value * correction,
            };
            // Keep the strongest 64 peaks without sorting/allocating the entire spectrum.
            if count < PARTIALS {
                work.peaks[count] = peak;
                count += 1;
            } else {
                let weakest = (0..PARTIALS)
                    .min_by(|&a, &b| work.peaks[a].strength.total_cmp(&work.peaks[b].strength))
                    .unwrap();
                if peak.strength > work.peaks[weakest].strength {
                    work.peaks[weakest] = peak;
                }
            }
        }
        let first = !synthesis.initialized;
        let old_gain_t = curve(
            synthesis.controls.gain_curve,
            synthesis.age.min(HOP) as f32 / HOP as f32,
        );
        let old_freq_t = curve(
            synthesis.controls.freq_curve,
            synthesis.age.min(HOP) as f32 / HOP as f32,
        );
        for partial in &mut synthesis.partials {
            partial.from_hz = lerp(partial.from_hz, partial.to_hz, old_freq_t);
            for c in 0..2 {
                partial.from_gain[c] = lerp(partial.from_gain[c], partial.to_gain[c], old_gain_t);
            }
            partial.to_gain = [0.0; 2];
        }
        let mut maximum_gain = [0.0_f32; 2];
        let mut energy = [0.0; 2];
        let mut shaped_energy = [0.0; 2];
        for peak in &work.peaks[..count] {
            for c in 0..2 {
                maximum_gain[c] = maximum_gain[c].max(peak.gain[c]);
                energy[c] += peak.gain[c] * peak.gain[c];
            }
        }
        for peak in &mut work.peaks[..count] {
            for c in 0..2 {
                let relative = if maximum_gain[c] > 0.0 {
                    peak.gain[c] / maximum_gain[c]
                } else {
                    0.0
                };
                peak.gain[c] = if relative > 0.0 {
                    lerp(1.0, relative.powf(controls.gain_scale), controls.gain_mix)
                        * maximum_gain[c]
                } else {
                    0.0
                };
                shaped_energy[c] += peak.gain[c] * peak.gain[c];
            }
        }
        let now_energy = energy.iter().sum::<f32>().sqrt();
        let onset = if synthesis.energy > 1e-7 {
            ((now_energy - synthesis.energy) / now_energy.max(1e-7)).max(0.0)
        } else {
            0.0
        };
        let transient = 1.0 + controls.sharp.min(0.0).abs() * onset * 2.0;
        synthesis.energy = now_energy;
        let normalize: [f32; 2] = std::array::from_fn(|c| {
            if shaped_energy[c] > 0.0 {
                (energy[c] / shaped_energy[c]).sqrt() * transient
            } else {
                0.0
            }
        });
        let mut used = [false; PARTIALS];
        for peak in &work.peaks[..count] {
            // Reuse a nearby oscillator before an unused slot so modest source-frequency changes preserve phase.
            let matching = (0..PARTIALS)
                .filter(|&i| {
                    !used[i]
                        && synthesis.partials[i].active()
                        && (synthesis.partials[i].source_hz - peak.hz).abs()
                            <= rate / WINDOW as f32 * 1.5
                })
                .min_by(|&a, &b| {
                    (synthesis.partials[a].source_hz - peak.hz)
                        .abs()
                        .total_cmp(&(synthesis.partials[b].source_hz - peak.hz).abs())
                });
            let slot = matching.unwrap_or_else(|| {
                (0..PARTIALS)
                    .filter(|&i| !used[i])
                    .min_by(|&a, &b| {
                        synthesis.partials[a]
                            .from_gain
                            .iter()
                            .map(|v| v.abs())
                            .sum::<f32>()
                            .total_cmp(
                                &synthesis.partials[b]
                                    .from_gain
                                    .iter()
                                    .map(|v| v.abs())
                                    .sum::<f32>(),
                            )
                    })
                    .unwrap()
            });
            used[slot] = true;
            let partial = &mut synthesis.partials[slot];
            if matching.is_none() || first {
                *partial = Partial::default();
                for c in 0..2 {
                    let (sin, cos) = peak.phase[c].sin_cos();
                    partial.sin[c] = sin;
                    partial.cos[c] = cos;
                }
            }
            partial.source_hz = peak.hz;
            let harmonic = (peak.hz / root).round().max(1.0) * root;
            let hz = if peak.hz == 0.0 {
                0.0
            } else {
                match controls.freq_mode {
                    0 => harmonic * (peak.hz / harmonic).powf(controls.freq_scale),
                    3 => harmonic,
                    _ => harmonic + (peak.hz - harmonic) * controls.freq_scale,
                }
                .max(0.0)
            };
            partial.to_hz = if first {
                hz
            } else {
                target(partial.from_hz, hz, controls.freq_curve)
            };
            for c in 0..2 {
                let gain = peak.gain[c] * normalize[c];
                partial.to_gain[c] = if first {
                    gain
                } else {
                    target(partial.from_gain[c], gain, controls.gain_curve)
                };
            }
            if first || matching.is_none() {
                partial.from_hz = partial.to_hz;
            }
            if first {
                partial.from_gain = partial.to_gain;
            }
        }
        // Broad log-frequency envelopes carry formants, independently of individual oscillator frequencies.
        for c in 0..2 {
            for band in 0..ENVELOPE {
                let low = 20.0_f32.min(rate * 0.125);
                let hz = low * ((rate * 0.5) / low).powf(band as f32 / (ENVELOPE - 1) as f32);
                let center = (hz * WINDOW as f32 / rate) as usize;
                let radius = (center / 5).max(3);
                let from = center.saturating_sub(radius);
                let to = (center + radius + 1).min(BINS);
                synthesis.envelope[c][band] = work.magnitudes[c][from..to]
                    .iter()
                    .copied()
                    .fold(0.0, f32::max);
            }
        }
        synthesis.source_rate = rate;
        synthesis.controls = controls;
        synthesis.age = if first { HOP } else { 0 };
        synthesis.last_pitch = f64::NAN;
        synthesis.initialized = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(components: &[(f32, f32)]) -> ([f32; WINDOW], [f32; WINDOW]) {
        let (mut left, mut right) = ([0.0; WINDOW], [0.0; WINDOW]);
        for i in 0..WINDOW {
            let time = i as f32 / 48_000.0;
            for &(hz, gain) in components {
                left[i] += gain * (TAU * hz * time).sin();
                right[i] += gain * (TAU * hz * time).sin();
            }
        }
        (left, right)
    }

    fn render(controls: Controls, components: &[(f32, f32)], root: f32, pitch: f64) -> Vec<f32> {
        let (left, right) = window(components);
        let mut analyzer = Analyzer::new();
        let mut synth = Synthesis::default();
        analyzer.analyze(&mut synth, &left, &right, 48_000.0, root, controls);
        (0..16_384)
            .map(|_| synth.frame(pitch, 48_000.0).0)
            .collect()
    }

    fn projection(samples: &[f32], hz: f32) -> f32 {
        let (mut sin, mut cos) = (0.0_f64, 0.0_f64);
        for (i, &x) in samples.iter().enumerate() {
            let phase = f64::from(TAU * hz) * i as f64 / 48_000.0;
            sin += f64::from(x) * phase.sin();
            cos += f64::from(x) * phase.cos();
        }
        (2.0 * sin.hypot(cos) / samples.len() as f64) as f32
    }

    #[test]
    fn zero_spectrum_stays_silent_and_retires_after_the_fade() {
        let (left, right) = window(&[]);
        let mut analyzer = Analyzer::new();
        let mut synth = Synthesis::default();
        analyzer.analyze(
            &mut synth,
            &left,
            &right,
            48_000.0,
            440.0,
            Controls::default(),
        );
        assert!(synth.finished());
        assert!((0..HOP * 2).all(|_| synth.frame(1.0, 48_000.0) == (0.0, 0.0)));
    }

    #[test]
    fn a_dc_only_window_keeps_its_constant_component() {
        let (left, right) = ([0.25; WINDOW], [-0.5; WINDOW]);
        let mut analyzer = Analyzer::new();
        let mut synth = Synthesis::default();
        analyzer.analyze(
            &mut synth,
            &left,
            &right,
            48_000.0,
            440.0,
            Controls::default(),
        );
        let samples: Vec<_> = (0..HOP).map(|_| synth.frame(1.0, 48_000.0)).collect();
        assert!(
            samples
                .iter()
                .all(|&(l, r)| (l - 0.25).abs() < 0.002 && (r + 0.5).abs() < 0.002)
        );
    }

    #[test]
    fn gain_mix_selects_equal_spectral_amplitudes_or_the_source_envelope() {
        let components = [(937.5, 0.7), (1875.0, 0.07)];
        let original = render(Controls::default(), &components, 468.75, 1.0);
        let equalized = render(
            Controls {
                gain_mix: 0.0,
                ..Controls::default()
            },
            &components,
            468.75,
            1.0,
        );
        let at = |samples: &[f32]| {
            projection(&samples[4096..], 937.5) / projection(&samples[4096..], 1875.0)
        };
        let source_ratio = at(&original);
        let equal_ratio = at(&equalized);
        assert!(
            (source_ratio - 10.0).abs() < 1.0,
            "source ratio {source_ratio}"
        );
        assert!((equal_ratio - 1.0).abs() < 0.2, "equal ratio {equal_ratio}");
        let rms = |samples: &[f32]| {
            (samples[4096..]
                .iter()
                .map(|&x| f64::from(x * x))
                .sum::<f64>()
                / (samples.len() - 4096) as f64)
                .sqrt()
        };
        assert!((rms(&original) - rms(&equalized)).abs() < 0.08);
    }

    #[test]
    fn frequency_modes_preserve_the_source_offset_or_snap_to_root_harmonics() {
        let components = [(1093.75, 0.7)];
        let hz = render(Controls::default(), &components, 468.75, 1.0);
        let unison = render(
            Controls {
                freq_mode: 3,
                ..Controls::default()
            },
            &components,
            468.75,
            1.0,
        );
        let hz_source = projection(&hz[4096..], 1093.75);
        let hz_neighbour = projection(&hz[4096..], 937.5);
        let snapped = projection(&unison[4096..], 937.5);
        assert!(hz_source > hz_neighbour, "preserves 1093.75 Hz offset");
        assert!(
            snapped > 0.25,
            "unison snaps to the second root harmonic: {snapped}"
        );
    }

    #[test]
    fn interpolation_curves_remain_bounded_and_directional() {
        for i in 0..=100 {
            let t = i as f32 / 100.0;
            assert!((0.0..=1.0).contains(&curve(1, t)));
            assert!((0.0..=1.0).contains(&curve(2, t)));
            assert!((0.0..=1.0).contains(&curve(4, t)));
        }
        assert_eq!(target(1.0, 0.0, 5), 1.0);
        assert_eq!(target(0.0, 1.0, 5), 1.0);
        assert_eq!(target(1.0, 0.0, 6), 0.0);
        assert_eq!(target(0.0, 1.0, 6), 0.0);
    }
}
