//! Audio clip lanes: each clip's `CLSm` slot is one pad of its channel's own [`PadSampler`], so Mute and Solo stay
//! among that channel's clip slots. The clips' starts, loop repetitions, ends and envelope steps are prepared actions;
//! The seek rule relaunches the clips under the playhead.

use std::sync::Arc;

use honeydew_audio::drums::{
    DEFAULTS, LEVEL, MUTE, PAN, Pad, PadSampler, SAMPLE_START, SOLO, SPEED, level_gain,
    sample_start_seconds,
};
use honeydew_audio::mixer::OwnedStereoBuffer;
use honeydew_audio::sample::SampleData;
use honeydew_audio::sample_edit::speed_ratio;
use lemon_sampler::dsp;

use super::EngineError;
use super::prepare::{Action, ScheduledAction, automation_clip, beat_frame};
use crate::audio_bridge::playing_clips;
use crate::sample_cache::SampleCache;
use crate::song::{Channel, Clip, ClipSampler, Event, LaneKind, PPQ, SamplerSlot, Song};

/// The envelopes a clip plays: `env_param` 0, 1, 2 (file keys ±1, ±2, ±3) set the slot's Level, Pan and Speed, which
/// are slot params 0, 1, 2. Other envelopes are ignored.
const ENVELOPES: [i16; 3] = [0, 1, 2];

/// A channel's audio clips as the engine plays them.
pub(super) struct Clips {
    sampler: PadSampler,
    /// Lemon instances retain one independent voice engine per playlist occurrence, sharing the processed audio.
    lemon: Vec<Option<LemonPad>>,
    params: Vec<[f32; 11]>,
    bend: f64,
    /// Per pad, its clip's timing and envelopes, for the seek rule.
    spans: Vec<Span>,
    /// The channel's first lane is audio: the seek rule cuts its clip voices first.
    cut: bool,
}

struct Prepared {
    source: Arc<SampleData>,
    settings: ClipSampler,
    reverse: bool,
    tempo: f64,
    sample: Arc<os_engine::Sample>,
    looped: Option<(usize, usize)>,
    file_frames: f64,
    block: dsp::Block,
}

struct LemonPad {
    prepared: Arc<Prepared>,
    engine: dsp::Engine,
    overlap: bool,
    next_id: i32,
}

impl LemonPad {
    fn new(prepared: Arc<Prepared>, rate: f32, overlap: bool) -> Self {
        let mut engine = dsp::Engine::new(rate);
        engine.sample = Some(prepared.sample.clone());
        engine.looped = prepared.looped;
        engine.file_frames = prepared.file_frames;
        Self {
            prepared,
            engine,
            overlap,
            next_id: 0,
        }
    }

    fn hit(&mut self, offset: f64, params: &[f32; 11]) {
        if !self.overlap {
            self.engine.all_off();
        }
        let block = &self.prepared.block;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        // Lemon's velocity 100/128 is unity; native audio clips play at unity too.
        self.engine.note_on_id(60, 100.0 / 128.0, Some(id), block);
        let duration = self.prepared.source.frames() as f64
            / f64::from(self.prepared.source.sample_rate.max(1));
        let start = offset + sample_start_seconds(params[SAMPLE_START]);
        if duration > 0.0 && start > 0.0 {
            self.engine
                .start_later(id, (start / duration) as f32, block);
        }
    }

    fn same(&self, old: &Self) -> bool {
        let (a, b) = (&self.prepared, &old.prepared);
        Arc::ptr_eq(&a.source, &b.source)
            && a.settings == b.settings
            && a.reverse == b.reverse
            && a.tempo == b.tempo
            && self.overlap == old.overlap
    }
}

fn prepare_lemon(
    source: Arc<SampleData>,
    settings: &ClipSampler,
    reverse: bool,
    rate: u32,
    tempo: f64,
) -> Arc<Prepared> {
    let (built, mut block) = crate::clip_sampler::prepare(&source, settings, reverse, rate, tempo);
    // Playlist audio clips have no sampler `USE_LOOP` flag. Preserve loop metadata in the processed sample so its
    // frames still play in order, but do not sustain the sample's `smpl` region as Lemon Sampler does for held notes.
    block.loop_on = false;
    Arc::new(Prepared {
        file_frames: source.frames() as f64 * built.per_file_frame,
        source,
        settings: settings.clone(),
        reverse,
        tempo,
        sample: Arc::new(built.sample),
        looped: built.looped,
        block,
    })
}

struct Span {
    /// The clip's start and end (start + visible length), as frames.
    start: u64,
    end: u64,
    /// Its start, loop length and content offset (`CLHd`@16), in beats.
    start_beat: f64,
    loop_beats: f64,
    offset: f64,
    /// Per envelope, its steps (content tick, value) in tick order.
    envelopes: [Vec<(u32, f32)>; 3],
    /// Its slot's `STR1` mode is on (SYNC): the sample is stretched for the build's tempo.
    sync: bool,
    /// Its slot's Speed ratio, which scales the content offset into source time.
    speed: f64,
}

impl Clips {
    /// Adds one block of every clip slot into the channel's buffer, before its rack runs. `speed`: the live tempo over
    /// the build's, which a SYNC clip's sample is stretched for. It resamples by it, so it stays on the beat with the
    /// transport, its pitch moving with the tempo like tape (Honeydew change, #126); SYNC off plays at its native speed.
    pub fn render(&mut self, buffer: &mut OwnedStereoBuffer, speed: f64) {
        let soloed = self.params.iter().any(|p| p[SOLO] > 0.5);
        for (pad, span) in self.spans.iter().enumerate() {
            let rate = if span.sync { speed } else { 1.0 };
            if let Some(lemon) = &mut self.lemon[pad] {
                let params = &self.params[pad];
                let audible = params[MUTE] <= 0.5 && (!soloed || params[SOLO] > 0.5);
                let level = if audible {
                    level_gain(params[LEVEL])
                } else {
                    0.0
                };
                let pan = 2.0 * params[PAN] - 1.0;
                let gain = [level * (1.0 - pan.max(0.0)), level * (1.0 + pan.min(0.0))];
                let mut block = lemon.prepared.block;
                block.cents += 1200.0 * (speed_ratio(params[SPEED]) * self.bend * rate).log2();
                let time = dsp::Time {
                    tempo: lemon.prepared.tempo * speed,
                    ..dsp::Time::default()
                };
                // Bounded scratch, independent of a device callback's buffer size. The DSP advances even muted.
                let (mut left, mut right) = ([0.0; 512], [0.0; 512]);
                for (out_l, out_r) in buffer
                    .left
                    .chunks_mut(512)
                    .zip(buffer.right.chunks_mut(512))
                {
                    let n = out_l.len();
                    left[..n].fill(0.0);
                    right[..n].fill(0.0);
                    lemon.engine.begin(n, time);
                    lemon.engine.render(&mut left[..n], &mut right[..n], &block);
                    for ((l, r), (a, b)) in out_l.iter_mut().zip(out_r).zip(left.iter().zip(&right))
                    {
                        *l += a * gain[0];
                        *r += b * gain[1];
                    }
                    // Voice end notifications are unused here; drain them so playback stays bounded.
                    lemon.engine.take_ended().for_each(drop);
                }
            } else {
                self.sampler
                    .process_at(pad, &mut buffer.left, &mut buffer.right, rate);
            }
        }
    }

    pub fn hit(&mut self, pad: usize, offset: f64) {
        if let Some(Some(lemon)) = self.lemon.get_mut(pad) {
            lemon.hit(offset, &self.params[pad]);
        } else {
            self.sampler.hit_at(pad, 1.0, 0.5, 1.0, offset);
        }
    }

    pub fn fade(&mut self, pad: usize) {
        if let Some(Some(lemon)) = self.lemon.get_mut(pad) {
            lemon.engine.all_off();
        } else {
            self.sampler.fade(pad);
        }
    }

    /// A fade at the right edge would still mix frames outside the clip.
    pub fn end(&mut self, pad: usize) {
        if let Some(Some(lemon)) = self.lemon.get_mut(pad) {
            lemon.engine.reset();
        } else {
            self.sampler.reset_pad(pad);
        }
    }

    pub fn set_param(&mut self, pad: usize, index: usize, value: f32) {
        if value.is_finite() && (0.0..=1.0).contains(&value) {
            if let Some(param) = self.params.get_mut(pad).and_then(|p| p.get_mut(index)) {
                *param = value;
            }
            self.sampler.set_param(pad, index, value);
        }
    }

    pub fn set_bend(&mut self, value: f32) {
        self.sampler.set_bend(value);
        if value.is_finite() {
            self.bend = f64::from(4.0 * value.clamp(0.0, 1.0) - 2.0).exp2();
        }
    }

    pub fn reset(&mut self) {
        self.sampler.reset();
        for lemon in self.lemon.iter_mut().flatten() {
            lemon.engine.reset();
        }
    }

    pub fn all_notes_off(&mut self) {
        self.sampler.all_notes_off();
        for lemon in self.lemon.iter_mut().flatten() {
            lemon.engine.all_off();
        }
    }

    /// The seek rule at `frame`, song beat `beat`, while playing: on a channel whose first lane is audio every clip
    /// voice is cut; then each clip with start < frame < end relaunches from content beat
    /// c = ((beat − start) mod L) + offset (less L once if ≥ L), source time c·r·60/BPM with r the slot's Speed ratio
    /// (Honeydew change, PR #173: it used to leave r out, so the clip played other audio than its waveform shows),
    /// after its envelopes take the value of their last step strictly before c (none: the slot keeps its value). A
    /// clip starting at `frame` starts through its own action.
    pub fn relaunch(&mut self, frame: u64, beat: f64, tempo_bpm: f32) {
        if self.cut {
            self.reset();
        }
        for pad in 0..self.spans.len() {
            let span = &self.spans[pad];
            if !(span.start < frame && frame < span.end) {
                continue;
            }
            let mut c = (beat - span.start_beat).rem_euclid(span.loop_beats) + span.offset;
            if c >= span.loop_beats {
                c -= span.loop_beats;
            }
            let values: [Option<f32>; 3] = std::array::from_fn(|index| {
                let steps = &span.envelopes[index];
                let before = steps.partition_point(|&(pos, _)| f64::from(pos) < c * f64::from(PPQ));
                before
                    .checked_sub(1)
                    .and_then(|i| steps.get(i))
                    .map(|&(_, value)| value)
            });
            let source = c * span.speed * 60.0 / f64::from(tempo_bpm);
            for (index, value) in values.into_iter().enumerate() {
                if let Some(value) = value {
                    self.set_param(pad, index, value);
                }
            }
            self.hit(pad, source);
        }
    }

    /// Moves each clip's span to frame `at(frame)`: the frames of another tempo (an edit's engine taking these clips
    /// over at the song's new tempo).
    pub fn retime(&mut self, at: impl Fn(u64) -> u64) {
        for span in &mut self.spans {
            (span.start, span.end) = (at(span.start), at(span.end));
        }
    }

    /// These clips play the sample data `old` did, pad by pad, or none on both
    /// ([`honeydew_audio::drums::PadSample::same_data`]).
    pub fn same_samples(&self, old: &Clips) -> bool {
        let (a, b) = (&self.sampler, &old.sampler);
        a.pads() == b.pads()
            && self
                .lemon
                .iter()
                .zip(&old.lemon)
                .all(|(new, old)| match (new, old) {
                    (Some(new), Some(old)) => new.same(old),
                    (new, old) => new.is_none() && old.is_none(),
                })
            && (0..a.pads()).all(|pad| match (a.sample(pad), b.sample(pad)) {
                (Some(new), Some(old)) => new.same_data(old),
                (new, old) => new.is_none() && old.is_none(),
            })
    }

    /// Fast-fades every clip voice: Stop. Stop otherwise only releases notes, and a clip voice's release with
    /// The default EG R (τ 5.67 s) would play on for many seconds after Stop.
    pub fn fade_all(&mut self) {
        for pad in 0..self.sampler.pads() {
            self.fade(pad);
        }
    }
}

/// The clips of `channel`'s audio lanes that play a sample, in pad order: the unmuted ones with a loop
/// ([`playing_clips`]) and a `CLSm` slot.
fn clips(channel: &Channel) -> impl Iterator<Item = (&Clip, &SamplerSlot)> {
    let lanes = channel.lanes.iter().filter(|l| l.kind == LaneKind::Audio);
    lanes
        .flat_map(playing_clips)
        .filter_map(|clip| Some((clip, clip.file.sample.as_deref()?)))
}

/// Envelope `env_param` of `clip` as an automation clip of the same timing: its control points and the steps between
/// them.
fn envelope(clip: &Clip, env_param: i16) -> Result<Clip, EngineError> {
    let events = (clip.events.iter())
        .filter_map(|event| match *event {
            Event::Envelope {
                pos,
                env_param: k,
                value,
                control: true,
            } if k == env_param => Some(Event::Automation {
                pos,
                value,
                control: true,
            }),
            _ => None,
        })
        .collect();
    automation_clip(
        &Clip {
            events,
            ..clip.clone()
        },
        false,
    )
}

/// Each pass has a hit, its envelope steps and either a fade before the next pass or a stop at the visible end.
pub(super) fn plays_per_pass(clip: &Clip) -> Result<usize, EngineError> {
    let mut plays = 2;
    for env_param in ENVELOPES {
        plays += envelope(clip, env_param)?.events.len();
    }
    Ok(plays)
}

/// The clips of channel `channel`, `None` without any. A slot plays what `samples` holds for it, its `STR1` stretch
/// (the ratio while the mode, SYNC, is on) and pitch rendered once at load (`Refs::add_slot`, the pads' render). Its
/// params apply as on a pad, except the cut group and the beat offset; live notes never play it. The channel's Pitch
/// Bend bends it as it does the pads, 2^w (#59).
pub(super) fn build(
    song: &Song,
    channel: usize,
    sample_rate: f32,
    tempo_bpm: f32,
    samples: &SampleCache,
) -> Result<Option<Clips>, EngineError> {
    let channel = &song.channels[channel];
    let (mut pads, mut params, mut spans) = (Vec::new(), Vec::new(), Vec::new());
    let mut lemon = Vec::new();
    let mut prepared: Vec<Arc<Prepared>> = Vec::new();
    for (clip, slot) in clips(channel) {
        let file = &slot.file;
        let settings = clip
            .file
            .lemon
            .as_deref()
            .filter(|s| !crate::clip_sampler::is_default(s));
        let lemon_pad = settings.zip(samples.slot(slot)).map(|(settings, source)| {
            let same = |p: &&Arc<Prepared>| {
                p.settings == *settings
                    && p.reverse == file.reverse
                    && Arc::ptr_eq(&p.source, &source)
            };
            let data = if let Some(data) = prepared.iter().find(same) {
                data.clone()
            } else {
                let data = prepare_lemon(
                    source,
                    settings,
                    file.reverse,
                    sample_rate as u32,
                    f64::from(tempo_bpm),
                );
                prepared.push(data.clone());
                data
            };
            LemonPad::new(data, sample_rate, file.overlapping_voices)
        });
        pads.push(Pad {
            sample: if lemon_pad.is_some() {
                None
            } else {
                samples.pad_sample(slot)
            },
            params: DEFAULTS,
            note: None,
            reverse: file.reverse,
            cut_group: 0,
            overlap: file.overlapping_voices,
        });
        lemon.push(lemon_pad);
        params.push(std::array::from_fn(|i| {
            let value = slot.params[i];
            if value.is_finite() && (0.0..=1.0).contains(&value) {
                value
            } else {
                DEFAULTS[i]
            }
        }));
        let start_beat = f64::from(clip.start_tick) / f64::from(PPQ);
        let end_beat = start_beat + clip.visible_ticks() / f64::from(PPQ);
        let mut envelopes: [Vec<(u32, f32)>; 3] = Default::default();
        for (steps, env_param) in envelopes.iter_mut().zip(ENVELOPES) {
            *steps = (envelope(clip, env_param)?.events.iter())
                .filter_map(|event| match *event {
                    Event::Automation { pos, value, .. } => Some((pos, value)),
                    _ => None,
                })
                .collect();
        }
        spans.push(Span {
            start: beat_frame(start_beat, sample_rate, tempo_bpm)?,
            end: beat_frame(end_beat, sample_rate, tempo_bpm)?,
            start_beat,
            loop_beats: clip.loop_len_beats,
            offset: clip.offset_beats,
            envelopes,
            sync: slot.file.stretch_mode != 0,
            speed: speed_ratio(slot.params[SPEED]),
        });
    }
    if pads.is_empty() {
        return Ok(None);
    }
    // The slots' own params through the sampler's checked write, as the pads' (a hostile value never reaches a voice).
    let mut sampler = PadSampler::new(pads, sample_rate);
    for (pad, params) in params.iter().enumerate() {
        for (index, &value) in params.iter().enumerate() {
            sampler.set_param(pad, index, value);
        }
    }
    Ok(Some(Clips {
        sampler,
        lemon,
        params,
        bend: 1.0,
        spans,
        cut: channel
            .lanes
            .first()
            .is_some_and(|l| l.kind == LaneKind::Audio),
    }))
}

/// `CLHd`@28, an audio clip's source length in beats: S = BPM × frames / (rate × 60 × the Speed ratio), with `frames`
/// and `rate` those of the sample after the load-time stretch and pitch, and the Speed ratio
/// 2^(trunc(48·Speed − 24)/12).
pub fn source_beats(frames: usize, rate: u32, speed: f32, bpm: f64) -> f64 {
    bpm * frames as f64 / (f64::from(rate) * 60.0 * speed_ratio(speed))
}

/// Recomputes `clip`'s `CLHd`@28 ([`source_beats`]) and @8 ([`Clip::fit_loop`] with `b` beats a bar) from its slot's
/// sample as the engine renders it. Call it when the clip updates (a new sample, Speed, `STR1` pitch or SYNC, a tempo
/// change), once `samples` has loaded the song; a stored value is not kept. True when either changed. Without a
/// `CLSm` slot, a loaded sample or a finite positive length, nothing changes.
pub fn fit_audio_clip(clip: &mut Clip, samples: &SampleCache, bpm: f64, b: u32) -> bool {
    let Some(slot) = clip.file.sample.as_deref() else {
        return false;
    };
    let Some(sample) = samples.pad_sample(slot) else {
        return false;
    };
    let beats = if let Some(settings) = clip
        .file
        .lemon
        .as_deref()
        .filter(|s| !crate::clip_sampler::is_default(s))
        && let Some(source) = samples.slot(slot)
    {
        let prepared = prepare_lemon(
            source,
            settings,
            slot.file.reverse,
            sample.sample_rate(),
            bpm,
        );
        let seconds = crate::clip_sampler::duration(
            prepared.sample.frames(),
            prepared.sample.rate,
            &prepared.block,
        );
        seconds * bpm / (60.0 * speed_ratio(slot.params[SPEED]))
    } else {
        source_beats(
            sample.frames(),
            sample.sample_rate(),
            slot.params[SPEED],
            bpm,
        )
    };
    if !(beats.is_finite() && beats > 0.0) {
        return false;
    }
    let before = (clip.file.source_len_beats, clip.loop_len_beats);
    clip.file.source_len_beats = beats;
    clip.fit_loop(b);
    before != (clip.file.source_len_beats, clip.loop_len_beats)
}

/// The actions of `channel`'s audio clips, pad by pad as [`build`] numbers them:
/// - at the start, a hit from source time offset·r·60/BPM, r the slot's Speed ratio (vel 1, centred; Honeydew change,
///   PR #173: it used to leave r out, see [`Clips::relaunch`]);
/// - at start − offset + n·L (n ≥ 1) inside [start, end), a fade then a hit from source time 0;
/// - at the visible end, stop just this clip's voices;
/// - each envelope step, repeated with the content loop inside the visible length.
pub(super) fn actions(
    song: &Song,
    channel: usize,
    sample_rate: f32,
    tempo_bpm: f32,
    actions: &mut Vec<ScheduledAction>,
) -> Result<(), EngineError> {
    let ppq = f64::from(PPQ);
    for (pad, (clip, slot)) in clips(&song.channels[channel]).enumerate() {
        let mut push = |beat: f64, action| -> Result<(), EngineError> {
            let frame = beat_frame(beat, sample_rate, tempo_bpm)?;
            actions.push(ScheduledAction {
                frame,
                channel,
                action,
            });
            Ok(())
        };
        let (start, lp, offset) = (
            f64::from(clip.start_tick) / ppq,
            clip.loop_len_beats,
            clip.offset_beats,
        );
        let end = start + clip.visible_ticks() / ppq;
        push(
            start,
            Action::ClipHit {
                pad,
                offset: offset * speed_ratio(slot.params[SPEED]) * 60.0 / f64::from(tempo_bpm),
            },
        )?;
        // At most one repetition a loop pass; `plays` bounded the passes.
        let (first, passes) = ((offset / lp).ceil().max(1.0), (end - start) / lp + 1.0);
        for n in 0..passes as u64 {
            let at = start - offset + (first + n as f64) * lp;
            if at >= end {
                break;
            }
            if at >= start {
                push(at, Action::ClipFade { pad })?;
                push(at, Action::ClipHit { pad, offset: 0.0 })?;
            }
        }
        push(end, Action::ClipEnd { pad })?;
        for (index, env_param) in ENVELOPES.into_iter().enumerate() {
            let steps = envelope(clip, env_param)?;
            for (tick, event) in steps.events_in_song_range(0, u64::MAX) {
                if let Event::Automation { value, .. } = *event {
                    let action = Action::ClipParam { pad, index, value };
                    push(tick as f64 / ppq, action)?;
                }
            }
        }
    }
    Ok(())
}
