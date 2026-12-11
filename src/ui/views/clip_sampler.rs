//! Lemon Sampler for playlist audio clips. Copies share settings within their channel; a fresh insertion has its own group.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use eframe::egui::{self, Area, Id, LayerId, Order, Rect, Sense, Vec2, pos2, vec2};
use lemon_sampler::{Shared, editor::Vals, params::SamplerParams};
use os_plugkit::embed;

use super::{AppCtx, Nav, Overlay, SongEdit};
use crate::icons::{IconId, draw_icon};
use crate::sample_cache::{self, SampleKey};
use crate::song::{ClipSampler, LaneKind};
use crate::ui::anim;
use crate::ui::buttons::filled_circle_button;
use crate::ui::preview::ClipKey;
use crate::ui::rack::lemon_card::{self, LemonCard};
use crate::ui::sample_row::clip_mut;

#[derive(Default)]
pub struct State {
    open: Option<Open>,
    card: LemonCard,
}

struct Open {
    // Drop the editor before its parameter storage.
    _editor: embed::EditorThread,
    audition: crate::clip_sampler::Audition,
    parent: embed::Parent,
    _slot: embed::Slot,
    params: Arc<SamplerParams>,
    shared: Arc<Shared>,
    vals: Vals,
    channel_id: i32,
    group: u64,
    source: Option<SampleKey>,
    saved: BTreeMap<String, f32>,
    model: BTreeMap<String, f32>,
    loaded_path: String,
    changed: bool,
}

fn values(vals: &Vals) -> BTreeMap<String, f32> {
    vals.ptrs
        .keys()
        .map(|id| (id.clone(), vals.actual(id)))
        .filter(|(id, value)| (*value - vals.default_norm(id)).abs() > 1e-6)
        .collect()
}

/// Applies one edit to the original and its copies, across the audio lanes of this channel.
fn apply(song: &mut crate::song::Song, key: ClipKey, group: u64, params: &BTreeMap<String, f32>) {
    let Some(channel) = song.channels.get_mut(key.channel) else {
        return;
    };
    for clip in channel
        .lanes
        .iter_mut()
        .filter(|l| l.kind == LaneKind::Audio)
        .flat_map(|l| &mut l.clips)
    {
        if let Some(settings) = &mut clip.file.lemon
            && settings.group == group
        {
            settings.params.clone_from(params);
        }
    }
}

fn refit(app: &mut AppCtx, key: ClipKey, group: u64) {
    let (bpm, bar) = (app.song.tempo_bpm, app.song.time_sig.bar_beats());
    let mut lengths = Vec::new();
    for clip in app.song.channels[key.channel]
        .lanes
        .iter_mut()
        .filter(|l| l.kind == LaneKind::Audio)
        .flat_map(|l| &mut l.clips)
    {
        if clip.file.lemon.as_ref().is_some_and(|s| s.group == group) {
            let Some(slot) = clip.file.sample.as_deref().cloned() else {
                continue;
            };
            if let Some((_, beats)) = lengths.iter().find(|(sample, _)| sample == &slot) {
                clip.file.source_len_beats = *beats;
                clip.fit_loop(bar);
            } else if crate::audio_engine::fit_audio_clip(clip, &app.audio.samples, bpm, bar)
                || clip.file.source_len_beats > 0.0
            {
                lengths.push((slot, clip.file.source_len_beats));
            }
        }
    }
}

pub fn show(state: &mut State, ui: &egui::Ui, app: &mut AppCtx, key: ClipKey) -> Option<Nav> {
    let Some(clip) = key.clip(app.song) else {
        return close(state, app);
    };
    let source = clip.file.sample.as_deref().and_then(SampleKey::of_slot);
    let group = clip.file.lemon.as_ref().map(|s| s.group);
    let model = clip.file.lemon.as_ref().map(|s| &s.params);
    let channel_id = app.song.channels[key.channel].id;
    let reload = state.open.as_ref().is_none_or(|o| {
        o.channel_id != channel_id
            || Some(o.group) != group
            || o.source != source
            || model != Some(&o.model)
    });
    if reload {
        closed(state, app);
        let clip = clip_mut(app.song, key)?;
        let settings = clip
            .file
            .lemon
            .get_or_insert_with(|| Box::new(ClipSampler::new()))
            .clone();
        let slot = clip.file.sample.as_deref().cloned();
        let params = crate::clip_sampler::parameters(&settings);
        let shared = Arc::new(Shared::default());
        shared.set_tempo(app.song.tempo_bpm);
        if let Some(slot) = &slot {
            let path = slot.file.path.as_ref().and_then(|p| app.files.resolve(p));
            *params
                .sample_path
                .write()
                .unwrap_or_else(|e| e.into_inner()) = path
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| slot.name.clone());
            let read = sample_cache::reader(app.files);
            app.audio.samples.load_slot(slot, &read);
            if let Some(data) = SampleKey::of_slot(slot).and_then(|k| app.audio.samples.get(&k)) {
                shared.load_memory_with_source(
                    crate::clip_sampler::sample(&data),
                    lemon_sampler::fx::Source {
                        file_loop: data.meta.loop_frames,
                        ..Default::default()
                    },
                    &params,
                );
            }
        }
        let vals = Vals::new(&params);
        let saved = values(&vals);
        let loaded_path = shared.loaded_path();
        static NEXT: AtomicU32 = AtomicU32::new(0x4000_0000);
        let parent = NEXT.fetch_add(1, Ordering::Relaxed) as embed::Parent;
        let slot = embed::Slot::default();
        let (w, h) = (lemon_sampler::view::EDITOR_W, lemon_sampler::view::EDITOR_H);
        let rect = lemon_card::fit(
            app.regions.screen.shrink2(vec2(app.cx.m.u(2.1), 0.0)),
            (w, h),
        );
        let scale = (rect.width() * ui.ctx().pixels_per_point() / w as f32).max(0.5);
        let editor = lemon_sampler::editor::open_embedded(
            parent,
            scale,
            params.clone(),
            shared.clone(),
            &slot,
        )?;
        let audition = crate::clip_sampler::audition(app.audio, params.clone(), shared.clone());
        state.open = Some(Open {
            _editor: editor,
            audition,
            parent,
            _slot: slot,
            params,
            shared,
            vals,
            channel_id,
            group: settings.group,
            source,
            saved,
            model: settings.params.clone(),
            loaded_path,
            changed: false,
        });
    }
    let ctx = ui.ctx().clone();
    if crate::ui::close_pressed(&ctx) && !lemon_card::dismiss(&state.card) {
        return close(state, app);
    }
    let (m, colors) = (app.cx.m, &app.cx.theme.colors);
    let (screen, bg) = (app.regions.screen, colors.background.to_color32());
    let id = Id::new("clip lemon sampler");
    crate::ui::backdrop(&ctx, id);
    ctx.layer_painter(LayerId::new(Order::Middle, id.with("backdrop")))
        .rect_filled(screen, 0.0, anim::dim(bg, anim::DIM_ALPHA));
    let disc = Rect::from_min_size(
        pos2(screen.right() - m.u(2.1), screen.top() + m.u(0.2)),
        Vec2::splat(m.u(1.5)),
    );
    let size = (lemon_sampler::view::EDITOR_W, lemon_sampler::view::EDITOR_H);
    let rect = lemon_card::fit(screen.shrink2(vec2(m.u(2.1), 0.0)), size);
    let open = state.open.as_mut()?;
    open.shared.set_tempo(app.song.tempo_bpm);
    let mut closed = false;
    Area::new(id)
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .constrain(false)
        .fade_in(false)
        .show(&ctx, |ui| {
            ui.allocate_exact_size(screen.size(), Sense::hover());
            lemon_card::show_embedded(ui, rect, open.parent, size, &mut state.card, m);
            let x = filled_circle_button(ui, id.with("close"), disc.center(), disc.width(), bg);
            draw_icon(
                ui.painter(),
                disc,
                IconId::Close,
                colors.text.to_color32(),
                0.7,
                m,
            );
            closed = x.clicked();
        });
    let now = values(&open.vals);
    if now != open.saved {
        apply(app.song, key, open.group, &now);
        open.model.clone_from(&now);
        open.saved = now;
        open.changed = true;
        app.edit = app.edit.max(Some(SongEdit::Audition));
    }
    // Desktop file dialogs load inside Lemon. Reflect their result in the project slots as well.
    let loaded = open.shared.loaded_path();
    if loaded != open.loaded_path {
        let clear = !open.shared.has_sample();
        let path = std::path::PathBuf::from(&loaded);
        let path = if clear || app.files.shorthand(&path).is_some() {
            Some(path)
        } else {
            app.files.keep_dropped(&egui::DroppedFile {
                path: Some(path),
                ..Default::default()
            })
        };
        let accepted = path.as_ref().is_some_and(|path| {
            clear
                || super::sample_picker::load_linked_clip_sample(
                    app.song,
                    key,
                    path,
                    app.files,
                    None,
                    &app.audio.samples,
                )
        });
        if accepted {
            for clip in app.song.channels[key.channel]
                .lanes
                .iter_mut()
                .filter(|l| l.kind == LaneKind::Audio)
                .flat_map(|l| &mut l.clips)
            {
                if clear
                    && clip
                        .file
                        .lemon
                        .as_ref()
                        .is_some_and(|s| s.group == open.group)
                {
                    clip.file.sample = None;
                }
            }
            open.source = key
                .clip(app.song)
                .and_then(|c| c.file.sample.as_deref())
                .and_then(SampleKey::of_slot);
            app.audio
                .samples
                .load_live(app.song, app.song, &sample_cache::reader(app.files));
            refit(app, key, open.group);
            app.song_edited(true);
        }
        open.loaded_path = loaded;
    }
    if open.changed && !ctx.input(|i| i.pointer.any_down()) {
        refit(app, key, open.group);
        app.song_edited(true);
        open.changed = false;
    }
    // Keep the editor's wave/effect calculations current after direct parameter edits.
    if open.shared.stale(&open.params) {
        open.shared.precompute_async(&open.params);
    }
    open.audition.refresh();
    if lemon_card::wants_file(&mut state.card) {
        return Some(Nav::Open(Overlay::ClipSamplerSamplePicker(key)));
    }
    if closed {
        return close(state, app);
    }
    None
}

/// Completes a drag when the editor closes or switches clips. Only values still present in the song are finalized:
/// an undo, a sample replacement or a deleted group must never receive the discarded editor's settings again.
pub fn closed(state: &mut State, app: &mut AppCtx) {
    let previous = std::mem::take(state);
    let Some(open) = previous.open.filter(|o| o.changed) else {
        return;
    };
    let key = app
        .song
        .channels
        .iter()
        .enumerate()
        .find_map(|(channel, ch)| {
            if ch.id != open.channel_id {
                return None;
            }
            ch.lanes.iter().enumerate().find_map(|(lane, track)| {
                if track.kind != LaneKind::Audio {
                    return None;
                }
                track.clips.iter().find_map(|clip| {
                    let settings = clip.file.lemon.as_ref()?;
                    (settings.group == open.group
                        && settings.params == open.model
                        && clip.file.sample.as_deref().and_then(SampleKey::of_slot) == open.source)
                        .then_some(ClipKey {
                            channel,
                            lane,
                            id: clip.id,
                        })
                })
            })
        });
    if let Some(key) = key {
        refit(app, key, open.group);
        app.song_edited(true);
    }
}

fn close(state: &mut State, app: &mut AppCtx) -> Option<Nav> {
    closed(state, app);
    Some(Nav::Close)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_link::AudioLink;
    use crate::flm::chunk::{ContentPath, ContentRoot};
    use crate::project_files::{ProjectFiles, mem::MemFiles};
    use crate::settings::Settings;
    use crate::song::{ChannelKind, SamplerSlot, Song};
    use crate::ui::UiCtx;
    use crate::ui::main_screen::Regions;
    use crate::ui::offscreen::{Offscreen, SCREEN};
    use crate::ui::views::SongEdit;
    use honeydew_audio::sample::SampleData;
    use lemon_sampler::view::{self, SampleView, Target, ViewState};

    struct Rig {
        screen: Offscreen,
        state: State,
        song: Song,
        audio: AudioLink,
        files: ProjectFiles,
        key: ClipKey,
        edits: Vec<Option<SongEdit>>,
        navs: Vec<Option<Nav>>,
    }

    impl Rig {
        fn new() -> Self {
            let mut song = Song::default();
            song.add_channel(ChannelKind::AudioClip);
            song.add_channel(ChannelKind::AudioClip);
            let mut slot = SamplerSlot {
                name: "Stereo loop".into(),
                ..SamplerSlot::default()
            };
            slot.file.path = Some(ContentPath::Shorthand {
                root: ContentRoot::User,
                relative: "My Samples/Stereo loop.wav".into(),
            });
            let original = song.channels[1].lanes[0].add_clip(0, 4.0);
            original.file.sample = Some(Box::new(slot.clone()));
            let original = original.clone();
            let mut copy = original.clone();
            copy.id = 2;
            copy.start_tick = 512;
            song.channels[1].lanes[0].clips.push(copy);
            song.channels[1].lanes[0].last_clip_id = 2;
            // A fresh insertion of precisely the same sample keeps its own settings.
            song.channels[1].lanes[0].add_clip(1024, 4.0).file.sample =
                Some(Box::new(slot.clone()));
            let lane = song.channels[1].add_lane(LaneKind::Audio);
            song.channels[1].lanes[lane].clips.push(original.clone());
            // Copying onto another channel does not share subsequent edits across channels.
            song.channels[2].lanes[0].clips.push(original);
            let mut audio = AudioLink::default();
            audio.samples.put(
                SampleKey::of_slot(&slot).unwrap(),
                Some(Arc::new(SampleData {
                    sample_rate: 44_100,
                    left: Arc::from([0.1, 0.2, 0.3, 0.4]),
                    right: Some(Arc::from([-0.4, -0.3, -0.2, -0.1])),
                    ..SampleData::default()
                })),
            );
            let mut rig = Self {
                screen: Offscreen::new(),
                state: State::default(),
                song,
                audio,
                files: ProjectFiles::with_provider(Box::new(MemFiles::default())),
                key: ClipKey {
                    channel: 1,
                    lane: 0,
                    id: 1,
                },
                edits: Vec::new(),
                navs: Vec::new(),
            };
            rig.frame(vec![]);
            rig.frame(vec![]);
            rig
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.run(|screen, paint| {
                screen.frame(events, paint);
            });
        }

        fn run(
            &mut self,
            input: impl FnOnce(&mut Offscreen, &mut dyn FnMut(&mut egui::Ui, &UiCtx)),
        ) {
            self.run_action(input, |state, ui, app, key| show(state, ui, app, key));
        }

        fn run_action(
            &mut self,
            input: impl FnOnce(&mut Offscreen, &mut dyn FnMut(&mut egui::Ui, &UiCtx)),
            mut action: impl FnMut(&mut State, &mut egui::Ui, &mut AppCtx, ClipKey) -> Option<Nav>,
        ) {
            let Self {
                screen,
                state,
                song,
                audio,
                files,
                key,
                edits,
                navs,
            } = self;
            input(screen, &mut |ui, cx| {
                let mut selected = key.channel;
                let mut app = AppCtx {
                    cx: *cx,
                    regions: Regions::new(SCREEN, cx.m),
                    song,
                    audio,
                    selected: &mut selected,
                    snapshot: None,
                    playing: false,
                    armed: false,
                    previewing: false,
                    middle_c_is_c4: false,
                    settings: &mut Settings::default(),
                    ghost_notes: true,
                    files,
                    edit: None,
                    answer: None,
                    covered: false,
                    playhead: None,
                    seek: None,
                    midi_devices: &[],
                    midi_rescan: false,
                };
                navs.push(action(state, ui, &mut app, *key));
                edits.push(app.edit);
            });
        }

        fn control(&self, target: Target) -> egui::Pos2 {
            // Use the real editor's hit regions, then drive it through the same pointer bridge as the app.
            let open = self.state.open.as_ref().unwrap();
            let mut canvas = os_ui::Canvas::new(view::W, view::H, 1.0).unwrap();
            let hits = view::paint(
                &mut canvas,
                &os_plugkit::palette(),
                &open.vals,
                &ViewState::default(),
                &SampleView {
                    sample: None,
                    path: "",
                    bits: 32,
                    spectrum: None,
                    tones: None,
                },
                "",
                false,
            );
            let hit = hits.iter().find(|h| h.t == target).unwrap();
            let rect = self
                .screen
                .ctx
                .read_response(Id::new(("lemon editor", open.parent)))
                .unwrap()
                .rect;
            let k = rect.width() / view::EDITOR_W as f32;
            rect.min
                + vec2(
                    hit.r.cx() - view::CROP_X as f32,
                    hit.r.cy() - view::CROP_Y as f32,
                ) * k
        }

        fn toggle(&mut self, id: &str) {
            let point = self.control(Target::Toggle(id.into()));
            self.run(|screen, paint| screen.click(point, paint));
        }

        fn duration_drag(&mut self) -> f64 {
            let at = self.control(Target::Knob("ts_time".into()));
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.frame(vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            self.frame(vec![egui::Event::PointerMoved(at + vec2(0.0, -120.0))]);
            let open = self.state.open.as_ref().unwrap();
            assert!(open.changed);
            assert_eq!(self.edits.last(), Some(&Some(SongEdit::Audition)));
            let beats =
                open.params.ts_seconds(self.song.tempo_bpm).unwrap() * self.song.tempo_bpm / 60.0;
            assert!(
                beats > 4.0,
                "the TIME drag grows the clip beyond its initial loop"
            );
            assert_eq!(
                self.key.clip(&self.song).unwrap().file.source_len_beats,
                0.0
            );
            beats
        }

        fn remove_overlay(&mut self) {
            self.run_action(
                |screen, paint| {
                    screen.frame(vec![], paint);
                },
                |state, ui, app, _| {
                    let mut slots = super::super::Slots {
                        clip_sampler: std::mem::take(state),
                        ..Default::default()
                    };
                    assert!(slots.overlays(&mut [], ui, app, false, |_| {}).is_empty());
                    *state = std::mem::take(&mut slots.clip_sampler);
                    None
                },
            );
        }
    }

    #[test]
    fn opening_a_clip_loads_its_actual_stereo_audio_and_defaults_to_resample() {
        let rig = Rig::new();
        let open = rig.state.open.as_ref().expect("Lemon Sampler opened");
        let sample = open.shared.whole().expect("the clip's sample is loaded");
        assert_eq!(sample.rate, 44_100);
        assert_eq!(sample.left, [0.1, 0.2, 0.3, 0.4]);
        assert_eq!(sample.right, [-0.4, -0.3, -0.2, -0.1]);
        assert_eq!(open.vals.actual("ts_mode"), 0.0, "Resample");
        assert!(
            open.params
                .sample_path
                .read()
                .unwrap()
                .ends_with("Stereo loop.wav")
        );
        assert!(
            rig.edits.iter().all(Option::is_none),
            "opening is not a song edit"
        );
    }

    #[test]
    fn an_editor_toggle_changes_copies_in_its_channel_but_keeps_new_insertions_independent() {
        let mut rig = Rig::new();
        rig.toggle("fx_reverse");
        let settings = |channel: usize, lane: usize, clip: usize| {
            rig.song.channels[channel].lanes[lane].clips[clip]
                .file
                .lemon
                .as_ref()
                .unwrap()
        };
        let original = settings(1, 0, 0);
        assert_eq!(original.params["fx_reverse"], 1.0);
        assert_eq!(settings(1, 0, 1), original, "a copy on the same track");
        assert_eq!(
            settings(1, 1, 0),
            original,
            "a copy on another audio track of this channel"
        );
        assert_ne!(settings(1, 0, 2).group, original.group);
        assert!(
            settings(1, 0, 2).params.is_empty(),
            "a new insertion of the same file"
        );
        assert_eq!(settings(2, 0, 0).group, original.group);
        assert!(
            settings(2, 0, 0).params.is_empty(),
            "a copy on another channel"
        );
        assert_eq!(rig.edits.last(), Some(&Some(SongEdit::Final)));
        // Opening a copy restores the edited controls, while a fresh insertion keeps its own defaults.
        rig.state = State::default();
        rig.key.lane = 1;
        rig.frame(vec![]);
        assert_eq!(
            rig.state.open.as_ref().unwrap().vals.actual("fx_reverse"),
            1.0
        );
        rig.key.lane = 0;
        rig.key.id = 3;
        rig.frame(vec![]);
        assert_eq!(
            rig.state.open.as_ref().unwrap().vals.actual("fx_reverse"),
            0.0
        );
        assert_eq!(rig.state.open.as_ref().unwrap().vals.actual("ts_mode"), 0.0);
    }

    #[test]
    fn undo_restores_the_controls_of_an_editor_that_stays_open() {
        let mut rig = Rig::new();
        let before = rig.song.clone();
        rig.toggle("fx_reverse");
        assert_eq!(
            rig.state.open.as_ref().unwrap().vals.actual("fx_reverse"),
            1.0
        );
        rig.song = before.clone();
        rig.frame(vec![]);
        assert_eq!(
            rig.state.open.as_ref().unwrap().vals.actual("fx_reverse"),
            0.0
        );
        assert_eq!(
            rig.song, before,
            "the old editor does not reapply the undone settings"
        );
        assert_eq!(rig.edits.last(), Some(&None));
    }

    #[test]
    fn escape_during_a_duration_drag_refits_copies_and_finishes_the_edit() {
        let mut rig = Rig::new();
        let beats = rig.duration_drag();
        rig.run_action(
            |screen, paint| {
                screen.frame(vec![], paint);
            },
            |state, ui, app, key| {
                crate::ui::hand_close(ui.ctx());
                show(state, ui, app, key)
            },
        );
        assert_eq!(rig.navs.last(), Some(&Some(Nav::Close)));
        assert!(rig.state.open.is_none());
        assert_eq!(rig.edits.last(), Some(&Some(SongEdit::Final)));
        for (lane, index) in [(0, 0), (0, 1), (1, 0)] {
            let clip = &rig.song.channels[1].lanes[lane].clips[index];
            assert!((clip.file.source_len_beats - beats).abs() < 1e-6);
            assert!(clip.loop_len_beats >= beats);
        }
        assert_eq!(
            rig.song.channels[1].lanes[0].clips[2].file.source_len_beats,
            0.0
        );
        assert_eq!(
            rig.song.channels[2].lanes[0].clips[0].file.source_len_beats,
            0.0
        );
    }

    #[test]
    fn navigation_removing_the_sampler_finishes_a_pending_duration_edit_once() {
        let mut rig = Rig::new();
        let beats = rig.duration_drag();
        rig.remove_overlay();
        assert!(rig.state.open.is_none());
        assert_eq!(rig.edits.last(), Some(&Some(SongEdit::Final)));
        assert!((rig.key.clip(&rig.song).unwrap().file.source_len_beats - beats).abs() < 1e-6);
        rig.remove_overlay();
        assert_eq!(rig.edits.last(), Some(&None), "the gesture finishes once");
    }

    #[test]
    fn removing_the_sampler_after_undo_discards_the_pending_drag() {
        let mut rig = Rig::new();
        let before = rig.song.clone();
        rig.duration_drag();
        rig.song = before.clone();
        rig.remove_overlay();
        assert!(rig.state.open.is_none());
        assert_eq!(
            rig.song, before,
            "closing never reapplies the undone settings or duration"
        );
        assert_eq!(rig.edits.last(), Some(&None));
    }
}
