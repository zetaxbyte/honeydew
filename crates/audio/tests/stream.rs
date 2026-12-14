//! Samples streamed from disk ([`honeydew_audio::stream`]): they play the frames a whole decode plays.

use std::path::PathBuf;
use std::sync::Arc;

use honeydew_audio::ProcessContext;
use honeydew_audio::dw_sampler::{
    DwSampler, DwZone, IMG_ENABLE, IMG_LOOP_LENGTH, IMG_MIX, IMG_SCALE, IMG_SHORT_LOOP, IMG_SPEED,
    IMG_TIME, ImgPlayback,
};
use honeydew_audio::dwp::{Midi, Zone};
use honeydew_audio::flac_writer::flac;
use honeydew_audio::instrument::Instrument;
use honeydew_audio::sample::{SampleData, decode};
use honeydew_audio::sfz::parse;
use honeydew_audio::soundfont::{SoundFont, SoundFontPlayer, VOICES};
use honeydew_audio::stream::{Pcm, STREAM_VOICES, Source, Streamed, Streamer, head_frames};

const RATE: u32 = 48_000;

/// A stereo FLAC of `seconds`, written to a file of its own; every frame differs from its neighbours.
fn long_flac(name: &str, seconds: usize) -> PathBuf {
    let frames = seconds * RATE as usize;
    let tone = |hz: f64, i: usize| (0.4 * (hz * i as f64 / f64::from(RATE)).sin()) as f32;
    let left: Vec<f32> = (0..frames).map(|i| tone(2765.0, i)).collect();
    let right: Vec<f32> = (0..frames).map(|i| tone(1931.0, i)).collect();
    let dir = std::env::temp_dir().join(format!("honeydew-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, flac(RATE, 16, &[left, right])).unwrap();
    path
}

/// The file decoded whole, and streamed with heads at `starts`.
fn both(path: &PathBuf, starts: &[usize]) -> (Pcm, Pcm, Arc<Streamed>) {
    let whole = Arc::new(decode(&std::fs::read(path).unwrap()).unwrap());
    let source = Source::open(path).expect("a FLAC that counts its frames streams");
    assert_eq!(source.frames, whole.frames());
    let streamed = Arc::new(Streamed::new(source, starts).unwrap());
    (Pcm::Ram(whole), Pcm::Disk(streamed.clone()), streamed)
}

#[test]
fn dw_source_spectrum_matches_ram_when_sample_windows_stream_from_disk() {
    let path = long_flac("dw-image.flac", 2);
    let (ram, disk, _) = both(&path, &[0]);
    let range = RATE as usize / 3..RATE as usize * 2;
    let memory = honeydew_audio::sample_image::render(&ram, range.clone(), || false).unwrap();
    let streamed = honeydew_audio::sample_image::render(&disk, range, || false).unwrap();
    assert_eq!(streamed.levels, memory.levels);
    assert_eq!(streamed.low_hz, memory.low_hz);
    assert_eq!(streamed.high_hz, memory.high_hz);
}

fn sfz_player(text: &str, pcm: Pcm) -> SoundFontPlayer {
    let regions = (parse(text, &|_| None).regions.into_iter())
        .map(|r| (r, pcm.clone()))
        .collect();
    SoundFontPlayer::new(
        RATE as f32,
        Some((
            Arc::new(SoundFont::sfz("Test", regions, &Default::default())),
            0,
        )),
    )
}

fn context() -> ProcessContext {
    ProcessContext {
        sample_rate: RATE as f32,
        tempo_bpm: 120.0,
        start_beat: 0.0,
        playing: true,
    }
}

/// `frames` of `player` from a note on `key`, in blocks of `block`, `between` run after each.
fn render(
    player: &mut dyn Instrument,
    key: u8,
    frames: usize,
    block: usize,
    mut between: impl FnMut(),
) -> Vec<f32> {
    player.note_on(key, 1.0, 0.5);
    let mut out = Vec::with_capacity(2 * frames);
    while out.len() < 2 * frames {
        let (mut left, mut right) = (vec![0.0; block], vec![0.0; block]);
        player.process(&mut left, &mut right, context());
        out.extend(left.into_iter().zip(right).flat_map(|(l, r)| [l, r]));
        between();
    }
    out
}

fn assert_same(streamed: &[f32], whole: &[f32]) {
    assert_same_frames(streamed, whole);
    assert!(whole.iter().any(|s| s.abs() > 0.1), "silent");
}

fn assert_same_frames(streamed: &[f32], whole: &[f32]) {
    let off = streamed
        .iter()
        .zip(whole)
        .position(|(a, b)| (a - b).abs() > 1e-6);
    assert_eq!(
        off, None,
        "the streamed render left the whole one at sample {off:?}"
    );
    assert!(whole.iter().all(|s| s.is_finite()));
}

const ONE_SHOT: &str = "<region> sample=x.flac pitch_keycenter=60 loop_mode=one_shot";

/// A three-second FLAC, all but its first half second streamed while it plays, renders the frames its whole decode
/// renders, and the streamer kept up: no underrun.
#[test]
fn a_streamed_flac_renders_the_frames_of_its_whole_decode() {
    let path = long_flac("long.flac", 3);
    let (ram, disk, streamed) = both(&path, &[0]);
    assert_eq!(
        streamed.byte_len(),
        8 * head_frames(RATE),
        "only the head is in memory"
    );
    let frames = 3 * RATE as usize - 1000;
    let whole = render(&mut sfz_player(ONE_SHOT, ram), 60, frames, 256, || {});
    let mut player = sfz_player(ONE_SHOT, disk);
    let rings = player.rings().expect("it streams").clone();
    let streamer = Streamer::spawn();
    streamer.register(&rings);
    // About 2.5× real time: the streamer polls every 2 ms.
    let pause = std::time::Duration::from_millis(2);
    let live = render(&mut player, 60, frames, 256, || std::thread::sleep(pause));
    assert_same(&live, &whole);
    assert_eq!(rings.underruns(), 0);
}

/// With its streamer stalled, a voice plays its head, then silence, and counts underruns; a render's rings (no
/// streamer) read every frame.
#[test]
fn a_stalled_streamer_underruns_and_an_offline_render_never_does() {
    let path = long_flac("stalled.flac", 2);
    let (ram, disk, _) = both(&path, &[0]);
    let frames = RATE as usize;
    let whole = render(&mut sfz_player(ONE_SHOT, ram), 60, frames, 512, || {});
    let mut player = sfz_player(ONE_SHOT, disk.clone());
    let rings = player.rings().unwrap().clone();
    let streamer = Streamer::spawn();
    streamer.stall(true);
    streamer.register(&rings);
    let stalled = render(&mut player, 60, frames, 512, || {});
    let head = 2 * (head_frames(RATE) - 512);
    assert_same(&stalled[..head], &whole[..head]);
    let after = 2 * (head_frames(RATE) + 512);
    assert!(stalled[after..].iter().all(|&s| s == 0.0), "past the head");
    assert!(rings.underruns() > 0);

    let mut offline = sfz_player(ONE_SHOT, disk);
    let rendered = render(&mut offline, 60, frames, 512, || {});
    assert_same(&rendered, &whole);
    assert_eq!(offline.rings().unwrap().underruns(), 0);
}

/// A DW zone looping over 1.5 s of a streamed FLAC loops as the decoded one does, wrap after wrap; reversed, it plays
/// from its end.
#[test]
fn a_streamed_loop_loops_and_a_reversed_zone_plays_from_its_end() {
    let path = long_flac("loop.flac", 3);
    let (start, end) = (RATE, 5 * RATE / 2);
    let zone = Zone {
        root: 60,
        loop_mode: 2,
        loop_start: start,
        loop_end: end,
        ..Zone::default()
    };
    let frames = 3 * RATE as usize;
    // The DW zone's heads: its start, its loop start and its end (for Reverse).
    let starts = [0, start as usize, frames - head_frames(RATE)];
    let (ram, disk, _) = both(&path, &starts);
    let sampler =
        |sample: Pcm| DwSampler::new(RATE as f32, vec![DwZone { zone, sample }], Midi::default());
    // Pitch 0 (p3 = 0.5) and an instant attack: the loop of 1.5 s wraps three times in 6 s.
    let ready = |mut dw: DwSampler, reverse: bool| {
        dw.set_parameter(1, 0.0);
        dw.set_parameter(8, f32::from(u8::from(reverse)));
        dw
    };
    let long = 6 * RATE as usize;
    let whole = render(
        &mut ready(sampler(ram.clone()), false),
        60,
        long,
        1000,
        || {},
    );
    let streamed = render(
        &mut ready(sampler(disk.clone()), false),
        60,
        long,
        1000,
        || {},
    );
    assert_same(&streamed, &whole);
    let whole = render(&mut ready(sampler(ram), true), 60, frames, 1000, || {});
    let streamed = render(&mut ready(sampler(disk), true), 60, frames, 1000, || {});
    assert_same(&streamed, &whole);
}

/// IMG analyzes bounded windows besides the dry cursor. Fractional pitch, live Time seeks, loop wraps and reverse
/// all read the same real frames from disk as from decoded memory, including outside every cached head.
#[test]
fn dw_img_windows_and_live_seeks_render_streamed_sources_as_the_whole_decode() {
    let path = long_flac("dw-img.flac", 3);
    let frames = 3 * RATE as usize;
    let (start, end) = (RATE, 5 * RATE / 2);
    let (ram, disk, _) = both(&path, &[0, start as usize, frames - head_frames(RATE)]);
    let zone = Zone {
        root: 60,
        loop_mode: 2,
        loop_start: start,
        loop_end: end,
        ..Zone::default()
    };
    for mode in 0..4 {
        for reverse in [false, true] {
            let capture = |sample: Pcm| {
                let mut dw =
                    DwSampler::new(RATE as f32, vec![DwZone { zone, sample }], Midi::default());
                for (index, value) in [
                    (4, 0.63),
                    (8, f32::from(u8::from(reverse))),
                    (IMG_ENABLE, 1.0),
                    (IMG_TIME, 0.68),
                    (IMG_SPEED, 0.25),
                    (IMG_SCALE, 0.65),
                    (IMG_MIX, 0.65),
                ] {
                    dw.set_parameter(index, value);
                }
                if mode != 0 {
                    use honeydew_audio::dw_sampler::{
                        IMG_COARSE, IMG_FORM, IMG_FORM_MIX, IMG_FREQ_CURVE, IMG_FREQ_MODE,
                        IMG_LEVEL_CURVE, IMG_LEVEL_SCALE, IMG_LOOP, IMG_SHARP, IMG_SMOOTH,
                    };
                    for (index, value) in [
                        (IMG_LOOP, mode as f32 / 3.0),
                        (IMG_COARSE, 0.55),
                        (IMG_SMOOTH, 0.4),
                        (IMG_SHARP, 0.8),
                        (IMG_LEVEL_CURVE, 4.0 / 6.0),
                        (IMG_LEVEL_SCALE, 0.4),
                        (IMG_FREQ_CURVE, 2.0 / 6.0),
                        (IMG_FREQ_MODE, 2.0 / 3.0),
                        (IMG_FORM, 0.6),
                        (IMG_FORM_MIX, 0.35),
                    ] {
                        dw.set_parameter(index, value);
                    }
                }
                assert_eq!(
                    dw.img_rings().count(),
                    usize::from(dw.rings().is_some()) * 2
                );
                dw.note_on(65, 1.0, 0.5);
                let mut output = Vec::new();
                for block in 0..360 {
                    if block == 17 || block == 100 {
                        let time = if block == 17 {
                            0.31
                        } else if reverse {
                            0.0
                        } else {
                            0.7
                        };
                        dw.set_parameter(IMG_TIME, time);
                    }
                    let (mut left, mut right) = ([0.0; 513], [0.0; 513]);
                    dw.process(&mut left, &mut right, context());
                    output.extend(left.into_iter().zip(right).flat_map(|(l, r)| [l, r]));
                }
                assert!(dw.rings().is_none_or(|r| r.underruns() == 0));
                assert!(dw.img_rings().all(|r| r.underruns() == 0));
                output
            };
            assert_same(&capture(disk.clone()), &capture(ram.clone()));
        }
    }
}

/// An IMG note starting outside the cache uses the original DW cursor until its first analysis window is ready.
/// A deliberately stalled streamer makes that fallback deterministic, without a wall-clock performance assertion.
#[test]
fn a_live_img_seek_uses_dw_audio_until_its_analysis_window_is_ready() {
    let path = long_flac("dw-img-wait.flac", 3);
    let (ram, disk, _) = both(&path, &[0]);
    let make = |sample| {
        DwSampler::new(
            RATE as f32,
            vec![DwZone {
                zone: Zone {
                    root: 60,
                    ..Zone::default()
                },
                sample,
            }],
            Midi::default(),
        )
    };
    let mut live = make(disk);
    let mut dry = make(ram);
    live.set_parameter(IMG_ENABLE, 1.0);
    live.set_parameter(IMG_TIME, 0.68);
    live.set_parameter(IMG_SPEED, 0.25);
    live.set_parameter(IMG_SCALE, 0.65);
    live.set_parameter(IMG_MIX, 1.0);
    let streamer = Streamer::spawn();
    streamer.stall(true);
    streamer.register(live.rings().unwrap());
    for rings in live.img_rings() {
        streamer.register(rings);
    }
    assert_same(
        &render(&mut live, 65, 4096, 256, || {}),
        &render(&mut dry, 65, 4096, 256, || {}),
    );
    assert!(
        live.img_rings().all(|rings| rings.underruns() > 0),
        "missing data stays counted"
    );

    // With a selected short region, neither the file head nor a moving cursor should leak through.
    live.reset();
    live.set_parameter(IMG_SHORT_LOOP, 1.0);
    let pending = render(&mut live, 65, 4096, 256, || {});
    assert!(pending.iter().all(|&sample| sample == 0.0));
    assert!(ImgPlayback::read(live.analysis()).is_none());

    // Also check a live drag from a resident loop to an uncached one on the same voice.
    let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
    live.set_parameter(IMG_TIME, 0.0);
    live.process(&mut l, &mut r, context());
    assert!(ImgPlayback::read(live.analysis()).is_some());
    assert!(l.iter().any(|&s| s != 0.0));
    l.fill(0.0);
    r.fill(0.0);
    live.set_parameter(IMG_TIME, 0.68);
    live.process(&mut l, &mut r, context());
    assert!(ImgPlayback::read(live.analysis()).is_none());
    assert!(l.iter().chain(&r).all(|&s| s == 0.0));
}

/// A player of [`VOICES`] voices that streams keeps rings for its first [`STREAM_VOICES`] alone: a streamed note past
/// them steals the oldest streamed voice, never an older one playing from memory.
#[test]
fn only_the_stream_voices_have_rings_and_a_streamed_note_steals_among_them() {
    let path = long_flac("pool.flac", 1);
    let (ram, disk, _) = both(&path, &[0]);
    // Soft notes stream; loud ones play from memory, looping.
    let text = "<region> sample=x.flac hivel=63 pitch_keycenter=60
        <region> sample=x.flac lovel=64 pitch_keycenter=60 loop_mode=loop_continuous";
    let regions = (parse(text, &|_| None).regions.into_iter())
        .zip([disk, ram])
        .collect();
    let font = Arc::new(SoundFont::sfz("Test", regions, &Default::default()));
    let mut player = SoundFontPlayer::new(RATE as f32, Some((font, 0)));
    let rings = player.rings().expect("it streams").voices();
    assert!((rings, VOICES) == (STREAM_VOICES, 512) && rings < VOICES);
    // Every voice past the rings plays from memory, then every ring streams, then one more streamed note.
    for n in 0..VOICES - STREAM_VOICES {
        player.note_on(100 + (n % 28) as u8, 1.0, 0.5);
    }
    for key in 0..=STREAM_VOICES as u8 {
        player.note_on(key, 0.3, 0.5);
    }
    assert_eq!(player.active_voices(), VOICES);
    let block = |player: &mut SoundFontPlayer| {
        let (mut left, mut right) = ([0.0; 4800], [0.0; 4800]);
        player.process(&mut left, &mut right, context());
    };
    // Key 0's voice, the oldest streamed one, was stolen: its note-off releases nothing. Key 1's does.
    player.note_off(0);
    block(&mut player);
    assert_eq!(player.active_voices(), VOICES);
    player.note_off(1);
    block(&mut player);
    assert_eq!(player.active_voices(), VOICES - 1);
}

#[test]
fn a_whole_decode_and_a_stream_agree_on_a_wav_too() {
    let frames: Vec<f32> = (0..RATE as usize)
        .map(|i| ((i % 97) as f32 - 48.0) / 64.0)
        .collect();
    let bytes = honeydew_audio::wav_writer::float32_wav(RATE, &[frames.clone(), frames]);
    let path = std::env::temp_dir().join(format!("honeydew-stream-{}.wav", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let whole: SampleData = decode(&bytes).unwrap();
    let streamed = Streamed::new(Source::open(&path).unwrap(), &[0]).unwrap();
    assert_eq!(streamed.whole().unwrap(), whole);
}

#[test]
fn dw_img_short_loop_wraps_at_high_pitch_match_ram_without_missing_disk_frames() {
    use honeydew_audio::dw_sampler::IMG_LOOP;
    let wave: Vec<f32> = (0..3 * RATE)
        .map(|i| 0.4 * (i as f32 * 0.23).sin())
        .collect();
    let dir = std::env::temp_dir().join(format!("honeydew-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("dw-short-loop.wav");
    std::fs::write(
        &path,
        honeydew_audio::wav_writer::float32_wav(RATE, &[wave]),
    )
    .unwrap();
    let (ram, disk, _) = both(&path, &[0]);
    let start = 2 * RATE;
    let zone = Zone {
        root: 60,
        loop_mode: 2,
        loop_start: start,
        loop_end: start + 32,
        ..Zone::default()
    };
    for (mode, reverse, key) in [
        (0, false, 64),
        (2, false, 64),
        (2, true, 64),
        (3, false, 64),
        (3, true, 64),
        (3, false, 100),
    ] {
        let capture = |sample: Pcm| {
            let frames = sample.frames();
            let mut dw =
                DwSampler::new(RATE as f32, vec![DwZone { zone, sample }], Midi::default());
            let offset = f64::from(start + 24) / (frames - 1) as f64;
            let time = if reverse { 1.0 - offset } else { offset } as f32;
            for (param, value) in [
                (3, 1.0),
                (8, f32::from(u8::from(reverse))),
                (IMG_ENABLE, 1.0),
                (IMG_SCALE, 1.0),
                (IMG_SPEED, 0.0),
                (IMG_TIME, time),
                (IMG_MIX, 1.0),
                (IMG_LOOP, mode as f32 / 3.0),
            ] {
                dw.set_parameter(param, value);
            }
            // key64 + Pitch24 + Scale2octaves advances about20frames in a32-frame loop. A wrap moves the
            // mapped cursor backwards by only12frames: distance-based wrap detection misses it. Key100 also
            // crosses several ping-pong turns in one read, possibly returning to the same direction.
            let out = render(&mut dw, key, 128, 128, || {});
            assert!(
                dw.img_rings().all(|rings| rings.underruns() == 0),
                "mode {mode}, reverse {reverse}, key {key}"
            );
            out
        };
        assert_same_frames(&capture(disk.clone()), &capture(ram.clone()));
    }
}

#[test]
fn dw_selected_quarter_second_loops_match_ram_across_ring_capacity_and_at_the_sample_end() {
    use honeydew_audio::dw_sampler::{IMG_AUDITION, IMG_AUDITION_TIME, IMG_COARSE, IMG_SHORT_LOOP};
    use honeydew_audio::stream::RING_FRAMES;

    let dir = std::env::temp_dir().join(format!("honeydew-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for source_rate in [48_000, 96_000] {
        let quarter_second = source_rate as usize / 4;
        assert!(quarter_second > RING_FRAMES / 2);
        assert_eq!(quarter_second < RING_FRAMES, source_rate == 48_000);
        let wave: Vec<f32> = (0..3 * source_rate)
            .map(|i| 0.4 * (i as f32 * 0.23).sin())
            .collect();
        let path = dir.join(format!("dw-selected-loop-{source_rate}.wav"));
        std::fs::write(
            &path,
            honeydew_audio::wav_writer::float32_wav(source_rate, &[wave]),
        )
        .unwrap();
        // Keep only the beginning cached. The selected end region must come from the disk rings.
        let (ram, disk, _) = both(&path, &[0]);
        for (reverse, fine, coarse, key, audition) in [
            (false, 0.5, 0.5, 60, false),
            (false, 0.25, 0.5, 72, false),
            (false, 0.0, 0.5, 100, true),
            (false, 0.5, 0.625, 100, false),
            (true, 0.5, 0.5, 60, false),
            (true, 0.25, 0.375, 72, true),
            (true, 0.0, 0.5, 100, false),
        ] {
            let capture = |sample: Pcm| {
                let mut dw = DwSampler::new(
                    RATE as f32,
                    vec![DwZone {
                        zone: Zone {
                            root: 60,
                            ..Zone::default()
                        },
                        sample,
                    }],
                    Midi::default(),
                );
                let time = if reverse { 0.0 } else { 1.0 };
                for (param, value) in [
                    (IMG_ENABLE, 1.0),
                    (8, f32::from(u8::from(reverse))),
                    (IMG_TIME, time),
                    (IMG_SPEED, fine),
                    (IMG_COARSE, coarse),
                    (IMG_SHORT_LOOP, 1.0),
                ] {
                    dw.set_parameter(param, value);
                }
                if audition {
                    dw.set_setting(IMG_AUDITION_TIME, time);
                    dw.set_setting(IMG_AUDITION, f32::from(key) + 1.0);
                } else {
                    dw.note_on(key, 1.0, 0.5);
                }
                let mut out = Vec::new();
                for _ in 0..160 {
                    let (mut left, mut right) = ([0.0; 513], [0.0; 513]);
                    dw.process(&mut left, &mut right, context());
                    out.extend(left.into_iter().zip(right).flat_map(|(l, r)| [l, r]));
                }
                assert!(
                    dw.img_rings().all(|rings| rings.underruns() == 0),
                    "{source_rate} Hz, reverse {reverse}, fine {fine}, coarse {coarse}, key {key}"
                );
                assert!(out.iter().all(|value| value.is_finite()));
                out
            };
            assert_same_frames(&capture(disk.clone()), &capture(ram.clone()));
        }
    }
}

#[test]
fn dw_img_live_loop_edits_keep_streamed_sound_and_cursor_aligned_with_ram() {
    use honeydew_audio::dw_sampler::IMG_SMOOTH;

    let path = long_flac("dw-img-loop-edits.flac", 3);
    let (ram, disk, _) = both(&path, &[0]);
    for reverse in [false, true] {
        let capture = |sample: Pcm| {
            let zone = Zone {
                root: 60,
                ..Zone::default()
            };
            let mut dw =
                DwSampler::new(RATE as f32, vec![DwZone { zone, sample }], Midi::default());
            dw.set_parameter(8, f32::from(reverse));
            dw.set_parameter(IMG_ENABLE, 1.0);
            dw.set_parameter(IMG_SHORT_LOOP, 1.0);
            dw.note_on(60, 1.0, 0.5);
            let mut audio = Vec::new();
            let mut cursors = Vec::new();
            // Start beyond the cached head, move the window with the source frozen, then resize
            // across ring capacity and finally below one analysis window (750 source frames).
            for (length, time, speed, smooth, blocks, frames) in [
                (0.375, 0.5, 0.5, 0.0, 26, 6000.0),
                (0.375, 0.3, 0.0, 0.4, 16, 6000.0),
                (0.625, 0.5, 1.0, 0.0, 26, 24_000.0),
                (0.0, 0.375, 0.5, 0.0, 10, 750.0),
            ] {
                dw.set_parameter(IMG_LOOP_LENGTH, length);
                dw.set_parameter(IMG_TIME, time);
                dw.set_parameter(IMG_SPEED, speed);
                dw.set_parameter(IMG_SMOOTH, smooth);
                for _ in 0..blocks {
                    let (mut left, mut right) = ([0.0; 256], [0.0; 256]);
                    dw.process(&mut left, &mut right, context());
                    audio.extend(left.into_iter().zip(right).flat_map(|(l, r)| [l, r]));
                    let cursor = ImgPlayback::read(dw.analysis()).unwrap();
                    let (start, end) = cursor.short_loop.unwrap();
                    assert!((start..end).contains(&cursor.position), "{cursor:?}");
                    assert!(((end - start) * 144_000.0 - frames).abs() < 0.1);
                    cursors.push(cursor);
                }
            }
            assert!(dw.img_rings().all(|r| r.underruns() == 0));
            (audio, cursors)
        };
        let (whole, expected) = capture(ram.clone());
        let (streamed, actual) = capture(disk.clone());
        assert_same(&streamed, &whole);
        assert_eq!(actual, expected);
    }
}
