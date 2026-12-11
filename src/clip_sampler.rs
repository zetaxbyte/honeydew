//! Lemon Sampler settings shared by the playlist editor and audio clip playback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use honeydew_audio::device::AudioCommand;
use honeydew_audio::sample::SampleData;
use lemon_sampler::editor::Vals;
use lemon_sampler::params::SamplerParams;
use lemon_sampler::{Shared, dsp, fx};

use crate::song::ClipSampler;

/// A fresh sampler with a clip's saved normalized values. Unknown and invalid values are ignored.
/// Restored values belong to the parameter atomics, so realtime reads remain stable while other editors are busy.
pub fn parameters(settings: &ClipSampler) -> Arc<SamplerParams> {
    let params = Arc::new(SamplerParams::default());
    let values = Vals::new(&params);
    for (id, &value) in &settings.params {
        if value.is_finite()
            && (0.0..=1.0).contains(&value)
            && let Some(&ptr) = values.ptrs.get(id)
        {
            // SAFETY: the pointers came from `params`, whose Arc owns them throughout this write.
            unsafe { ptr.set_normalized_value(value) };
        }
    }
    params
}

/// An untouched sampler uses the existing native clip player, preserving its envelopes and exact fade behavior.
/// Compare values as well as map presence, so older projects containing explicit defaults use the same path.
pub fn is_default(settings: &ClipSampler) -> bool {
    if settings.params.is_empty() {
        return true;
    }
    let params = SamplerParams::default();
    let values = Vals::new(&params);
    settings.params.iter().all(|(id, value)| {
        !values.ptrs.contains_key(id)
            || !value.is_finite()
            || !(0.0..=1.0).contains(value)
            || (*value - values.default_norm(id)).abs() <= 1e-6
    })
}

/// The same decoded audio in Lemon's stereo format. Call on the app/build thread.
pub fn sample(data: &SampleData) -> Arc<os_engine::Sample> {
    Arc::new(os_engine::Sample {
        rate: data.sample_rate,
        left: data.left.to_vec(),
        right: data.right.as_deref().unwrap_or(&data.left).to_vec(),
    })
}

/// The processed sample and voice settings shared by audio playback and the playlist's waveform. The slot's
/// reverse runs before Lemon's start, length and effects, so a crop selects the same part of the sounding sample.
/// Allocates and processes on the app/build thread.
pub fn prepare(
    source: &SampleData,
    settings: &ClipSampler,
    reverse: bool,
    rate: u32,
    tempo: f64,
) -> (fx::Built, dsp::Block) {
    let params = parameters(settings);
    let mut raw = sample(source);
    if reverse {
        let sample = Arc::make_mut(&mut raw);
        sample.left.reverse();
        sample.right.reverse();
    }
    let source_info = fx::Source {
        file_loop: source.meta.loop_frames,
        ..fx::Source::default()
    };
    let built = fx::build(&raw, &source_info, &params.fx_key(tempo, rate));
    (built, lemon_sampler::block(&params, tempo, 0.0))
}

/// Seconds a processed sample lasts when the playlist plays note 60, before its slot Speed. Resample changes
/// duration with root note and fine tuning; realtime stretching preserves duration while those change the pitch.
pub fn duration(frames: usize, rate: u32, block: &dsp::Block) -> f64 {
    let seconds = frames as f64 / f64::from(rate.max(1));
    let seconds = block.ts_time.unwrap_or(seconds * block.ts_ratio);
    let pitch = if block.realtime {
        1.0
    } else {
        2.0f64.powf((f64::from(60 - block.root) * 100.0 + block.cents) / 1200.0)
    };
    seconds / pitch
}

/// The sampler editor's audition connection. Dropping it stops the sound, including held and looping notes.
pub struct Audition {
    source: Arc<SamplerAudition>,
}

struct SamplerAudition {
    active: AtomicBool,
    params: Arc<SamplerParams>,
    shared: Arc<Shared>,
    audio: Mutex<AuditionAudio>,
}

struct AuditionAudio {
    engine: dsp::Engine,
    serial: Option<u64>,
    version: Option<u64>,
}

/// Connects Lemon's own keyboard/waveform preview queue to the existing audio output. Samples are prepared by
/// `Shared` as usual; the audition renders voices live, for their natural length, even with the transport stopped.
pub fn audition(
    audio: &mut crate::audio_link::AudioLink,
    params: Arc<SamplerParams>,
    shared: Arc<Shared>,
) -> Audition {
    let rate = audio.sample_rate().unwrap_or(44_100);
    shared.set_rate(rate);
    let mut engine = dsp::Engine::new(rate as f32);
    engine.set_levels(
        std::f32::consts::SQRT_2 * crate::audio_engine::preview::GAIN,
        0.0,
    );
    let audition = Audition {
        source: Arc::new(SamplerAudition {
            active: AtomicBool::new(true),
            params,
            shared,
            audio: Mutex::new(AuditionAudio {
                engine,
                serial: None,
                version: None,
            }),
        }),
    };
    audition.refresh();
    audio.send(AudioCommand::Audition(Some(audition.source.clone())));
    audition
}

impl Audition {
    /// Called by the editor each frame. Processed audio changes hands here, so replacing a large sample never
    /// deallocates its previous frames in an audio callback. Busy editor/audio locks wait until the next frame.
    pub fn refresh(&self) {
        let Ok(processed) = self.source.shared.processed.try_lock() else {
            return;
        };
        let Ok(mut audio) = self.source.audio.try_lock() else {
            return;
        };
        if let Some(processed) = processed.as_ref() {
            if audio.serial != Some(processed.serial) {
                if audio.version != Some(processed.version)
                    || processed.sample.is_none() && processed.disk.is_none()
                {
                    audio.engine.reset();
                }
                audio.version = Some(processed.version);
                audio.serial = Some(processed.serial);
                audio.engine.sample = processed.sample.clone();
                audio.engine.set_disk(processed.disk.clone());
                audio.engine.looped = processed.looped;
                audio.engine.file_frames = processed.file_frames;
            }
        } else {
            audio.serial = None;
            audio.version = None;
            audio.engine.reset();
            audio.engine.sample = None;
            audio.engine.set_disk(None);
        }
    }
}

impl Drop for Audition {
    fn drop(&mut self) {
        self.source.active.store(false, Ordering::Release);
        for keys in &self.source.shared.sounding {
            keys.store(0, Ordering::Relaxed);
        }
    }
}

impl honeydew_audio::device::Audition for SamplerAudition {
    fn render(
        &self,
        left: &mut [f32],
        right: &mut [f32],
        context: honeydew_audio::ProcessContext,
    ) -> bool {
        if !self.active.load(Ordering::Acquire) {
            for keys in &self.shared.sounding {
                keys.store(0, Ordering::Relaxed);
            }
            return false;
        }
        let Ok(mut audio) = self.audio.try_lock() else {
            return true;
        };
        let tempo = self.shared.tempo();
        let block = lemon_sampler::block(&self.params, tempo, 0.0);
        let engine = &mut audio.engine;
        engine.set_rate(context.sample_rate);
        engine.begin(
            left.len(),
            dsp::Time {
                tempo,
                ..dsp::Time::default()
            },
        );
        if let Ok(mut notes) = self.shared.previews.try_lock() {
            for (key, velocity, on) in notes.drain(..) {
                if on {
                    engine.note_on(key, velocity, &block);
                } else {
                    engine.note_off(key, &block);
                }
            }
        }
        engine.render(left, right, &block);
        engine.take_ended().for_each(drop);
        let mut sounding = [0u64; 3];
        for key in engine.sounding() {
            let key = usize::from(key);
            sounding[key / 64] |= 1 << (key % 64);
        }
        for (to, keys) in self.shared.sounding.iter().zip(sounding) {
            to.store(keys, Ordering::Relaxed);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use honeydew_audio::device::AudioRenderer;

    #[test]
    fn playlist_processing_crops_after_the_slot_reverse_and_leaves_the_source_unchanged() {
        let source = SampleData {
            sample_rate: 8000,
            left: (0..4000).map(|i| i as f32 / 8000.0).collect(),
            ..Default::default()
        };
        let mut settings = ClipSampler::new();
        settings.params.insert("fx_start".into(), 0.25);
        settings.params.insert("fx_length".into(), 0.5);
        let (built, _) = prepare(&source, &settings, true, 8000, 120.0);
        assert_eq!(built.sample.frames(), 1501);
        // Between the cut's declicked edges, frames are the reversed source from frame 1000 onward.
        for i in [100, 750, 1400] {
            let expected = source.left[3999 - (1000 + i)];
            assert_eq!(built.sample.left[i], expected);
            assert_eq!(built.sample.right[i], expected);
        }
        assert_eq!(source.frames(), 4000);
        assert_eq!((source.left[0], source.left[3999]), (0.0, 3999.0 / 8000.0));
        assert!(source.right.is_none());
    }

    #[test]
    fn playlist_processing_applies_the_samplers_fades_and_reverse() {
        let source = SampleData {
            sample_rate: 8000,
            left: (0..4096).map(|i| 0.25 + i as f32 / 16_380.0).collect(),
            ..Default::default()
        };
        let mut settings = ClipSampler::new();
        // At this knob position the quick fade spans the sample's whole length.
        settings.params.insert("fx_in".into(), 0.25);
        let (faded, _) = prepare(&source, &settings, false, 8000, 120.0);
        assert_eq!(faded.sample.left[0], 0.0);
        assert_eq!(faded.sample.left[4095], 0.5);
        assert!(faded.sample.left[2048] > 0.18 && faded.sample.left[2048] < 0.20);
        // The two reversals cancel before the fade is applied, preserving its direction.
        settings.params.insert("fx_reverse".into(), 1.0);
        let (both_reversed, _) = prepare(&source, &settings, true, 8000, 120.0);
        assert_eq!(faded.sample, both_reversed.sample);
    }

    #[test]
    fn playlist_duration_tracks_time_multiplier_root_and_fine_without_retuning_realtime_stretch() {
        let mut block = dsp::Block {
            ts_ratio: 2.0,
            root: 72,
            cents: 100.0,
            ..Default::default()
        };
        // A 2-second file at 200% lasts four seconds; playing 11 semitones below its root slows it further.
        let pitch_length = 2.0f64.powf(11.0 / 12.0);
        assert!((duration(16_000, 8000, &block) - 4.0 * pitch_length).abs() < 1e-12);
        block.ts_time = Some(3.0);
        assert!((duration(16_000, 8000, &block) - 3.0 * pitch_length).abs() < 1e-12);
        block.realtime = true;
        assert_eq!(duration(16_000, 8000, &block), 3.0);
    }

    #[test]
    fn restored_and_standalone_edited_values_are_stored_in_the_parameter_atomics() {
        let mut settings = ClipSampler::new();
        settings.params.insert("loop_start".into(), 0.1);
        settings.params.insert("loop_end".into(), 0.8);
        let params = parameters(&settings);
        let values = Vals::new(&params);
        for (id, expected) in &settings.params {
            // Read the backing value, bypassing Lemon's nonblocking pending-editor overlay. This is the value
            // realtime reads fall back to while another editor holds the global overlay lock.
            let actual = unsafe { values.ptrs[id].unmodulated_normalized_value() };
            assert!(
                (actual - expected).abs() < 1e-6,
                "restored {id}: {actual}, expected {expected}"
            );
        }
        let mut editor =
            lemon_sampler::editor::Logic::new(params.clone(), Arc::new(Shared::default()), None);
        editor.edit("fx_reverse", 1.0);
        assert_eq!(
            unsafe { values.ptrs["fx_reverse"].unmodulated_normalized_value() },
            1.0
        );
        editor.edit("loop_start", 0.25);
        assert_eq!(
            unsafe { values.ptrs["loop_start"].unmodulated_normalized_value() },
            0.25
        );
    }

    fn open() -> (
        crate::audio_link::AudioLink,
        Audition,
        Arc<Shared>,
        crate::audio_engine::SongAudioEngine,
    ) {
        let mut audio = crate::audio_link::AudioLink::default();
        let mut settings = ClipSampler::new();
        settings.params.insert("loop_start".into(), 0.1);
        settings.params.insert("loop_end".into(), 0.8);
        let params = parameters(&settings);
        let shared = Arc::new(Shared::default());
        shared.load_memory(
            Arc::new(os_engine::Sample {
                rate: 44_100,
                left: vec![0.5; 4096],
                right: vec![0.5; 4096],
            }),
            &params,
        );
        let guard = audition(&mut audio, params, shared.clone());
        let mut engine =
            crate::audio_engine::SongAudioEngine::new(&crate::song::Song::default(), 44_100.0)
                .unwrap();
        engine.audition(Some(guard.source.clone()));
        (audio, guard, shared, engine)
    }

    fn render(engine: &mut crate::audio_engine::SongAudioEngine, frames: usize) -> Vec<f32> {
        let mut output = vec![0.0; frames * 2];
        engine.render(&mut output, 2);
        output
    }

    #[test]
    fn sampler_audition_plays_and_releases_editor_keys_while_the_song_is_stopped() {
        let (_audio, _guard, shared, mut engine) = open();
        shared
            .previews
            .lock()
            .unwrap()
            .push((60, 100.0 / 128.0, true));
        let output = render(&mut engine, 8000);
        assert!(
            output[12_000..].iter().any(|s| *s > 0.1),
            "the loop keeps playing beyond the sample's length"
        );
        assert!(shared.sounding[0].load(Ordering::Relaxed) & (1 << 60) != 0);
        shared.previews.lock().unwrap().push((60, 0.0, false));
        let output = render(&mut engine, 2000);
        assert!(
            output[2000..].iter().all(|s| s.abs() < 1e-6),
            "key up releases the loop"
        );
        assert_eq!(shared.sounding[0].load(Ordering::Relaxed), 0);
    }

    #[test]
    fn sampler_audition_survives_song_rebuilds_and_stops_when_the_editor_closes() {
        let (mut audio, guard, shared, mut old) = open();
        let weak = Arc::downgrade(&guard.source);
        shared
            .previews
            .lock()
            .unwrap()
            .push((60, 100.0 / 128.0, true));
        assert!(render(&mut old, 1000).iter().any(|s| *s > 0.1));
        let mut new =
            crate::audio_engine::SongAudioEngine::new(&crate::song::Song::default(), 44_100.0)
                .unwrap();
        new.take_over(&mut old);
        assert!(
            render(&mut new, 1000).iter().any(|s| *s > 0.1),
            "the held audition survives a rebuild"
        );
        drop(guard);
        assert!(
            render(&mut new, 1000).iter().all(|s| *s == 0.0),
            "closing silences a held key"
        );
        audio.poll();
        assert!(
            weak.upgrade().is_none(),
            "audition storage is released after the callback lets go"
        );
    }

    #[test]
    fn sampler_audition_skips_busy_editor_state_without_losing_a_note() {
        let (_audio, guard, shared, mut engine) = open();
        shared
            .previews
            .lock()
            .unwrap()
            .push((60, 100.0 / 128.0, true));
        let busy = guard.source.audio.lock().unwrap();
        assert!(render(&mut engine, 1000).iter().all(|s| *s == 0.0));
        drop(busy);
        assert!(
            render(&mut engine, 1000).iter().any(|s| *s > 0.1),
            "the queued note plays once the editor lets go"
        );
    }

    #[test]
    fn clearing_the_audition_sample_stops_a_held_loop() {
        let (_audio, guard, shared, mut engine) = open();
        shared
            .previews
            .lock()
            .unwrap()
            .push((60, 100.0 / 128.0, true));
        assert!(render(&mut engine, 1000).iter().any(|s| *s > 0.1));
        shared.clear(&guard.source.params);
        guard.refresh();
        assert!(render(&mut engine, 1000).iter().all(|s| *s == 0.0));
        assert_eq!(shared.sounding[0].load(Ordering::Relaxed), 0);
    }
}
