//! DW Sampler playback, rendered offline. Constant (DC) zones make
//! the gain laws exact: the output is value × level² × velocity × zone gain × pan.

use std::sync::Arc;

use honeydew_audio::ProcessContext;
use honeydew_audio::dw_sampler::{
    DwSampler, DwZone, IMG_AUDITION, IMG_AUDITION_TIME, IMG_COARSE, IMG_ENABLE, IMG_FORM,
    IMG_FORM_MIX, IMG_FREQ_MODE, IMG_LEVEL_CURVE, IMG_LEVEL_SCALE, IMG_LOOP, IMG_LOOP_LENGTH,
    IMG_MIX, IMG_SCALE, IMG_SHARP, IMG_SHORT_LOOP, IMG_SMOOTH, IMG_SPEED, IMG_TIME, ImgPlayback,
    PARAMS, VOICES, img_loop_seconds, img_scale, img_speed,
};
use honeydew_audio::dwp::{Midi, Zone};
use honeydew_audio::instrument::Instrument;
use honeydew_audio::sample::{SampleData, SampleMeta};
use honeydew_audio::voice::lfo_rate_hz;

const RATE: f32 = 48_000.0;

fn context(start_beat: f64, playing: bool) -> ProcessContext {
    ProcessContext {
        sample_rate: RATE,
        tempo_bpm: 120.0,
        start_beat,
        playing,
    }
}

fn sample(rate: u32, left: Vec<f32>) -> Arc<SampleData> {
    Arc::new(SampleData {
        sample_rate: rate,
        left: left.into(),
        right: None,
        meta: SampleMeta::default(),
    })
}

fn dc(value: f32, frames: usize) -> Arc<SampleData> {
    sample(48_000, vec![value; frames])
}

fn sine(hz: f64, rate: u32, seconds: f64) -> Arc<SampleData> {
    let frames = (f64::from(rate) * seconds) as usize;
    let wave =
        (0..frames).map(|n| (std::f64::consts::TAU * hz * n as f64 / f64::from(rate)).sin() as f32);
    sample(rate, wave.collect())
}

/// Frame index / 1000: the value read shows the read position.
fn ramp(frames: usize) -> Arc<SampleData> {
    sample(48_000, (0..frames).map(|n| n as f32 / 1000.0).collect())
}

fn zone(sample: Arc<SampleData>, zone: Zone) -> DwZone {
    DwZone {
        zone,
        sample: sample.into(),
    }
}

fn keys(low: u8, high: u8) -> Zone {
    Zone {
        key_low: low,
        key_high: high,
        ..Zone::default()
    }
}

fn sampler(zones: Vec<DwZone>) -> DwSampler {
    DwSampler::new(RATE, zones, Midi::default())
}

fn render(dw: &mut DwSampler, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
    for (l, r) in left.chunks_mut(512).zip(right.chunks_mut(512)) {
        dw.process(l, r, context(0.0, false));
    }
    (left, right)
}

/// The first `frames` of the left channel after `key` starts at `velocity`.
fn play(dw: &mut DwSampler, key: u8, velocity: f32, frames: usize) -> Vec<f32> {
    dw.note_on(key, velocity, 0.5);
    render(dw, frames).0
}

/// The frequency from the first to the last rising zero crossing, interpolated.
fn pitch(x: &[f32]) -> f64 {
    let crossings: Vec<f64> = (1..x.len())
        .filter(|&n| x[n - 1] <= 0.0 && x[n] > 0.0)
        .map(|n| (n - 1) as f64 + f64::from(-x[n - 1] / (x[n] - x[n - 1])))
        .collect();
    assert!(crossings.len() > 2, "no pitch in {} frames", x.len());
    (crossings.len() - 1) as f64 * f64::from(RATE) / (crossings[crossings.len() - 1] - crossings[0])
}

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance * expected.abs(),
        "{actual} vs {expected}"
    );
}

#[test]
fn zones_are_chosen_by_key_and_velocity() {
    let layer = |low: u8, high: u8| Zone {
        root: 72,
        vel_low: low,
        vel_high: high,
        ..keys(60, 128)
    };
    let zones = vec![
        zone(dc(0.1, 9600), keys(0, 59)),
        zone(dc(0.2, 9600), layer(0, 63)),
        zone(dc(0.4, 9600), layer(64, 127)),
    ];
    let level = |key: u8, velocity: f32| play(&mut sampler(zones.clone()), key, velocity, 8)[4];
    assert_eq!(level(59, 1.0), 0.1);
    // round(127·vel) picks the layer; amplitude is linear in velocity.
    assert_eq!(level(60, 0.49), 0.2 * 0.49); // 62.2 → 62
    assert_eq!(level(60, 0.5), 0.4 * 0.5); // 63.5 → 64
    assert_eq!(level(127, 0.6), 0.4 * 0.6);
    assert_eq!(level(60, 1.0), 0.4);
    // No zone, no sound.
    let mut narrow = sampler(vec![zone(dc(0.5, 9600), keys(10, 20))]);
    assert_eq!(play(&mut narrow, 21, 1.0, 8), [0.0; 8]);
}

#[test]
fn pitch_follows_the_step_law() {
    // A 441 Hz sine recorded at 44.1 kHz, root 48, played at 48 kHz.
    let piano = vec![
        zone(sine(441.0, 44_100, 2.0), keys(0, 59)),
        zone(
            sine(300.0, 44_100, 2.0),
            Zone {
                root: 60,
                ..keys(60, 128)
            },
        ),
    ];
    let measure = |set: &[(usize, f32)], bend: Option<f32>, midi: Midi, key: u8| {
        let mut dw = DwSampler::new(RATE, piano.clone(), midi);
        for &(index, value) in set {
            dw.set_parameter(index, value);
        }
        if let Some(v) = bend {
            dw.set_controller(4, v);
        }
        pitch(&play(&mut dw, key, 1.0, 24_000)[2400..])
    };
    let plain = Midi::default();
    close(measure(&[], None, plain, 48), 441.0, 1e-4);
    close(
        measure(&[], None, plain, 55),
        441.0 * 2f64.powf(7.0 / 12.0),
        1e-4,
    );
    // Pitch +12 (trunc(48·0.75 − 24)): key 48 now matches the key-60 zone, and the step adds the 12.
    close(measure(&[(3, 0.75)], None, plain, 48), 300.0, 1e-4);
    close(
        measure(&[(3, 0.75)], None, plain, 47),
        441.0 * 2.0 * 2f64.powf(-1.0 / 12.0),
        1e-4,
    );
    // Fine at 1 is +1 semitone.
    close(
        measure(&[(4, 1.0)], None, plain, 48),
        441.0 * 2f64.powf(1.0 / 12.0),
        1e-4,
    );
    // Bend (2v − 1) × PB range: 2 semitones on a new module, the CSTM's range otherwise.
    close(
        measure(&[], Some(1.0), plain, 48),
        441.0 * 2f64.powf(2.0 / 12.0),
        1e-4,
    );
    let seven = Midi {
        pb_range: 7,
        attack_flag: 0,
    };
    close(
        measure(&[], Some(0.0), seven, 48),
        441.0 * 2f64.powf(-7.0 / 12.0),
        1e-4,
    );
}

#[test]
fn a_random_pick_never_repeats_the_previous_pick_for_that_key() {
    let zones = |levels: &[f32]| {
        levels
            .iter()
            .map(|&v| zone(dc(v, 9600), Zone::default()))
            .collect::<Vec<_>>()
    };
    let mut dw = sampler(zones(&[0.1, 0.2]));
    let pick = |dw: &mut DwSampler, key| {
        let level = play(dw, key, 1.0, 4)[2];
        dw.reset();
        level
    };
    let first = pick(&mut dw, 60);
    for round in 0..20 {
        // Another key's picks do not disturb key 60's.
        pick(&mut dw, 61);
        pick(&mut dw, 61);
        let expected = if round % 2 == 0 { 0.3 - first } else { first };
        assert!((pick(&mut dw, 60) - expected).abs() < 1e-6, "round {round}");
    }
    let mut three = sampler(zones(&[0.1, 0.2, 0.3]));
    let picks: Vec<f32> = (0..60).map(|_| pick(&mut three, 64)).collect();
    assert!(picks.windows(2).all(|w| w[0] != w[1]), "{picks:?}");
    for level in [0.1, 0.2, 0.3] {
        assert!(picks.contains(&level), "{level} never picked: {picks:?}");
    }
}

#[test]
fn loops_run_forward_over_start_to_end_while_loop_is_on() {
    let looped = |mode: i32, (start, end): (u32, u32), meta: Option<(u32, u32)>| {
        let mut sample = (*ramp(1000)).clone();
        sample.meta.loop_frames = meta;
        let zone = Zone {
            loop_mode: mode,
            loop_start: start,
            loop_end: end,
            ..Zone::default()
        };
        sampler(vec![DwZone {
            zone,
            sample: Arc::new(sample).into(),
        }])
    };
    // Root key, same rate: one frame per frame, so the output is the read position / 1000.
    let out = play(&mut looped(2, (200, 400), None), 48, 1.0, 3000);
    assert_eq!(out[399], 0.399);
    assert_eq!(out[400], 0.2);
    assert_eq!(out[2999], (200 + (2999 - 200) % 200) as f32 / 1000.0);
    // Loop (p9) off ignores the zone loop; so does a mode ≤ 1. The voice ends at the sample's end.
    let mut off = looped(2, (200, 400), None);
    off.set_parameter(9, 0.0);
    let out = play(&mut off, 48, 1.0, 1200);
    assert_eq!((out[999], out[1000], out[1199]), (0.999, 0.0, 0.0));
    let out = play(&mut looped(1, (200, 400), None), 48, 1.0, 1200);
    assert_eq!(out[1100], 0.0);
    // Start = end takes the file's smpl loop; none, no loop.
    let out = play(&mut looped(2, (0, 0), Some((100, 300))), 48, 1.0, 1200);
    assert_eq!((out[299], out[300], out[1100]), (0.299, 0.1, 0.1));
    let out = play(&mut looped(2, (5, 5), None), 48, 1.0, 1200);
    assert_eq!(out[1100], 0.0);
    // A user sample: root 48 over all keys, looping over its smpl loop.
    let mut sample = (*ramp(1000)).clone();
    sample.meta.loop_frames = Some((100, 300));
    let mut user = sampler(vec![zone(Arc::new(sample), Zone::user_sample())]);
    assert_eq!(play(&mut user, 48, 1.0, 1200)[1100], 0.1);
}

#[test]
fn reverse_plays_from_the_end_and_never_loops() {
    let looping = Zone {
        loop_mode: 2,
        loop_start: 200,
        loop_end: 400,
        ..Zone::default()
    };
    let mut dw = sampler(vec![zone(ramp(1000), looping)]);
    dw.set_parameter(8, 1.0);
    let out = play(&mut dw, 48, 1.0, 1200);
    assert_eq!((out[0], out[500], out[999]), (0.999, 0.499, 0.0));
    assert_eq!(out[1000..], [0.0; 200]);
}

#[test]
fn zone_gain_applies_only_while_loop_is_on() {
    let half = Zone {
        gain: 0.5,
        ..Zone::default()
    };
    let mut on = sampler(vec![zone(dc(0.8, 9600), half)]);
    assert_eq!(play(&mut on, 60, 1.0, 4)[2], 0.4);
    let mut off = sampler(vec![zone(dc(0.8, 9600), half)]);
    off.set_parameter(9, 0.0);
    assert_eq!(play(&mut off, 60, 1.0, 4)[2], 0.8);
}

/// The amp level at `frame` of a held DC-1 note: the output is level².
fn amp(set: &[(usize, f32)], zone_floats: [f32; 4], midi: Midi, frames: usize) -> Vec<f32> {
    let held = Zone {
        floats: zone_floats,
        ..Zone::default()
    };
    let mut dw = DwSampler::new(RATE, vec![zone(dc(1.0, 480_000), held)], midi);
    for &(index, value) in set {
        dw.set_parameter(index, value);
    }
    play(&mut dw, 60, 1.0, frames)
        .into_iter()
        .map(f32::sqrt)
        .collect()
}

#[test]
fn the_amp_envelope_is_linear_with_full_scale_time_0_001_plus_10_v4() {
    let floats = Zone::default().floats;
    let t = |v: f32| 0.001 + 10.0 * v.powi(4);
    let frames = |seconds: f32| (seconds * RATE) as usize;
    // Attack 0.5: 0.626 s from 0 to 1.
    let attack = amp(&[(1, 0.5)], floats, Midi::default(), frames(1.0));
    close(f64::from(attack[frames(t(0.5) / 2.0)]), 0.5, 1e-3);
    assert_eq!(attack[frames(t(0.5)) + 100], 1.0);
    // Decay 0.5 to Sustain 0.5: from 1 down at full scale per T, so 0.75 a quarter T in.
    let decay = amp(&[(5, 0.5), (6, 0.5)], floats, Midi::default(), frames(1.0));
    assert_eq!(decay[0], 1.0, "Attack 0 is instant with the MIDI flag 0");
    close(f64::from(decay[frames(t(0.5) / 4.0)]), 0.75, 1e-3);
    close(f64::from(decay[frames(0.9)]), 0.5, 1e-6);
    // The zone's 2nd float ≤ 0: no Decay ramp, the level jumps to Sustain.
    let jump = amp(
        &[(5, 0.5), (6, 0.5)],
        [0.0, 0.0, 1.0, 0.1],
        Midi::default(),
        16,
    );
    close(f64::from(jump[1]), 0.5, 1e-6);
    // Attack at v = 0 takes 1 ms once the MIDI flag is set (any CSTM sets it).
    let floored = amp(
        &[],
        floats,
        Midi {
            pb_range: 4,
            attack_flag: 1,
        },
        100,
    );
    close(f64::from(floored[23]), 0.5, 0.05);
    assert_eq!(floored[60], 1.0);
}

#[test]
fn release_takes_its_level_times_t() {
    let release = |sustain: f32| {
        let mut dw = sampler(vec![zone(dc(1.0, 480_000), Zone::default())]);
        for (index, value) in [(2, 0.5), (5, 0.0), (6, sustain)] {
            dw.set_parameter(index, value);
        }
        play(&mut dw, 60, 1.0, 4800);
        dw.note_off(60);
        render(&mut dw, 48_000)
            .0
            .into_iter()
            .map(f32::sqrt)
            .collect::<Vec<_>>()
    };
    let t = 0.001 + 10.0 * 0.5f32.powi(4);
    let full = release(1.0);
    close(f64::from(full[(t / 2.0 * RATE) as usize]), 0.5, 1e-3);
    let half = release(0.5);
    close(f64::from(half[(t / 4.0 * RATE) as usize]), 0.25, 2e-3);
    assert_eq!(half[(t / 2.0 * RATE) as usize + 100], 0.0);
}

/// A looping DC zone (so high keys' fast reads never run out).
fn looping_dc(value: f32, zone: Zone) -> DwZone {
    let looping = Zone {
        loop_mode: 2,
        loop_start: 0,
        loop_end: 9600,
        ..zone
    };
    DwZone {
        zone: looping,
        sample: dc(value, 9600).into(),
    }
}

#[test]
fn voices_stop_at_the_limit_with_no_stealing() {
    // Each key has its own level, so a stolen voice would change the sum. The keys go round until every voice sounds.
    let level = |key: u8| f32::from(key + 1) / 16_384.0;
    let zones = (0..128)
        .map(|key| looping_dc(level(key), keys(key, key)))
        .collect();
    let mut dw = sampler(zones);
    let notes = (0..VOICES).map(|n| (n % 128) as u8);
    for key in notes.clone() {
        dw.note_on(key, 1.0, 0.5);
    }
    let full = render(&mut dw, 4).0[2];
    let sum = notes.clone().map(|key| f64::from(level(key))).sum();
    close(f64::from(full), sum, 1e-5);
    dw.note_on(60, 1.0, 0.5);
    assert_eq!(
        render(&mut dw, 4).0[2],
        full,
        "a note past the voices is dropped"
    );
    // Key 0's note-off frees its voices: the next note plays.
    dw.note_off(0);
    render(&mut dw, 4800);
    dw.note_on(60, 1.0, 0.5);
    let again = render(&mut dw, 4).0[2];
    let zeros = notes.filter(|&key| key == 0).count() as f32;
    close(
        f64::from(again),
        f64::from(full - zeros * level(0) + level(60)),
        1e-5,
    );
}

fn piano() -> DwSampler {
    sampler(vec![zone(sine(441.0, 44_100, 4.0), Zone::default())])
}

#[test]
fn mono_is_one_voice_with_last_note_priority() {
    let mut dw = piano();
    dw.set_parameter(11, 1.0);
    let first = play(&mut dw, 48, 1.0, 9600);
    close(pitch(&first[480..]), 441.0, 1e-4);
    let both = play(&mut dw, 55, 1.0, 9600);
    close(pitch(&both[480..]), 441.0 * 2f64.powf(7.0 / 12.0), 1e-4);
    assert!(both.iter().all(|s| s.abs() <= 1.0), "two voices sound");
    dw.note_off(55);
    let back = render(&mut dw, 9600).0;
    close(pitch(&back[480..]), 441.0, 1e-4);
    dw.note_off(48);
    let released = render(&mut dw, 9600).0;
    assert_eq!(released[4800..], [0.0; 4800]);
}

#[test]
fn slide_glides_from_the_last_note() {
    // Slide 1: t = (1/2)³ = 0.125 s.
    let glide = |legato: f32| {
        let mut dw = piano();
        dw.set_parameter(7, 1.0);
        dw.set_parameter(10, legato);
        play(&mut dw, 36, 1.0, 480);
        dw.note_off(36);
        render(&mut dw, 4800);
        play(&mut dw, 48, 1.0, 48_000)
    };
    // Legato off: every note glides from the last (an octave below), here with no key held.
    let off = glide(0.0);
    assert!(pitch(&off[..1200]) < 300.0, "{}", pitch(&off[..1200]));
    close(pitch(&off[43_200..]), 441.0, 1e-3);
    // Legato on: only while another key is held.
    let on = glide(1.0);
    close(pitch(&on[..1200]), 441.0, 1e-3);
}

/// The square LFO on Level at amount 1 swings the gain between 0 and 2: the period between rising crossings of 1.
fn level_lfo_period(set: &[(usize, f32)], playing: bool) -> f64 {
    let held = Zone {
        loop_mode: 2,
        loop_start: 0,
        loop_end: 48_000,
        ..Zone::default()
    };
    let mut dw = sampler(vec![zone(dc(1.0, 48_000), held)]);
    for &(index, value) in [(27, 2.0 / 3.0), (31, 1.0), (32, 2.0 / 3.0)]
        .iter()
        .chain(set)
    {
        dw.set_parameter(index, value);
    }
    dw.note_on(60, 1.0, 0.5);
    let frames = 5 * RATE as usize;
    let mut out = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    let beats_per_frame = 120.0 / 60.0 / f64::from(RATE);
    for (i, (l, r)) in out.chunks_mut(333).zip(right.chunks_mut(333)).enumerate() {
        // The song position holds still while the transport is stopped, as the engine sends it.
        let beat = if playing {
            i as f64 * 333.0 * beats_per_frame
        } else {
            1.3
        };
        dw.process(l, r, context(beat, playing));
    }
    let rises: Vec<usize> = (1..frames)
        .filter(|&n| out[n - 1] < 1.0 && out[n] >= 1.0)
        .collect();
    assert!(rises.len() > 3, "{rises:?}");
    (rises[rises.len() - 1] - rises[0]) as f64 / (rises.len() - 1) as f64 / f64::from(RATE)
}

#[test]
fn lfo_hertz_and_tmp_sync_rates() {
    close(
        level_lfo_period(&[(28, 0.75)], false),
        1.0 / f64::from(lfo_rate_hz(0.75)),
        0.01,
    );
    close(
        level_lfo_period(&[(28, 0.9)], false),
        1.0 / f64::from(lfo_rate_hz(0.9)),
        0.01,
    );
    // Tmp Sync 1/4 (int(9·v) = 1) at 120 BPM: a quarter beat, 0.125 s, locked to the song while it plays.
    let sync = [(29, 1.0), (30, 1.5 / 9.0)];
    close(level_lfo_period(&sync, true), 0.125, 0.01);
    close(level_lfo_period(&sync, false), 0.125, 0.01);
}

#[test]
fn the_filter_types_shape_a_5_khz_tone() {
    let rms = |filter: f32, cutoff: f32| {
        let mut dw = sampler(vec![zone(sine(5000.0, 48_000, 1.0), Zone::default())]);
        dw.set_parameter(16, filter);
        dw.set_parameter(12, cutoff);
        let out = play(&mut dw, 48, 1.0, 24_000);
        (out[4800..].iter().map(|s| s * s).sum::<f32>() / 19_200.0).sqrt()
    };
    let dry = rms(0.0, 0.0);
    close(f64::from(dry), 0.5f64.sqrt(), 1e-3);
    // Cutoff v → 2^(4 + 10.4v) Hz: 0.4775 is about 500 Hz, 1 is 21.6 kHz.
    assert!(
        rms(1.0 / 3.0, 0.4775) < 0.001 * dry,
        "a 4-pole lowpass at 500 Hz"
    );
    assert!(rms(1.0 / 3.0, 1.0) > 0.9 * dry, "lowpass at 21.6 kHz");
    assert!(rms(1.0, 0.4775) > 0.9 * dry, "highpass at 500 Hz");
    assert!(rms(1.0, 1.0) < 0.2 * dry);
    // Bandpass: constant skirt gain, Q 0.5 at Res 0, so a tone at the cutoff passes at 0.5.
    let at_5k = (5000f32.log2() - 4.0) / 10.4;
    close(f64::from(rms(2.0 / 3.0, at_5k)), f64::from(0.5 * dry), 0.02);
    assert!(rms(2.0 / 3.0, 0.4775) < 0.15 * dry);
}

#[test]
fn the_frequency_envelope_reaches_four_octaves() {
    let measure = |amount: f32| {
        let mut dw = sampler(vec![zone(sine(200.0, 48_000, 2.0), Zone::default())]);
        dw.set_parameter(26, amount);
        pitch(&play(&mut dw, 48, 1.0, 9600)[480..])
    };
    // Attack 0, Sustain 1: e sits at 1, ratio 2^(4·(2·Amt − 1)³).
    close(measure(1.0), 3200.0, 1e-3);
    close(measure(0.5), 200.0, 1e-4);
    close(measure(0.75), 200.0 * 2f64.powf(0.5), 1e-3);
}

#[test]
fn note_pan_follows_the_shared_law() {
    let pan = |pan: f32| {
        let mut dw = sampler(vec![zone(dc(0.5, 9600), Zone::default())]);
        dw.note_on(60, 1.0, pan);
        let (l, r) = render(&mut dw, 4);
        (l[2], r[2])
    };
    assert_eq!(pan(0.0), (0.5, 0.0));
    assert_eq!(pan(1.0), (0.0, 0.5));
    assert_eq!(pan(0.75), (0.25, 0.5));
}

#[test]
fn enable_off_cuts_every_voice() {
    let mut dw = sampler(vec![zone(dc(0.5, 96_000), Zone::default())]);
    dw.note_on(60, 1.0, 0.5);
    render(&mut dw, 64);
    dw.set_parameter(0, 0.0);
    dw.set_parameter(0, 1.0);
    assert_eq!(render(&mut dw, 64).0, [0.0; 64]);
}

#[test]
fn block_size_does_not_change_the_output() {
    let build = || {
        let looping = Zone {
            loop_mode: 2,
            loop_start: 1000,
            loop_end: 30_000,
            ..Zone::default()
        };
        let mut dw = sampler(vec![zone(sine(300.0, 44_100, 1.0), looping)]);
        for (index, value) in [
            (7, 0.6),
            (16, 1.0 / 3.0),
            (12, 0.6),
            (13, 0.7),
            (17, 0.3),
            (21, 0.8),
            (26, 0.6),
            (28, 0.8),
            (31, 0.9),
            (33, 0.2),
        ] {
            dw.set_parameter(index, value);
        }
        dw.note_on(48, 0.8, 0.3);
        dw.note_on(55, 0.6, 0.7);
        dw
    };
    let mut whole = (vec![0.0; 6000], vec![0.0; 6000]);
    build().process(&mut whole.0, &mut whole.1, context(0.0, false));
    let mut parts = (vec![0.0; 6000], vec![0.0; 6000]);
    let mut dw = build();
    let mut start = 0;
    for size in [1, 7, 333, 1023, 4636] {
        let end = start + size;
        dw.process(
            &mut parts.0[start..end],
            &mut parts.1[start..end],
            context(0.0, false),
        );
        start = end;
    }
    assert!(whole.0.iter().any(|s| s.abs() > 0.01));
    assert_eq!(whole, parts);
}

#[test]
fn pitch_steps_play_and_match_on_the_fused_law() {
    // s = trunc(fma_f32(v, 48, −24)), so v = f32(25/48) is +0 and v = f32(16/48) is −7, in the step and
    // in zone matching. The key-49 zone has its own tone.
    let zones = vec![
        zone(sine(441.0, 44_100, 2.0), keys(0, 48)),
        zone(
            sine(300.0, 44_100, 2.0),
            Zone {
                root: 49,
                ..keys(49, 128)
            },
        ),
    ];
    let measure = |k: f32, key: u8| {
        let mut dw = sampler(zones.clone());
        dw.set_parameter(3, k / 48.0);
        pitch(&play(&mut dw, key, 1.0, 9600)[480..])
    };
    // +0: key 48 stays in the key-48 zone at its root.
    close(measure(25.0, 48), 441.0, 1e-4);
    // +2 at k = 26: key 47 + 2 answers the key-49 zone, played at its root.
    close(measure(26.0, 47), 300.0, 1e-4);
    // −7 (not −8) at k = 16: key 56 − 7 answers the key-49 zone, played at its root.
    close(measure(16.0, 56), 300.0, 1e-4);
}

#[test]
fn reverse_loop_legato_and_mono_are_on_at_any_nonzero_value() {
    // p8–p11 are on at v ≠ 0; Enable is on at v ≥ 0.5.
    for v in [0.001, 0.5] {
        let mut reverse = sampler(vec![zone(ramp(1000), Zone::default())]);
        reverse.set_parameter(8, v);
        assert_eq!(play(&mut reverse, 48, 1.0, 4)[0], 0.999, "Reverse at {v}");
        let half = Zone {
            gain: 0.5,
            ..Zone::default()
        };
        let mut looping = sampler(vec![zone(dc(0.8, 960), half)]);
        looping.set_parameter(9, v);
        assert_eq!(play(&mut looping, 60, 1.0, 4)[2], 0.4, "Loop at {v}");
        let mut mono = piano();
        mono.set_parameter(11, v);
        play(&mut mono, 48, 1.0, 960);
        let both = play(&mut mono, 55, 1.0, 9600);
        assert!(both.iter().all(|s| s.abs() <= 1.0), "Mono at {v}");
        // Legato on: a note with no other key held does not glide.
        let mut legato = piano();
        legato.set_parameter(7, 1.0);
        legato.set_parameter(10, v);
        play(&mut legato, 36, 1.0, 480);
        legato.note_off(36);
        render(&mut legato, 4800);
        close(pitch(&play(&mut legato, 48, 1.0, 1200)), 441.0, 1e-3);
    }
    let mut off = sampler(vec![zone(dc(0.5, 960), Zone::default())]);
    off.set_parameter(0, 0.49);
    assert_eq!(
        play(&mut off, 60, 1.0, 4),
        [0.0; 4],
        "Enable below 0.5 is off"
    );
    off.set_parameter(0, 0.5);
    assert_eq!(play(&mut off, 60, 1.0, 4)[2], 0.5);
}

#[test]
fn reading_interpolates_linearly_between_frames() {
    // At half the device rate the root key reads half a frame per frame.
    let ramp = sample(24_000, (0..1000).map(|n| n as f32 / 1000.0).collect());
    let mut dw = sampler(vec![zone(ramp, Zone::default())]);
    let out = play(&mut dw, 48, 1.0, 8);
    close(f64::from(out[1]), 0.0005, 1e-4);
    close(f64::from(out[3]), 0.0015, 1e-4);
    assert_eq!(out[2], 0.001);
}

#[test]
fn the_loop_end_is_clipped_to_the_sample() {
    let past = Zone {
        loop_mode: 2,
        loop_start: 200,
        loop_end: 5000,
        ..Zone::default()
    };
    let out = play(&mut sampler(vec![zone(ramp(1000), past)]), 48, 1.0, 1600);
    assert_eq!(out[999], 0.999);
    assert_eq!(out[1000], 0.2);
    assert_eq!(out[1500], 0.7);
}

#[test]
fn a_zone_gain_is_held_to_16() {
    let loud = Zone {
        gain: 100.0,
        ..Zone::default()
    };
    assert_eq!(
        play(&mut sampler(vec![zone(dc(0.01, 960), loud)]), 60, 1.0, 4)[2],
        0.16
    );
}

#[test]
fn notes_are_ignored_while_enable_is_off() {
    let mut dw = sampler(vec![zone(dc(0.5, 9600), Zone::default())]);
    dw.set_parameter(0, 0.0);
    dw.note_on(60, 1.0, 0.5);
    dw.set_parameter(0, 1.0);
    assert_eq!(render(&mut dw, 64).0, [0.0; 64]);
}

#[test]
fn a_mono_retrigger_kills_the_old_voice_in_1_ms() {
    let zones = vec![
        looping_dc(0.25, keys(0, 59)),
        looping_dc(0.5, keys(60, 128)),
    ];
    let mut dw = sampler(zones);
    dw.set_parameter(11, 1.0);
    // Release 1: 10 s, so without the kill the old voice would ring on.
    dw.set_parameter(2, 1.0);
    play(&mut dw, 48, 1.0, 100);
    dw.note_off(48);
    render(&mut dw, 10);
    let out = play(&mut dw, 72, 1.0, 100);
    // The old voice falls by 1/48 per sample from about 1: half way at 24 samples, gone by 48.
    close(f64::from(out[24]), 0.5 + 0.25 * 0.25, 0.01);
    assert_eq!(out[50..], [0.5; 50]);
}

#[test]
fn mono_returns_to_the_newest_held_key() {
    let semitones = |st: f64| 441.0 * 2f64.powf(st / 12.0);
    let held = |release: &[u8]| {
        let mut dw = piano();
        dw.set_parameter(11, 1.0);
        for key in [48, 52, 55] {
            play(&mut dw, key, 1.0, 960);
        }
        for &key in release {
            dw.note_off(key);
        }
        pitch(&render(&mut dw, 4800).0[480..])
    };
    close(held(&[]), semitones(7.0), 1e-4);
    // Releasing the sounding key goes back to the newest key still held, not the oldest.
    close(held(&[55]), semitones(4.0), 1e-4);
    close(held(&[55, 52]), 441.0, 1e-4);
    // Releasing a key that is not sounding changes nothing.
    close(held(&[52]), semitones(7.0), 1e-4);
    close(held(&[52, 55]), 441.0, 1e-4);
}

#[test]
fn a_mono_hand_over_glides_from_the_sounding_key() {
    let mut dw = piano();
    dw.set_parameter(11, 1.0);
    // Slide 0.5: t = (1/4)³ s, about 16 ms.
    dw.set_parameter(7, 0.5);
    play(&mut dw, 48, 1.0, 4800);
    let up = play(&mut dw, 60, 1.0, 9600);
    let early = pitch(&up[..480]);
    assert!(early > 441.0 && early < 800.0, "{early}");
    close(pitch(&up[4800..]), 882.0, 1e-3);
    dw.note_off(60);
    let down = render(&mut dw, 9600).0;
    let early = pitch(&down[..480]);
    assert!(early > 480.0 && early < 882.0, "{early}");
    close(pitch(&down[4800..]), 441.0, 1e-3);
}

/// A held looping DC 0.5 note with the LFO set by `set`, after `frames`; the left and right channels.
fn lfo_note(set: &[(usize, f32)], frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut dw = sampler(vec![looping_dc(0.5, Zone::default())]);
    for &(index, value) in set {
        dw.set_parameter(index, value);
    }
    dw.note_on(48, 1.0, 0.5);
    render(&mut dw, frames)
}

// LFO params: 27 shape (Sine, Saw, Square, Random), 28 rate, 29 mode (Hertz, One Shot, Tmp Sync), 31 amount,
// 32 destination (Filter, Frequency, Level, Pan). Rate 0 is 0.03 Hz: the phase barely moves for the first seconds.
const SQUARE: (usize, f32) = (27, 2.0 / 3.0);

#[test]
fn the_level_destination_scales_by_1_plus_l() {
    // Square at φ = 0 is −1; amount 0.75 is u = 0.5, depth u|u| = 0.25: l = −0.25, gain 0.75.
    let (left, _) = lfo_note(&[SQUARE, (31, 0.75), (32, 2.0 / 3.0)], 4800);
    close(f64::from(left[4000]), 0.5 * 0.75, 1e-4);
    // Amount 1, l = −1: the gain heads to 0 by 0.01 of the gap per sample.
    let (left, _) = lfo_note(&[SQUARE, (31, 1.0), (32, 2.0 / 3.0)], 200);
    close(f64::from(left[0]), 0.5 * 0.99, 1e-5);
    close(f64::from(left[99]), 0.5 * 0.99f64.powi(100), 1e-3);
}

#[test]
fn the_pan_destination_turns_one_side_down() {
    // l = −0.25: L = min(1, 1 + l) = 0.75, R = min(1, 1 − l) = 1.
    let (left, right) = lfo_note(&[SQUARE, (31, 0.75), (32, 1.0)], 4800);
    close(f64::from(left[4000]), 0.5 * 0.75, 1e-4);
    close(f64::from(right[4000]), 0.5, 1e-6);
    // l = +0.25 (amount 0.25): L = min(1, 1.25) = 1, R = 0.75.
    let (left, right) = lfo_note(&[SQUARE, (31, 0.25), (32, 1.0)], 4800);
    close(f64::from(left[4000]), 0.5, 1e-6);
    close(f64::from(right[4000]), 0.5 * 0.75, 1e-4);
}

#[test]
fn the_frequency_destination_bends_by_l_times_its_magnitude() {
    // One Shot saw at 30 Hz: after 1/30 s φ holds at 1, saw = −1; amount 0.75 gives l = −0.25, −1/16 octave.
    let mut dw = piano();
    for (index, value) in [
        (27, 1.0 / 3.0),
        (28, 1.0),
        (29, 0.5),
        (31, 0.75),
        (32, 1.0 / 3.0),
    ] {
        dw.set_parameter(index, value);
    }
    let out = play(&mut dw, 48, 1.0, 48_000);
    close(pitch(&out[4800..]), 441.0 * 2f64.powf(-1.0 / 16.0), 1e-4);
}

#[test]
fn the_filter_destination_moves_the_cutoff_by_l() {
    // Lowpass at 0.9 (about 10 kHz) passes 5 kHz; a square at −1 on Filter pulls the cutoff to 0: 16 Hz.
    let rms = |set: &[(usize, f32)]| {
        let mut dw = sampler(vec![zone(sine(5000.0, 48_000, 1.0), Zone::default())]);
        for &(index, value) in [(16, 1.0 / 3.0), (12, 0.9)].iter().chain(set) {
            dw.set_parameter(index, value);
        }
        let out = play(&mut dw, 48, 1.0, 9600);
        (out[4800..].iter().map(|s| s * s).sum::<f32>() / 4800.0).sqrt()
    };
    let open = rms(&[]);
    assert!(open > 0.5, "{open}");
    assert!(rms(&[SQUARE, (31, 1.0), (32, 0.0)]) < 0.001 * open);
}

#[test]
fn the_frequency_envelope_cubes_e() {
    // Attack 0, Decay instant to Sustain 0.5: e = 0.5, ratio 2^(4·1·0.125) = √2 at amount 1.
    let mut dw = sampler(vec![zone(sine(200.0, 48_000, 4.0), Zone::default())]);
    for (index, value) in [(23, 0.0), (24, 0.5), (26, 1.0)] {
        dw.set_parameter(index, value);
    }
    close(
        pitch(&play(&mut dw, 48, 1.0, 9600)[480..]),
        200.0 * 2f64.sqrt(),
        1e-3,
    );
}

/// The RMS of a quiet 1 kHz tone through filter type `filter` with its cutoff at 1 kHz and resonance `res`.
fn at_cutoff(filter: f32, res: f32) -> f32 {
    let quiet = sample(
        48_000,
        sine(1000.0, 48_000, 1.0)
            .left
            .iter()
            .map(|s| s * 0.05)
            .collect(),
    );
    let mut dw = sampler(vec![zone(quiet, Zone::default())]);
    dw.set_parameter(16, filter);
    dw.set_parameter(12, (1000f32.log2() - 4.0) / 10.4);
    dw.set_parameter(13, res);
    let out = play(&mut dw, 48, 1.0, 24_000);
    (out[12_000..].iter().map(|s| s * s).sum::<f32>() / 12_000.0).sqrt()
}

#[test]
fn ladder_feedback_is_4_res() {
    // A 4-pole ladder at its cutoff: H = −1/4 open loop, so k = 4·Res gives |H| = 0.25/(1 − Res): ×2 at 0.5, ×4 at 0.75.
    let base = at_cutoff(1.0 / 3.0, 0.0);
    close(f64::from(base), 0.05 * 0.25 / 2f64.sqrt(), 0.02);
    close(f64::from(at_cutoff(1.0 / 3.0, 0.5) / base), 2.0, 0.03);
    close(f64::from(at_cutoff(1.0 / 3.0, 0.75) / base), 4.0, 0.03);
}

#[test]
fn bandpass_q_is_16_res_cubed_plus_half() {
    // Constant skirt gain: the peak gain is Q. Res 0.5: Q = 2.5.
    let dry = 0.05 / 2f32.sqrt();
    close(f64::from(at_cutoff(2.0 / 3.0, 0.5) / dry), 2.5, 0.02);
    close(f64::from(at_cutoff(2.0 / 3.0, 0.0) / dry), 0.5, 0.02);
    // The highpass output x − k·band − low has the same gain Q at the cutoff.
    close(f64::from(at_cutoff(1.0, 0.5) / dry), 2.5, 0.02);
    close(f64::from(at_cutoff(1.0, 0.0) / dry), 0.5, 0.02);
}

#[test]
fn the_filter_type_truncates() {
    // Filter type is trunc(3v). Just below Lowpass's step it is still Off; at f32(1/3) it is Lowpass.
    let rms = |v: f32| {
        let mut dw = sampler(vec![zone(sine(5000.0, 48_000, 1.0), Zone::default())]);
        dw.set_parameter(16, v);
        dw.set_parameter(12, 0.4775);
        let out = play(&mut dw, 48, 1.0, 9600);
        (out[4800..].iter().map(|s| s * s).sum::<f32>() / 4800.0).sqrt()
    };
    assert!(rms(0.333) > 0.7, "0.333 is Off");
    assert!(rms(1.0 / 3.0) < 0.01, "f32(1/3) is Lowpass");
}

#[test]
fn loops_wrap_by_their_overshoot_and_interpolate_across_the_seam() {
    let looping = Zone {
        loop_mode: 2,
        loop_start: 200,
        loop_end: 400,
        ..Zone::default()
    };
    let ramp_at = |rate: u32| sample(rate, (0..1000).map(|n| n as f32 / 1000.0).collect());
    // 1.5 frames a frame: 399 is followed by 400.5, which wraps to 200.5, not 200.
    let out = play(
        &mut sampler(vec![zone(ramp_at(72_000), looping)]),
        48,
        1.0,
        300,
    );
    assert_eq!(out[266], 0.399);
    close(f64::from(out[267]), 0.2005, 1e-4);
    // Half a frame a frame: 399.5 reads between 399 and the loop start.
    let out = play(
        &mut sampler(vec![zone(ramp_at(24_000), looping)]),
        48,
        1.0,
        900,
    );
    close(f64::from(out[799]), (0.399 + 0.2) / 2.0, 1e-4);
    // Reverse ignores the loop, between frames too: 399.5 reads 399 and 400.
    let mut reverse = sampler(vec![zone(ramp_at(24_000), looping)]);
    reverse.set_parameter(8, 1.0);
    let out = play(&mut reverse, 48, 1.0, 1300);
    close(f64::from(out[1199]), 0.3995, 1e-4);
}

#[test]
fn the_pb_range_setting_applies_live() {
    // The panel's PB Range (setting #11800, k/12) reaches the sampler without a rebuild.
    let mut dw = piano();
    dw.set_controller(4, 1.0);
    dw.set_setting(11_800, 7.0 / 12.0);
    close(
        pitch(&play(&mut dw, 48, 1.0, 9600)[480..]),
        441.0 * 2f64.powf(7.0 / 12.0),
        1e-4,
    );
    // Other keys are not the DW's.
    dw.set_setting(3100, 1.0);
    close(
        pitch(&play(&mut dw, 48, 1.0, 9600)[480..]),
        441.0 * 2f64.powf(7.0 / 12.0),
        1e-4,
    );
}

/// Slides add to every voice's pitch, velocity and note pan; a voice launched later
/// starts without them.
#[test]
fn slides_shift_the_pitch_velocity_and_pan_of_every_voice() {
    let piano = || vec![zone(sine(441.0, 44_100, 2.0), keys(0, 127))];
    let mut dw = sampler(piano());
    dw.note_on(48, 1.0, 0.5);
    render(&mut dw, 2400);
    dw.set_slide(12.0, 0.0, 0.0);
    close(pitch(&render(&mut dw, 9600).0), 882.0, 1e-4);
    // The slid voice is silenced (velocity − 1), and a second voice on the same key plays unshifted.
    dw.set_slide(12.0, 0.0, -1.0);
    dw.note_on(48, 1.0, 0.5);
    render(&mut dw, 2400);
    close(pitch(&render(&mut dw, 9600).0), 441.0, 1e-4);

    // A DC zone makes the gains exact.
    let flat = |slide: [f32; 3]| {
        let mut dw = sampler(vec![zone(dc(0.5, 96_000), keys(0, 127))]);
        dw.note_on(48, 1.0, 0.5);
        render(&mut dw, 4800);
        dw.set_slide(slide[0], slide[1], slide[2]);
        let (left, right) = render(&mut dw, 480);
        (f64::from(left[479]), f64::from(right[479]))
    };
    let (left, right) = flat([0.0; 3]);
    assert!(left > 0.01, "{left}");
    close(right, left, 1e-6);
    let (quieter, _) = flat([0.0, 0.0, -0.5]);
    close(quieter, 0.5 * left, 1e-6);
    // p = clamp(0.5 + 0.5, 0, 1) = 1: L = min(1, 2 − 2p) = 0, R = min(1, 2p) = 1.
    let (hard_left, hard_right) = flat([0.0, 0.5, 0.0]);
    assert_eq!(hard_left, 0.0);
    close(hard_right, right, 1e-6);
}

#[test]
fn an_sfz_region_plays_at_its_key_center_tuned_and_from_its_offset() {
    use honeydew_audio::sfz;
    let text = "<region> sample=a.wav lokey=60 hikey=72 pitch_keycenter=69 transpose=1 tune=-50 offset=4800 end=14399
        <region> sample=b.wav trigger=release <region> sample=*sine";
    let regions = sfz::parse(text, &|_| None).regions;
    let zones: Vec<Zone> = regions.iter().filter_map(Zone::of_sfz).collect();
    // The note-off region and the built-in sample are none of DW's.
    assert_eq!(zones.len(), 1);
    // 4800 silent frames, then 441 Hz: the offset skips the silence; transpose +1 and tune −50 are +50 cents at the
    // key center; `end` (its last frame) stops the voice 9600 frames on.
    let tone = sine(441.0, 48_000, 1.0);
    let silent_first = [vec![0.0; 4800], tone.left[..43_200].to_vec()].concat();
    let mut dw = sampler(vec![zone(sample(48_000, silent_first), zones[0])]);
    let out = play(&mut dw, 69, 1.0, 12_000);
    assert!(
        out[..16].iter().any(|x| x.abs() > 0.01),
        "starts at the offset"
    );
    close(pitch(&out[..9000]), 441.0 * 2f64.powf(50.0 / 1200.0), 1e-4);
    assert!(out[9700..].iter().all(|x| *x == 0.0), "ends at `end`");
    // `pitch_keytrack` is cents per key from the key center: 0 holds the pitch on every key, 50 is half the distance.
    for (track, cents) in [(0.0, 0.0), (50.0, 150.0)] {
        let text = format!(
            "<region> sample=c.wav lokey=60 hikey=72 pitch_keycenter=69 pitch_keytrack={track}"
        );
        let held = Zone::of_sfz(&sfz::parse(&text, &|_| None).regions[0]).unwrap();
        let mut dw = sampler(vec![zone(sine(441.0, 48_000, 1.0), held)]);
        close(
            pitch(&play(&mut dw, 72, 1.0, 9600)),
            441.0 * 2f64.powf(cents / 1200.0),
            1e-4,
        );
    }
}

/// A one-shot at its recorded pitch with IMG explicitly enabled.
fn img_sampler(data: Arc<SampleData>) -> DwSampler {
    let mut dw = sampler(vec![zone(
        data,
        Zone {
            root: 60,
            ..Zone::default()
        },
    )]);
    dw.set_parameter(IMG_ENABLE, 1.0);
    dw
}

#[test]
fn img_playback_wraps_with_the_audible_region_and_tracks_speed() {
    // The final quarter of a second contains 125 ms of tone followed by 125 ms of silence.
    let mut data = sine(440.0, 48_000, 1.0).left.to_vec();
    data[42_000..].fill(0.0);
    let mut dw = img_sampler(sample(48_000, data));
    dw.set_parameter(IMG_TIME, 1.0);
    dw.set_parameter(IMG_SHORT_LOOP, 1.0);
    dw.note_on(72, 1.0, 0.5);
    let cursor = |dw: &DwSampler| ImgPlayback::read(dw.analysis()).unwrap();
    for _ in 0..2 {
        let tone = render(&mut dw, 6000).0;
        assert_eq!(cursor(&dw).short_loop, Some((0.75, 1.0)));
        assert_eq!(cursor(&dw).position, 0.875);
        assert!(tone[2000..4000].iter().any(|v| v.abs() > 0.01));
        let silence = render(&mut dw, 6000).0;
        assert_eq!(cursor(&dw).position, 0.75);
        assert!(silence[2000..4000].iter().all(|v| v.abs() < 0.001));
    }
    dw.set_parameter(IMG_COARSE, 0.625); // 2x
    render(&mut dw, 3000);
    assert_eq!(cursor(&dw).position, 0.875);
    dw.set_parameter(IMG_SPEED, 0.0);
    render(&mut dw, 3000);
    assert_eq!(cursor(&dw).position, 0.875);
    dw.reset();
    assert!(ImgPlayback::read(dw.analysis()).is_none());
}

#[test]
fn img_loop_length_controls_the_audible_wrap_in_both_directions() {
    // The last 125 ms is half tone, half silence. The shorter loop should always wrap there.
    let mut wave = sine(750.0, 48_000, 1.0).left.to_vec();
    wave[45_000..].fill(0.0);
    let data = sample(48_000, wave);
    for reverse in [false, true] {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(8, f32::from(reverse));
        dw.set_parameter(IMG_TIME, if reverse { 0.0 } else { 1.0 });
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        dw.set_parameter(IMG_LOOP_LENGTH, 0.375);
        dw.note_on(72, 1.0, 0.5);
        for (coarse, half) in [(0.5, 3000), (0.625, 1500)] {
            dw.set_parameter(IMG_COARSE, coarse);
            for (first, phase) in [(true, 3000.0), (false, 0.0)] {
                let out = render(&mut dw, half).0;
                let audible = out[half * 3 / 5..half * 4 / 5]
                    .iter()
                    .any(|v| v.abs() > 0.01);
                assert_eq!(
                    audible,
                    first != reverse,
                    "reverse={reverse}, coarse={coarse}"
                );
                let cursor = ImgPlayback::read(dw.analysis()).unwrap();
                assert_eq!(cursor.short_loop, Some((0.875, 1.0)));
                let frame = if reverse {
                    47_999.0 - phase
                } else {
                    42_000.0 + phase
                };
                assert!((cursor.position * RATE - frame).abs() < 0.1, "{cursor:?}");
            }
        }

        // Change the held note's window, then ask for more than the whole playable zone.
        for (length, start) in [(0.625, 0.5), (1.0, 0.0)] {
            dw.set_parameter(IMG_LOOP_LENGTH, length);
            render(&mut dw, 512);
            let cursor = ImgPlayback::read(dw.analysis()).unwrap();
            assert_eq!(cursor.short_loop, Some((start, 1.0)));
            assert!((start..1.0).contains(&cursor.position));
        }
    }
}

#[test]
fn img_smooth_moves_the_short_loop_without_restarting_its_phase() {
    let mut wave = sine(750.0, 48_000, 1.0).left.to_vec();
    wave[24_000..].fill(0.0);
    let data = sample(48_000, wave);
    for reverse in [false, true] {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(8, f32::from(reverse));
        dw.set_parameter(IMG_TIME, 0.125);
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        dw.set_parameter(IMG_LOOP_LENGTH, 0.375);
        play(&mut dw, 60, 1.0, 1500);
        let state = |dw: &DwSampler| {
            let cursor = ImgPlayback::read(dw.analysis()).unwrap();
            let (start, end) = cursor.short_loop.unwrap();
            assert!(((end - start) * RATE - 6000.0).abs() < 0.1);
            // Report the anchor and playback phase in the direction of playback.
            if reverse {
                (1.0 - end, (end - cursor.position) * RATE - 1.0)
            } else {
                (start, (cursor.position - start) * RATE)
            }
        };
        dw.set_parameter(IMG_SPEED, 0.0);
        let frozen = state(&dw);
        render(&mut dw, 1024);
        assert_eq!(state(&dw), frozen);
        assert!((frozen.1 - 1500.0).abs() < 0.1);

        // Even at zero Speed the window can travel across the sample to a new spectrum.
        dw.set_parameter(IMG_SMOOTH, 0.4);
        dw.set_parameter(IMG_TIME, 0.625);
        let early = render(&mut dw, 512).0;
        let (anchor, phase) = state(&dw);
        assert!(frozen.0 < anchor && anchor < 0.625);
        assert!((phase - frozen.1).abs() < 0.1);
        let late = render(&mut dw, 16_384).0;
        let (moved, phase) = state(&dw);
        assert!((0.60..=0.626).contains(&moved), "anchor={moved}");
        assert!((phase - frozen.1).abs() < 0.1);
        assert_eq!(early.iter().any(|s| s.abs() > 0.1), !reverse);
        assert_eq!(late[16_000..].iter().any(|s| s.abs() > 0.1), reverse);

        // Above midpoint, small edits still glide while playback advances. A large jump snaps.
        dw.set_parameter(IMG_SPEED, 0.5);
        dw.set_parameter(IMG_SMOOTH, 0.6);
        dw.set_parameter(IMG_TIME, 0.5625);
        render(&mut dw, 512);
        let (anchor, phase) = state(&dw);
        assert!(0.5625 < anchor && anchor < moved);
        assert!((phase - 2012.0).abs() < 0.1);
        dw.set_parameter(IMG_TIME, 0.125);
        render(&mut dw, 512);
        assert!((state(&dw).0 - 0.125).abs() <= 1.1 / RATE);
    }
}

#[test]
fn img_smooth_seeks_a_frozen_one_shot_into_silence_and_back() {
    let mut wave = sine(750.0, 48_000, 1.0).left.to_vec();
    wave[24_000..].fill(0.0);
    let mut dw = img_sampler(sample(48_000, wave));
    dw.set_parameter(IMG_LOOP, 1.0 / 3.0); // One shot
    dw.set_parameter(IMG_SPEED, 0.0);
    dw.set_parameter(IMG_SMOOTH, 0.25);
    dw.set_parameter(IMG_TIME, 0.125);
    let position = |dw: &DwSampler| {
        let cursor = ImgPlayback::read(dw.analysis()).unwrap();
        assert_eq!(cursor.short_loop, None);
        cursor.position
    };
    play(&mut dw, 60, 1.0, 1024);
    let start = position(&dw);
    dw.set_parameter(IMG_TIME, 0.75);
    let early = render(&mut dw, 512).0;
    assert!(start < position(&dw) && position(&dw) < 0.5);
    assert!(early.iter().any(|s| s.abs() > 0.1));
    let late = render(&mut dw, 12_288).0;
    assert!((position(&dw) - 0.75).abs() < 0.005);
    assert!(late[11_776..].iter().all(|s| s.abs() < 0.001));

    dw.set_parameter(IMG_TIME, 0.125);
    let back = render(&mut dw, 12_288).0;
    assert!((position(&dw) - start).abs() < 0.005);
    assert!(back[11_776..].iter().any(|s| s.abs() > 0.1));
}

#[test]
fn img_resizing_a_playing_short_loop_preserves_fractional_phase_in_both_directions() {
    let data = dc(0.25, 48_000);
    for reverse in [false, true] {
        // At quarter speed these stop 750.25 frames into the loop and 0.25 frames before wrap.
        for elapsed in [3001, 11_999] {
            let mut dw = img_sampler(data.clone());
            dw.set_parameter(8, f32::from(reverse));
            dw.set_parameter(IMG_SHORT_LOOP, 1.0);
            dw.set_parameter(IMG_SPEED, 0.25);
            dw.set_parameter(IMG_LOOP_LENGTH, 0.25); // 3000 source frames
            play(&mut dw, 60, 1.0, elapsed);
            let mut phase = elapsed as f32 * 0.25 / 3000.0;
            for (length, width) in [(0.375, 6000.0), (0.25, 3000.0)] {
                dw.set_parameter(IMG_LOOP_LENGTH, length);
                render(&mut dw, 3);
                phase = (phase + 0.75 / width).fract();
                let cursor = ImgPlayback::read(dw.analysis()).unwrap();
                let (start, end) = cursor.short_loop.unwrap();
                assert!(((end - start) * RATE - width).abs() < 0.05);
                let expected = if reverse {
                    RATE - 1.0 - phase * width
                } else {
                    phase * width
                };
                assert!(
                    (cursor.position * RATE - expected).abs() < 0.05,
                    "reverse={reverse}, elapsed={elapsed}, expected={expected}, {cursor:?}"
                );
            }
        }
    }
}

#[test]
fn img_retargeting_a_resident_loop_keeps_the_oscillator_running() {
    // Both 250 ms windows contain 375 complete cycles. Move at a peak, where restarting the
    // oscillator from the new window's zero crossing would cause a discontinuity.
    let mut dw = img_sampler(sine(1500.0, 48_000, 1.0));
    dw.set_parameter(IMG_SHORT_LOOP, 1.0);
    dw.set_parameter(IMG_SPEED, 0.0);
    let before = play(&mut dw, 60, 1.0, 1032);
    dw.set_parameter(IMG_TIME, 1.0);
    let after = render(&mut dw, 32).0;
    let cursor = ImgPlayback::read(dw.analysis()).unwrap();
    assert_eq!(cursor.position, 0.75);
    assert!(before[1000].abs() > 0.5);
    for (a, b) in before[1000..].iter().zip(after) {
        assert!((a - b).abs() < 0.001, "previous cycle {a}, new cycle {b}");
    }
}

#[test]
fn img_loop_length_leaves_ordinary_sample_loops_unchanged() {
    let data = sine(375.0, 48_000, 1.0);
    let capture = |length| {
        let mut dw = sampler(vec![zone(
            data.clone(),
            Zone {
                root: 60,
                loop_mode: 2,
                loop_start: 6000,
                loop_end: 12_000,
                ..Zone::default()
            },
        )]);
        dw.set_parameter(IMG_ENABLE, 1.0);
        dw.set_parameter(IMG_LOOP_LENGTH, length);
        let out = play(&mut dw, 60, 1.0, 8192);
        let cursor = ImgPlayback::read(dw.analysis()).unwrap();
        assert_eq!(cursor.short_loop, None);
        assert!((0.125..0.25).contains(&cursor.position));
        assert!(out[7000..].iter().any(|s| s.abs() > 0.1));
        (out, cursor)
    };
    assert_eq!(capture(0.0), capture(1.0));
}

#[test]
fn img_reverse_cursor_is_relative_to_the_trimmed_zone_at_its_own_sample_rate() {
    let mut dw = sampler(vec![zone(
        sample(24_000, vec![0.4; 32_000]),
        Zone {
            offset: 4000,
            end: 28_000,
            root: 60,
            ..Zone::default()
        },
    )]);
    dw.set_parameter(IMG_ENABLE, 1.0);
    dw.set_parameter(8, 1.0); // Reverse
    dw.set_setting(IMG_AUDITION, 61.0);
    render(&mut dw, 6000);
    let play = ImgPlayback::read(dw.analysis()).unwrap();
    assert!(play.audition);
    assert_eq!(play.short_loop, Some((0.75, 1.0)));
    assert!((play.position - 0.875).abs() < 1.0 / 24_000.0);
    render(&mut dw, 6000);
    assert!(ImgPlayback::read(dw.analysis()).unwrap().position > 0.999);
}

#[test]
fn img_cursor_follows_the_latest_held_zone_even_after_voice_reuse() {
    let mut dw = sampler(
        [60, 62, 64]
            .into_iter()
            .map(|key| {
                zone(
                    dc(0.25, 4800),
                    Zone {
                        root: key,
                        key_low: key,
                        key_high: key,
                        ..Zone::default()
                    },
                )
            })
            .collect(),
    );
    dw.set_parameter(IMG_ENABLE, 1.0);
    dw.set_parameter(IMG_SHORT_LOOP, 1.0);
    dw.note_on(60, 1.0, 0.5);
    dw.note_on(62, 1.0, 0.5);
    dw.note_off(60);
    render(&mut dw, 6000);
    let play = ImgPlayback::read(dw.analysis()).unwrap();
    assert_eq!(play.zone, 1);
    assert_eq!(play.short_loop, Some((0.0, 1.0)));
    assert_eq!(play.position, 0.25);
    dw.note_on(64, 1.0, 0.5);
    render(&mut dw, 256);
    assert_eq!(ImgPlayback::read(dw.analysis()).unwrap().zone, 2);
    dw.note_off(64);
    render(&mut dw, 256);
    assert_eq!(ImgPlayback::read(dw.analysis()).unwrap().zone, 1);
}

#[test]
fn spectrum_loop_anchor_drives_piano_notes_and_the_hold_audition_until_time_is_edited() {
    let data = ramp(16_384);
    let render_at = |time: Option<f32>| {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        if let Some(time) = time {
            dw.set_setting(IMG_AUDITION_TIME, time);
        }
        play(&mut dw, 60, 1.0, 4096)
    };
    let selected = render_at(Some(0.5));
    let parameter_time = {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        dw.set_parameter(IMG_TIME, 0.5);
        play(&mut dw, 60, 1.0, 4096)
    };
    assert_eq!(
        selected, parameter_time,
        "the held spectrum position anchors piano notes"
    );
    assert_ne!(
        selected,
        render_at(None),
        "the held position differs from the default Time"
    );

    let mut audition = img_sampler(data.clone());
    audition.set_setting(IMG_AUDITION_TIME, 0.5);
    audition.set_setting(IMG_AUDITION, 61.0); // MIDI 60 plus one.
    assert_eq!(render(&mut audition, 4096).0, selected);
    audition.all_notes_off();
    assert!(
        render(&mut audition, 1024)
            .0
            .iter()
            .any(|&sample| sample != 0.0)
    );
    audition.set_setting(IMG_AUDITION, 0.0);
    let stopped = render(&mut audition, 1024).0;
    assert!(stopped[100..].iter().all(|&sample| sample == 0.0));

    // Reapplying the saved Time on Stop keeps the selection. Moving Time supersedes it.
    audition.set_parameter(IMG_SHORT_LOOP, 1.0);
    audition.set_parameter(IMG_TIME, 0.0);
    assert_eq!(play(&mut audition, 60, 1.0, 4096), selected);
    audition.reset();
    audition.set_parameter(IMG_TIME, 0.125);
    assert_eq!(play(&mut audition, 60, 1.0, 4096), render_at(Some(0.125)));
}

#[test]
fn img_control_laws_have_neutral_centres_and_finite_endpoints() {
    assert_eq!([0.0, 0.5, 1.0].map(img_speed), [0.0, 1.0, 4.0]);
    assert_eq!([0.0, 0.5, 1.0].map(img_scale), [0.25, 1.0, 4.0]);
    assert_eq!(
        [0.0, 0.375, 0.5, 0.625, 1.0].map(img_loop_seconds),
        [0.015625, 0.125, 0.25, 0.5, 4.0]
    );
    assert_eq!((img_speed(f32::NAN), img_scale(f32::INFINITY)), (1.0, 1.0));
}

#[test]
fn img_disable_bypasses_all_processing_and_preserves_the_original_short_loop() {
    let data = sine(750.0, 48_000, 0.025);
    let program = Zone {
        root: 60,
        loop_mode: 2,
        loop_start: 32,
        loop_end: 64,
        ..Zone::default()
    };
    for reverse in [0.0, 1.0] {
        let build = || {
            let mut dw = sampler(vec![zone(data.clone(), program)]);
            dw.set_parameter(8, reverse);
            dw.set_parameter(16, 1.0 / 3.0); // The original DW filter remains active.
            dw.set_parameter(12, 0.7);
            dw
        };
        let dry = play(&mut build(), 60, 1.0, 8192);
        let mut bypassed = build();
        for (param, value) in [
            (IMG_TIME, 0.75),
            (IMG_SPEED, 0.0),
            (IMG_SCALE, 1.0),
            (IMG_MIX, 1.0),
            (IMG_COARSE, 1.0),
            (IMG_LOOP, 1.0),
            (IMG_SHARP, 1.0),
            (IMG_LEVEL_CURVE, 0.0),
            (IMG_LEVEL_SCALE, 1.0),
            (IMG_FREQ_MODE, 0.0),
            (IMG_FORM, 1.0),
            (IMG_FORM_MIX, 1.0),
            (IMG_SHORT_LOOP, 1.0),
            (IMG_LOOP_LENGTH, 0.0),
            (IMG_ENABLE, 0.0),
        ] {
            bypassed.set_parameter(param, value);
        }
        assert_eq!(play(&mut bypassed, 60, 1.0, 8192), dry);
    }
}

#[test]
fn img_enable_can_switch_a_held_note_to_dw_and_restore_its_saved_img_settings() {
    let data = sample(
        48_000,
        (0..48_000)
            .map(|i| if i < 24_000 { 0.25 } else { -0.5 })
            .collect(),
    );
    let mut dw = img_sampler(data);
    dw.set_parameter(IMG_TIME, 0.75);
    dw.set_parameter(IMG_SPEED, 0.0);
    dw.set_parameter(IMG_MIX, 1.0);
    assert_eq!(play(&mut dw, 60, 1.0, 4096), vec![-0.5; 4096]);
    dw.set_parameter(IMG_ENABLE, 0.0);
    assert_eq!(render(&mut dw, 4096).0, vec![0.25; 4096]);
    dw.set_parameter(IMG_ENABLE, 1.0);
    assert_eq!(render(&mut dw, 4096).0, vec![-0.5; 4096]);
    dw.set_parameter(IMG_ENABLE, 0.0);
    let tail = render(&mut dw, 48_000).0;
    assert!(
        tail[40_000..].iter().all(|&v| v == 0.0),
        "DW keeps its one-shot end"
    );
}

#[test]
fn img_enable_and_short_loop_switch_at_the_midpoint() {
    let data = sample(
        48_000,
        (0..48_000)
            .map(|i| if i < 24_000 { 0.25 } else { -0.5 })
            .collect(),
    );
    for value in [0.0, 0.01, 0.4999, 0.5, 1.0] {
        let enabled = value >= 0.5;
        let expected = if enabled { -0.5 } else { 0.25 };
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_TIME, 0.75);
        dw.set_parameter(IMG_SPEED, 0.0);
        dw.set_parameter(IMG_MIX, 1.0);
        dw.set_parameter(IMG_ENABLE, value);
        assert_eq!(play(&mut dw, 60, 1.0, 4096), vec![expected; 4096]);
        assert_eq!(ImgPlayback::read(dw.analysis()).is_some(), enabled);

        // Audition always uses the selected loop, even when Short Loop is off for ordinary notes.
        dw.reset();
        dw.set_parameter(IMG_LOOP_LENGTH, 0.375);
        dw.set_setting(IMG_AUDITION_TIME, 1.0);
        dw.set_setting(IMG_AUDITION, 61.0);
        render(&mut dw, 512);
        let preview = ImgPlayback::read(dw.analysis());
        assert_eq!(preview.is_some(), enabled);
        if let Some(cursor) = preview {
            assert!(cursor.audition);
            assert_eq!(cursor.short_loop, Some((0.875, 1.0)));
        }

        dw.reset();
        dw.set_parameter(IMG_ENABLE, 1.0);
        dw.set_parameter(IMG_TIME, 0.25);
        dw.set_setting(IMG_AUDITION_TIME, 1.0);
        dw.set_parameter(IMG_SHORT_LOOP, value);
        assert_eq!(play(&mut dw, 60, 1.0, 1024), vec![expected; 1024]);
        let cursor = ImgPlayback::read(dw.analysis()).unwrap();
        assert_eq!(cursor.short_loop, enabled.then_some((0.875, 1.0)));
    }
}

#[test]
fn img_freeze_keeps_stereo_sounding_past_the_dry_end_and_releases_on_note_off() {
    let tone = sine(375.0, 48_000, 0.25);
    let data = Arc::new(SampleData {
        sample_rate: 48_000,
        left: tone.left.clone(),
        right: Some(tone.left.iter().map(|v| -0.3 * v).collect()),
        ..SampleData::default()
    });
    let mut dw = img_sampler(data);
    dw.set_parameter(IMG_TIME, 0.25);
    dw.set_parameter(IMG_SPEED, 0.0);
    dw.set_parameter(IMG_MIX, 1.0);
    dw.set_parameter(2, 0.0);
    dw.note_on(60, 1.0, 0.5);
    let (left, right) = render(&mut dw, 48_000);
    assert!(left[40_000..].iter().any(|x| x.abs() > 0.5));
    for (&l, &r) in left.iter().zip(&right) {
        assert!((r + 0.3 * l).abs() < 1e-6);
    }
    dw.note_off(60);
    let tail = render(&mut dw, 512).0;
    assert!(tail[64..].iter().all(|&x| x == 0.0));
}

#[test]
fn img_endpoints_loops_and_reverse_remain_finite_under_polyphony() {
    let data = sine(375.0, 48_000, 0.1);
    for reverse in [false, true] {
        for time in [0.0, 1.0] {
            for speed in [0.0, 1.0] {
                for scale in [0.0, 1.0] {
                    let mut dw = sampler(vec![zone(
                        data.clone(),
                        Zone {
                            root: 60,
                            loop_mode: 2,
                            loop_start: 500,
                            loop_end: 4000,
                            ..Zone::default()
                        },
                    )]);
                    dw.set_parameter(IMG_ENABLE, 1.0);
                    for (index, value) in [
                        (8, f32::from(u8::from(reverse))),
                        (IMG_TIME, time),
                        (IMG_SPEED, speed),
                        (IMG_SCALE, scale),
                        (IMG_MIX, 1.0),
                    ] {
                        dw.set_parameter(index, value);
                    }
                    for key in [0, 48, 60, 72, 127] {
                        dw.note_on(key, 1.0, 0.5);
                    }
                    let (left, right) = render(&mut dw, 8192);
                    assert!(left.iter().chain(&right).all(|x| x.is_finite()));
                }
            }
        }
    }
}

#[test]
fn img_coarse_speed_multiplies_fine_speed_without_changing_the_note_pitch() {
    let data = sine(375.0, 48_000, 1.0);
    let mut dw = img_sampler(data);
    dw.set_parameter(IMG_MIX, 1.0);
    dw.set_parameter(IMG_COARSE, 0.625); // 2x coarse
    dw.set_parameter(IMG_SPEED, 0.5); // 1x fine
    let out = play(&mut dw, 60, 1.0, 60_000);
    close(pitch(&out[4096..20_000]), 375.0, 0.004);
    let end = out.iter().rposition(|v| v.abs() > 0.01).unwrap();
    assert!((24_000..26_048).contains(&end), "coarse end {end}");
}

#[test]
fn img_finite_extreme_controls_are_bounded_like_normalized_endpoints() {
    let data = sine(750.0, 48_000, 0.5);
    for param in IMG_TIME..PARAMS {
        for (raw, normalized) in [(f32::MIN, 0.0), (f32::MAX, 1.0)] {
            let output = |value| {
                let mut dw = img_sampler(data.clone());
                dw.set_parameter(IMG_MIX, 1.0);
                dw.set_parameter(param, value);
                play(&mut dw, 60, 1.0, 8192)
            };
            let actual = output(raw);
            assert!(
                actual.iter().all(|v| v.is_finite() && v.abs() <= 32.0),
                "unbounded control {param}: {raw}"
            );
            assert_eq!(
                actual,
                output(normalized),
                "control {param} did not clamp {raw}"
            );
        }
    }
}

#[test]
fn img_gain_mix_changes_spectral_balance_and_never_crossfades_back_to_dry_pcm() {
    let data = sample(
        48_000,
        (0..48_000)
            .map(|i| {
                let t = i as f64 / f64::from(RATE);
                (0.7 * (std::f64::consts::TAU * 937.5 * t).sin()
                    + 0.07 * (std::f64::consts::TAU * 1875.0 * t).sin()) as f32
            })
            .collect(),
    );
    let make = |mix| {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        dw.set_parameter(IMG_SPEED, 0.0);
        dw.set_parameter(IMG_MIX, mix);
        play(&mut dw, 60, 1.0, 16_000)
    };
    let equalized = make(0.0);
    let source_envelope = make(1.0);
    let mut dry = img_sampler(data.clone());
    dry.set_parameter(IMG_ENABLE, 0.0);
    let original = play(&mut dry, 60, 1.0, 16_000);
    assert!(
        equalized
            .iter()
            .chain(&source_envelope)
            .all(|x| x.is_finite())
    );
    assert_ne!(
        equalized, source_envelope,
        "Mix reshapes partial amplitudes"
    );
    assert_ne!(equalized, original, "IMG output remains resynthesized");
}

#[test]
fn img_time_and_speed_select_different_spectral_regions() {
    let data = sample(
        48_000,
        (0..96_000)
            .map(|i| {
                let local = if i < 48_000 { i } else { i - 48_000 };
                let hz = if i < 48_000 { 1000.0 } else { 2000.0 };
                (std::f64::consts::TAU * hz * local as f64 / f64::from(RATE)).sin() as f32
            })
            .collect(),
    );
    let render_at = |time, speed| {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_TIME, time);
        dw.set_parameter(IMG_SPEED, speed);
        dw.set_parameter(IMG_LOOP, 1.0 / 3.0); // One shot
        play(&mut dw, 60, 1.0, 20_000)
    };
    let first = render_at(0.0, 0.0);
    let selected = render_at(0.75, 0.0);
    let slow = render_at(0.0, 0.25);
    let fast = render_at(0.0, 1.0);
    let first_hz = pitch(&first[2000..18_000]);
    let selected_hz = pitch(&selected[2000..18_000]);
    let slow_hz = pitch(&slow[14_000..20_000]);
    let fast_hz = pitch(&fast[14_000..20_000]);
    assert!(
        selected_hz > first_hz * 1.7,
        "Time: {first_hz} → {selected_hz}"
    );
    assert!(fast_hz > slow_hz * 1.7, "Speed scan: {slow_hz} → {fast_hz}");
}

#[test]
fn img_note_pitch_stays_independent_of_source_speed() {
    let data = sine(1000.0, 48_000, 1.0);
    let render_at = |key, speed| {
        let mut dw = img_sampler(data.clone());
        dw.set_parameter(IMG_SHORT_LOOP, 1.0);
        dw.set_parameter(IMG_SPEED, speed);
        play(&mut dw, key, 1.0, 16_000)
    };
    let base = pitch(&render_at(60, 0.0)[4096..]);
    let octave = pitch(&render_at(72, 0.0)[4096..]);
    let moving = pitch(&render_at(60, 0.5)[4096..]);
    assert!(
        (1.8..2.2).contains(&(octave / base)),
        "note ratio {octave}/{base}"
    );
    assert!(
        (0.95..1.05).contains(&(moving / base)),
        "Speed changed pitch {moving}/{base}"
    );
}

#[test]
fn img_can_freeze_past_the_dw_end_then_switch_off_cleanly() {
    let mut dw = img_sampler(dc(0.5, 4096));
    dw.set_parameter(IMG_SPEED, 0.0);
    dw.set_parameter(IMG_MIX, 1.0);
    let frozen = play(&mut dw, 60, 1.0, 8192);
    assert!(frozen[2048..].iter().any(|x| x.abs() > 0.1));
    dw.set_parameter(IMG_ENABLE, 0.0);
    assert!(render(&mut dw, 512).0.iter().all(|x| *x == 0.0));
}

#[test]
fn img_loop_modes_keep_one_shots_and_repeated_regions_bounded() {
    let data = ramp(8192);
    for (mode, stays_active) in [(1.0 / 3.0, false), (2.0 / 3.0, true), (1.0, true)] {
        let mut dw = sampler(vec![zone(
            data.clone(),
            Zone {
                root: 60,
                loop_mode: 2,
                loop_start: 0,
                loop_end: 4096,
                ..Zone::default()
            },
        )]);
        dw.set_parameter(IMG_ENABLE, 1.0);
        dw.set_parameter(IMG_LOOP, mode);
        let output = play(&mut dw, 60, 1.0, 12_000);
        assert!(output.iter().all(|x| x.is_finite()));
        let tail_has_sound = output[10_000..].iter().any(|x| x.abs() > 0.01);
        assert_eq!(tail_has_sound, stays_active, "loop mode {mode}");
    }
}

#[test]
fn img_formant_sharp_and_frequency_controls_remain_finite_and_effective() {
    let data = sine(6000.0, 48_000, 0.5);
    let render_at = |sharp, form, form_mix, mode| {
        let mut dw = img_sampler(data.clone());
        for (index, value) in [
            (IMG_SHORT_LOOP, 1.0),
            (IMG_SHARP, sharp),
            (IMG_FORM, form),
            (IMG_FORM_MIX, form_mix),
            (IMG_FREQ_MODE, mode),
        ] {
            dw.set_parameter(index, value);
        }
        play(&mut dw, 60, 1.0, 8192)
    };
    let neutral = render_at(0.5, 0.5, 0.0, 1.0 / 3.0);
    let coloured = render_at(1.0, 1.0, 1.0, 2.0 / 3.0);
    assert!(neutral.iter().chain(&coloured).all(|x| x.is_finite()));
    assert_ne!(neutral, coloured);
}
