//! Bounded, source-linked spectral previews for the DW Sampler IMG panel.
//!
//! Each column analyses one 1024-frame window, spread over the visible sample time range. Disk samples are read through a
//! cursor, never decoded whole. Call on a worker: this does file I/O for streamed samples and is not real-time safe.

use std::ops::Range;

use crate::slicer::fft;
use crate::stream::{Cursor, Pcm};

pub const WIDTH: usize = 192;
pub const HEIGHT: usize = 96;
const WINDOW: usize = 1024;
const BINS: usize = WINDOW / 2 + 1;

/// Row-major intensity, high frequencies at the top, over −80…0 dB. The dimensions and work are fixed regardless
/// of sample length; the image is an overview of sampled windows, not an exhaustive analysis of every frame.
#[derive(Clone, Debug)]
pub struct Image {
    pub levels: Vec<u8>,
    /// Strongest local peak in Hz at each `levels` index, or zero without a peak above the −80 dB floor.
    pub frequencies: Vec<f32>,
    pub low_hz: f32,
    pub high_hz: f32,
}

/// Check both neighbours across row boundaries so the flank of a louder peak cannot become a new tone.
fn peak_hz(power: &[f64; BINS], bins: Range<usize>, bin_hz: f64) -> f32 {
    const FLOOR: f64 = 1e-4 * WINDOW as f64 / 4.0;
    let Some(k) = bins
        .filter(|&k| {
            power[k] > FLOOR * FLOOR
                && power[k] > power[k - 1]
                && (k == BINS - 1 || power[k] >= power[k + 1])
        })
        .max_by(|&i, &j| power[i].total_cmp(&power[j]))
    else {
        return 0.0;
    };
    // The vertex of a parabola through three log powers gives a fractional FFT bin. A real channel's
    // spectrum is symmetric around Nyquist, so a peak there is already centred.
    let delta = if k == BINS - 1 {
        0.0
    } else {
        let a = power[k - 1].max(f64::MIN_POSITIVE).ln();
        let b = power[k].ln();
        let c = power[k + 1].max(f64::MIN_POSITIVE).ln();
        let curvature = a - 2.0 * b + c;
        if curvature < -1e-12 {
            (0.5 * (a - c) / curvature).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    };
    ((k as f64 + delta) * bin_hz) as f32
}

/// Builds an overview of `range`, clipped to `pcm`. Cancellation is checked between windows. On the browser only
/// samples already in RAM are admitted; callers must not make a UI frame open a streamed file.
pub fn render(pcm: &Pcm, range: Range<usize>, cancelled: impl Fn() -> bool) -> Option<Image> {
    render_view(pcm, range.clone(), range, cancelled)
}

/// Reanalyses the visible time range at full column resolution. FFT windows retain their context from the
/// complete source region, so zooming does not introduce a false fade at the viewport edges. Both ranges use
/// original PCM frame coordinates and never alter the source or its loop points.
pub fn render_view(
    pcm: &Pcm,
    source: Range<usize>,
    visible: Range<usize>,
    cancelled: impl Fn() -> bool,
) -> Option<Image> {
    let start = source.start.min(pcm.frames());
    let end = source.end.min(pcm.frames());
    if end <= start || pcm.sample_rate() == 0 || cancelled() {
        return None;
    }
    let visible_start = visible.start.max(start);
    let visible_end = visible.end.min(end);
    if visible_end <= visible_start {
        return None;
    }
    #[cfg(target_arch = "wasm32")]
    if matches!(pcm, Pcm::Disk(_)) {
        return None;
    }
    let mut cursor = match pcm {
        Pcm::Ram(_) => None,
        Pcm::Disk(stream) => Some(Cursor::open(&stream.source)?),
    };
    let (mut left, mut right) = ([0.0; WINDOW], [0.0; WINDOW]);
    let (mut re, mut im) = ([0.0; WINDOW], [0.0; WINDOW]);
    let window: [f64; WINDOW] = std::array::from_fn(|i| {
        0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / WINDOW as f64).cos()
    });
    let bin_hz = f64::from(pcm.sample_rate()) / WINDOW as f64;
    let high_hz = pcm.sample_rate() as f32 / 2.0;
    let low_hz = (pcm.sample_rate() as f32 / WINDOW as f32)
        .max(20.0)
        .min(high_hz * 0.5);
    // Geometric halfway boundaries give every FFT bin a row, including high-frequency bins that would fall
    // between two logarithmically spaced point samples. Low rows narrower than one bin repeat that bin.
    let edges: [usize; HEIGHT + 1] = std::array::from_fn(|y| {
        if y == 0 {
            return WINDOW / 2 + 1;
        }
        if y == HEIGHT {
            return 1;
        }
        let f = 1.0 - (y as f32 - 0.5) / (HEIGHT - 1) as f32;
        let hz = low_hz * (high_hz / low_hz).powf(f);
        (hz * WINDOW as f32 / pcm.sample_rate() as f32)
            .ceil()
            .clamp(1.0, (WINDOW / 2 + 1) as f32) as usize
    });
    let mut image = Image {
        levels: vec![0; WIDTH * HEIGHT],
        frequencies: vec![0.0; WIDTH * HEIGHT],
        low_hz,
        high_hz,
    };
    for x in 0..WIDTH {
        if cancelled() {
            return None;
        }
        // Centre each window on the same source position that Time selects. Zero padding keeps the axes honest
        // at the region boundaries and gives short samples a useful time axis too.
        let center = visible_start
            + ((visible_end - visible_start - 1) as f64 * x as f64 / (WIDTH - 1) as f64) as usize;
        let before = (center - start).min(WINDOW / 2);
        let from = center - before;
        let pad = WINDOW / 2 - before;
        left.fill(0.0);
        right.fill(0.0);
        let len = (WINDOW - pad).min(end - from);
        match pcm {
            Pcm::Ram(data) => {
                left[pad..pad + len].copy_from_slice(&data.left[from..from + len]);
                let r = data.right.as_deref().unwrap_or(&data.left);
                right[pad..pad + len].copy_from_slice(&r[from..from + len]);
            }
            Pcm::Disk(stream) => {
                cursor.as_mut()?.read(
                    &stream.source,
                    from,
                    &mut left[pad..pad + len],
                    &mut right[pad..pad + len],
                );
            }
        }
        // Pack the two channels into one complex FFT. Summing their powers after separating them avoids
        // cancelling anti-phase stereo content in a source preview.
        for i in 0..WINDOW {
            re[i] = f64::from(left[i]) * window[i];
            im[i] = f64::from(right[i]) * window[i];
        }
        fft(&mut re, &mut im);
        let powers: [f64; BINS] = std::array::from_fn(|k| {
            let mirror = (WINDOW - k) % WINDOW;
            let lr = 0.5 * (re[k] + re[mirror]);
            let li = 0.5 * (im[k] - im[mirror]);
            let rr = 0.5 * (im[k] + im[mirror]);
            let ri = 0.5 * (re[mirror] - re[k]);
            (lr * lr + li * li + rr * rr + ri * ri) * 0.5
        });
        for y in 0..HEIGHT {
            let low = edges[y + 1].min(WINDOW / 2);
            let high = edges[y].max(low + 1);
            let power = powers[low..high].iter().copied().fold(0.0_f64, f64::max);
            let magnitude = power.sqrt() * (4.0 / WINDOW as f64);
            let db = 20.0 * magnitude.max(1e-10).log10();
            let index = y * WIDTH + x;
            image.levels[index] = ((db + 80.0) / 80.0 * 255.0).clamp(0.0, 255.0) as u8;

            image.frequencies[index] = peak_hz(&powers, low..high, bin_hz);
        }
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample::SampleData;
    use std::sync::Arc;

    fn tone(hz: f32, opposite: bool) -> Pcm {
        let left: Arc<[f32]> = (0..8192)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin() * 0.5)
            .collect();
        let right = opposite.then(|| left.iter().map(|s| -s).collect());
        Arc::new(SampleData {
            sample_rate: 48_000,
            left,
            right,
            ..Default::default()
        })
        .into()
    }

    #[test]
    fn the_brightest_band_tracks_source_frequency_even_with_opposite_stereo_phase() {
        for (frequency, opposite) in [
            (1503.0, false),
            (1503.0, true),
            (8000.0, false),
            (12_000.0, false),
        ] {
            let pcm = tone(frequency, opposite);
            let image = render(&pcm, 0..pcm.frames(), || false).unwrap();
            let y = (0..HEIGHT)
                .max_by_key(|&y| image.levels[y * WIDTH + WIDTH / 2])
                .unwrap();
            let hz = image.low_hz
                * (image.high_hz / image.low_hz).powf(1.0 - y as f32 / (HEIGHT - 1) as f32);
            assert!(
                (hz - frequency).abs() < frequency * 0.1,
                "{frequency}: {hz}"
            );
            assert!(image.levels[y * WIDTH + WIDTH / 2] > 210);
            assert_eq!(image.levels.len(), WIDTH * HEIGHT);
            assert_eq!(image.frequencies.len(), image.levels.len());
            let measured = image.frequencies[y * WIDTH + WIDTH / 2];
            assert!(
                (measured - frequency).abs() < frequency * 0.003,
                "refined {frequency} Hz as {measured} Hz, opposite stereo {opposite}"
            );
        }
    }

    #[test]
    fn silence_stays_dark_and_an_empty_or_cancelled_range_has_no_image() {
        let pcm: Pcm = Arc::new(SampleData {
            sample_rate: 48_000,
            left: vec![0.0; 17].into(),
            ..Default::default()
        })
        .into();
        assert!(
            render(&pcm, 0..17, || false)
                .unwrap()
                .levels
                .iter()
                .all(|&v| v == 0)
        );
        assert!(
            render(&pcm, 0..17, || false)
                .unwrap()
                .frequencies
                .iter()
                .all(|&hz| hz == 0.0)
        );
        assert!(render(&pcm, 17..17, || false).is_none());
        assert!(render(&pcm, 0..17, || true).is_none());
        let calls = std::cell::Cell::new(0);
        assert!(
            render(&pcm, 0..17, || {
                let count = calls.get();
                calls.set(count + 1);
                count >= 3
            })
            .is_none()
        );
    }

    #[test]
    fn time_zoom_reanalyses_pcm_to_reveal_transients_between_overview_columns() {
        // The 192-column overview misses this short burst between its widely spaced analysis windows. A time
        // zoom must analyse the original PCM again, rather than just stretch the empty overview pixels.
        let mut left = vec![0.0; 1_048_576];
        for (i, value) in left[1940..2068].iter_mut().enumerate() {
            *value = (std::f32::consts::TAU * 6000.0 * i as f32 / 48_000.0).sin() * 0.5;
        }
        let pcm: Pcm = Arc::new(SampleData {
            sample_rate: 48_000,
            left: left.into(),
            ..Default::default()
        })
        .into();
        let overview = render(&pcm, 0..pcm.frames(), || false).unwrap();
        assert!(overview.levels.iter().all(|&v| v == 0));
        let zoom = render_view(&pcm, 0..pcm.frames(), 0..pcm.frames() / 32, || false).unwrap();
        assert!(
            zoom.levels.iter().any(|&v| v > 150),
            "32x time zoom exposes the actual burst"
        );
        assert_eq!(zoom.low_hz, overview.low_hz);
        assert_eq!(zoom.high_hz, overview.high_hz);
        assert_eq!(
            pcm.frames(),
            1_048_576,
            "zoom does not stretch the audio or its source duration"
        );
    }

    #[test]
    fn time_zoom_retains_fft_context_at_view_edges_but_respects_the_source_zone() {
        let pcm = tone(1500.0, false);
        let zoom = render_view(&pcm, 0..pcm.frames(), 4096..6144, || false).unwrap();
        let peak = |x| {
            (0..HEIGHT)
                .map(|y| zoom.levels[y * WIDTH + x])
                .max()
                .unwrap()
        };
        assert!(
            peak(0) > 225 && peak(WIDTH - 1) > 225,
            "viewport edges retain the surrounding sample"
        );
        assert!(peak(0).abs_diff(peak(WIDTH / 2)) <= 1);
        let single = render_view(&pcm, 0..pcm.frames(), 4096..4097, || false).unwrap();
        assert!((0..HEIGHT).all(|y| {
            single.levels[y * WIDTH..(y + 1) * WIDTH]
                .iter()
                .all(|&v| v == single.levels[y * WIDTH])
        }));
        assert!(render_view(&pcm, 1000..2000, 2000..3000, || false).is_none());
        assert!(render_view(&pcm, 1000..2000, 1000..1100, || true).is_none());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_streamed_region_matches_the_same_pcm_in_memory() {
        use crate::stream::{Source, Streamed};
        let pcm = tone(8000.0, true);
        let Pcm::Ram(data) = &pcm else { unreachable!() };
        let bytes =
            crate::wav_writer::float32_wav(48_000, &[&*data.left, data.right.as_deref().unwrap()]);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("dw-image-{}-{stamp}.wav", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let disk = Pcm::Disk(Arc::new(
            Streamed::new(Source::open(&path).unwrap(), &[]).unwrap(),
        ));
        let ram_image = render(&pcm, 1000..7000, || false).unwrap();
        let disk_image = render(&disk, 1000..7000, || false).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(ram_image.levels, disk_image.levels);
        assert_eq!(ram_image.frequencies, disk_image.frequencies);
    }
}
