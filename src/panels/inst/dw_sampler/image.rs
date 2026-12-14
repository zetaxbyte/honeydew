//! The IMG source display. Native previews use one bounded worker queue; replacing a source drops its result
//! owner and cancels obsolete work. The panel never reads disk or performs a transform during native painting.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use eframe::egui::{
    Align2, Color32, ColorImage, Id, Pos2, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui,
    pos2, vec2,
};
use honeydew_audio::dw_sampler::{
    IMG_ENABLE, IMG_LOOP_LENGTH, IMG_SHORT_LOOP, IMG_TIME, ImgPlayback, img_loop_range,
    img_loop_seconds,
};
use honeydew_audio::dwp::{Cstm, Zone};
use honeydew_audio::sample::SampleData;
use honeydew_audio::sample_image::{self, HEIGHT, Image, WIDTH};
use honeydew_audio::stream::{Pcm, Streamed};

use crate::audio_engine::samples::{dw_path, dw_program, sampler_zones, stand_in};
use crate::flm::chunk::ContentPath;
use crate::metrics::FontSize;
use crate::panels::{PanelState, build::*};
use crate::sample_cache::{SampleCache, SampleKey};
use crate::ui::{UiCtx, widgets};

pub(super) const DISPLAY: u32 = 60000;
const TIME: usize = IMG_TIME;
const HOLD_SECONDS: f64 = 0.25;

/// The live, temporary source Time under a long press. Read after drawing the rack in the same frame; a hidden
/// or minimized panel cannot leave a stale audition running. This never consumes the value, so extra egui passes
/// in the same frame agree. The app owns the corresponding note and releases it when this returns `None`.
pub(crate) fn held_time(ui: &Ui, module: &ModuleInstance) -> Option<f32> {
    if module.type_id != 1
        || module.minimized
        || module.params.get(IMG_ENABLE).is_some_and(|&v| v < 0.5)
        || ui.input(crate::ui::focus_lost)
    {
        return None;
    }
    ui.data(|d| d.get_temp::<View>(image_id(ui, module).with("view")))
        .filter(|v| v.frame == ui.ctx().cumulative_frame_nr())
        .and_then(|v| v.held_time)
}

fn image_id(ui: &Ui, module: &ModuleInstance) -> Id {
    ui.id().with(("dw source image", module.instance_id))
}

#[derive(Clone)]
enum SourceRef {
    Ram(Weak<SampleData>),
    Disk(Weak<Streamed>),
}

impl SourceRef {
    fn of(pcm: &Pcm) -> Self {
        match pcm {
            Pcm::Ram(data) => Self::Ram(Arc::downgrade(data)),
            Pcm::Disk(data) => Self::Disk(Arc::downgrade(data)),
        }
    }

    fn live(&self) -> bool {
        match self {
            Self::Ram(data) => data.strong_count() > 0,
            Self::Disk(data) => data.strong_count() > 0,
        }
    }

    fn pcm(&self) -> Option<Pcm> {
        match self {
            Self::Ram(data) => data.upgrade().map(Pcm::Ram),
            Self::Disk(data) => data.upgrade().map(Pcm::Disk),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SourceId {
    pointer: usize,
    start: usize,
    end: usize,
    zone: usize,
}

enum Load {
    Waiting,
    Pending,
    Ready(Arc<Image>),
    Failed,
}

#[derive(Clone)]
struct Detail {
    range: std::ops::Range<usize>,
    load: Arc<Mutex<Load>>,
}

#[derive(Clone)]
struct Refined {
    range: std::ops::Range<usize>,
    image: Arc<Image>,
    texture: Option<(TextureHandle, bool, usize)>,
}

#[derive(Clone)]
struct Posted {
    source: SourceRef,
    identity: SourceId,
    label: String,
    sample_rate: u32,
    load: Arc<Mutex<Load>>,
    texture: Option<(TextureHandle, bool, usize)>,
    detail: Option<Detail>,
    refined: Option<Refined>,
}

impl Posted {
    fn source_range(&self) -> std::ops::Range<usize> {
        self.identity.start..self.identity.end
    }

    /// Keep the overview for immediate finger feedback; replace its pixels with a fresh analysis of the visible
    /// PCM after the worker catches up. Replacing a request cancels obsolete work without holding the source alive.
    fn refine(&mut self, ctx: &eframe::egui::Context, view: &View) {
        if view.uv.width() >= 1.0 {
            self.detail = None;
            return;
        }
        let range = view.source_range(self.source_range());
        if self.detail.as_ref().is_none_or(|d| d.range != range) {
            self.detail = Some(Detail {
                range,
                load: Arc::new(Mutex::new(Load::Waiting)),
            });
        }
        let detail = self.detail.as_ref().unwrap();
        let waiting = matches!(
            *detail.load.lock().unwrap_or_else(PoisonError::into_inner),
            Load::Waiting
        );
        if waiting && let Some(pcm) = self.source.pcm() {
            submit(
                ctx,
                pcm,
                self.source_range(),
                detail.range.clone(),
                &detail.load,
            );
        }
        if let Load::Ready(image) = &*detail.load.lock().unwrap_or_else(PoisonError::into_inner)
            && self
                .refined
                .as_ref()
                .is_none_or(|r| !Arc::ptr_eq(&r.image, image))
        {
            self.refined = Some(Refined {
                range: detail.range.clone(),
                image: image.clone(),
                texture: None,
            });
        }
    }
}

/// Deterministically chooses a representative zone: middle C at velocity 100 if covered, otherwise the nearest
/// key/velocity region, then the closest root key. It is a source overview, independent of the currently held notes.
fn representative(zones: &[(Zone, Pcm)]) -> Option<usize> {
    let distance = |v: u8, low: u8, high: u8| {
        if v < low {
            low - v
        } else {
            v.saturating_sub(high)
        }
    };
    zones
        .iter()
        .enumerate()
        .min_by_key(|(_, (zone, _))| {
            (
                distance(60, zone.key_low, zone.key_high),
                distance(100, zone.vel_low, zone.vel_high),
                zone.root.abs_diff(60),
            )
        })
        .map(|(index, _)| index)
}

fn path_name(path: &ContentPath) -> String {
    let path = match path {
        ContentPath::Shorthand { relative, .. } => relative,
        ContentPath::Plain(path) => path,
    };
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

fn key_name(key: &SampleKey) -> String {
    match key {
        SampleKey::File(path) => path_name(path),
        SampleKey::Embedded(path, _) => path_name(path),
        SampleKey::Builtin(path) => path.rsplit('/').next().unwrap_or(path).to_owned(),
    }
}

/// Names the actual resolved PCM, including an embedded zone or the stand-in program, rather than assuming the
/// program path itself is audio.
fn source_label(
    module: &ModuleInstance,
    samples: &SampleCache,
    pcm: &Pcm,
    zone: usize,
    count: usize,
) -> String {
    let cstm = Cstm::read(module.file.custom_data.as_deref().unwrap_or_default());
    let mut label = None;
    for (path, _) in &cstm.zones {
        if let Some(path) = dw_path(path)
            && samples
                .pcm(&SampleKey::File(path.clone()))
                .is_some_and(|p| p.ptr() == pcm.ptr())
        {
            label = Some(path_name(&path));
            break;
        }
    }
    let declared = dw_program(module);
    for (path, fallback) in declared
        .into_iter()
        .map(|p| (p, false))
        .chain([(stand_in(), true)])
    {
        let Some(program) = samples.program(&path) else {
            continue;
        };
        if let Some((_, key)) = program
            .iter()
            .find(|(_, key)| samples.pcm(key).is_some_and(|p| p.ptr() == pcm.ptr()))
        {
            let name = key_name(key);
            label = Some(if fallback {
                format!("{name} (fallback)")
            } else {
                name
            });
            break;
        }
    }
    let label = label.unwrap_or_else(|| "Sample".into());
    if count > 1 {
        format!("{label} · zone {}/{count}", zone + 1)
    } else {
        label
    }
}

/// Posts the same PCM zones the instrument plays. Called before the card is drawn, once per rack frame. PCM
/// identity and playable zone bounds invalidate a preview after sample replacement; settings never reanalyse it.
pub(crate) fn post_image(
    ui: &Ui,
    module: &ModuleInstance,
    samples: &SampleCache,
    playing_zone: Option<usize>,
) {
    if module.type_id != 1 || module.minimized {
        return;
    }
    let id = image_id(ui, module);
    let cstm = Cstm::read(module.file.custom_data.as_deref().unwrap_or_default());
    let mut zones = sampler_zones(&cstm, samples);
    // Match DwSampler::new's indexing, including programs with an empty file.
    zones.retain(|(_, pcm)| pcm.frames() > 0);
    let previous = ui.data(|d| d.get_temp::<Posted>(id));
    // Keep the last played zone between notes of a multisample program. Replacing the program still resets
    // gestures and zoom. Changing the sounding zone within that program must not cancel an audition.
    let same_program = previous.as_ref().is_some_and(|posted| {
        zones.get(posted.identity.zone).is_some_and(|(_, pcm)| {
            posted.source.live() && posted.identity.pointer == pcm.ptr() as usize
        })
    });
    let playing_zone = playing_zone.filter(|&index| index < zones.len());
    let index = playing_zone
        .or_else(|| {
            previous
                .as_ref()
                .filter(|_| same_program)
                .map(|p| p.identity.zone)
        })
        .or_else(|| representative(&zones));
    let Some(index) = index else {
        ui.ctx().data_mut(|d| {
            d.remove::<Posted>(id);
            d.remove::<View>(id.with("view"));
        });
        return;
    };
    let (zone, pcm) = &zones[index];
    let start = (zone.offset as usize).min(pcm.frames());
    let end = if zone.end == 0 {
        pcm.frames()
    } else {
        (zone.end as usize).min(pcm.frames())
    };
    let identity = SourceId {
        pointer: pcm.ptr() as usize,
        start,
        end,
        zone: index,
    };
    let mut posted = match previous {
        Some(posted) if posted.identity == identity && posted.source.live() => posted,
        _ => {
            if !same_program || playing_zone.is_none() {
                ui.data_mut(|d| d.remove::<View>(id.with("view")));
            }
            Posted {
                source: SourceRef::of(pcm),
                identity,
                label: source_label(module, samples, pcm, index, zones.len()),
                sample_rate: pcm.sample_rate().max(1),
                load: Arc::new(Mutex::new(Load::Waiting)),
                texture: None,
                detail: None,
                refined: None,
            }
        }
    };
    if matches!(
        *posted.load.lock().unwrap_or_else(PoisonError::into_inner),
        Load::Waiting
    ) {
        submit(ui.ctx(), pcm.clone(), start..end, start..end, &posted.load);
    }
    // A preset may name the same shared PCM with a different zone/program name.
    posted.label = source_label(module, samples, pcm, index, zones.len());
    ui.ctx().data_mut(|d| d.insert_temp(id, posted));
}

#[cfg(not(target_arch = "wasm32"))]
fn submit(
    ctx: &eframe::egui::Context,
    pcm: Pcm,
    source: std::ops::Range<usize>,
    visible: std::ops::Range<usize>,
    load: &Arc<Mutex<Load>>,
) {
    use std::sync::{OnceLock, mpsc};
    struct Job {
        pcm: Pcm,
        source: std::ops::Range<usize>,
        visible: std::ops::Range<usize>,
        result: Weak<Mutex<Load>>,
        ctx: eframe::egui::Context,
    }
    static WORKER: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        std::thread::Builder::new()
            .name("dw source image".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if job.result.strong_count() == 0 {
                        continue;
                    }
                    let image =
                        sample_image::render_view(&job.pcm, job.source, job.visible, || {
                            job.result.strong_count() == 0
                        });
                    if let Some(result) = job.result.upgrade() {
                        *result.lock().unwrap_or_else(PoisonError::into_inner) =
                            image.map_or(Load::Failed, |image| Load::Ready(Arc::new(image)));
                        job.ctx.request_repaint();
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });
    let Some(worker) = worker else {
        *load.lock().unwrap_or_else(PoisonError::into_inner) = Load::Failed;
        return;
    };
    // Mark before dispatch: the worker can finish before try_send returns.
    *load.lock().unwrap_or_else(PoisonError::into_inner) = Load::Pending;
    let job = Job {
        pcm,
        source,
        visible,
        result: Arc::downgrade(load),
        ctx: ctx.clone(),
    };
    match worker.try_send(job) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(_)) => {
            *load.lock().unwrap_or_else(PoisonError::into_inner) = Load::Waiting;
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            *load.lock().unwrap_or_else(PoisonError::into_inner) = Load::Failed;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn submit(
    _: &eframe::egui::Context,
    pcm: Pcm,
    source: std::ops::Range<usize>,
    visible: std::ops::Range<usize>,
    load: &Arc<Mutex<Load>>,
) {
    // Browser samples are already in memory. The same fixed number of small FFT windows bounds this pass.
    let image = sample_image::render_view(&pcm, source, visible, || false);
    *load.lock().unwrap_or_else(PoisonError::into_inner) =
        image.map_or(Load::Failed, |image| Load::Ready(Arc::new(image)));
}

/// The drawable source area excludes the plane controls, frequency labels and time scrollbar.
pub(super) fn plot_rect(rect: Rect, u: f32) -> Rect {
    Rect::from_min_max(
        rect.min + vec2(0.7 * u, 0.65 * u),
        rect.max - vec2(0.15 * u, 0.4 * u),
    )
}

fn color_image(image: &Image, dark: Color32, bright: Color32) -> ColorImage {
    let (dark, bright) = (dark.to_array(), bright.to_array());
    let pixels = image
        .levels
        .iter()
        .map(|&level| {
            let f = f32::from(level) / 255.0;
            let c: [u8; 3] = std::array::from_fn(|i| {
                (f32::from(dark[i]) + f * (f32::from(bright[i]) - f32::from(dark[i]))) as u8
            });
            Color32::from_rgb(c[0], c[1], c[2])
        })
        .collect();
    ColorImage::new([WIDTH, HEIGHT], pixels)
}

const BACK: Color32 = Color32::from_rgb(37, 40, 46);
const TEXT: Color32 = Color32::from_rgb(174, 181, 190);
const DARK: Color32 = Color32::from_rgb(7, 15, 22);
const TEAL: Color32 = Color32::from_rgb(182, 239, 224);
const PLAYHEAD: Color32 = Color32::from_rgb(255, 224, 113);

#[derive(Clone, Copy)]
struct Touch {
    id: u64,
    origin: Pos2,
    pos: Pos2,
    down_at: f64,
}

/// Normalised sample time coordinates: the frequency axis always spans 0..1. A pinch stretches time beneath
/// the fingers and owns them until they all lift, including the last finger left after its partner lifts.
#[derive(Clone)]
struct View {
    uv: Rect,
    touches: Vec<Touch>,
    pinched: bool,
    scrubbed: bool,
    holding: bool,
    held_time: Option<f32>,
    /// Last audition position and the saved Time it temporarily overrides for Short Loop.
    loop_anchor: Option<(f32, f32)>,
    frame: u64,
    hz: bool,
    plane: usize,
}

impl Default for View {
    fn default() -> Self {
        Self {
            uv: Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            touches: Vec::new(),
            pinched: false,
            scrubbed: false,
            holding: false,
            held_time: None,
            loop_anchor: None,
            frame: 0,
            hz: true,
            plane: 0,
        }
    }
}

impl View {
    fn selection(&mut self, time: f32, short: bool) -> f32 {
        if let Some(held) = self.held_time {
            self.loop_anchor = Some((held, time));
            return held;
        }
        if let Some((anchor, saved)) = self.loop_anchor {
            if saved != time {
                self.loop_anchor = None;
            } else if short {
                return anchor;
            }
        }
        time
    }

    fn fit(&mut self) {
        self.uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    }

    /// Keeps the sample time under the previous finger centre beneath the new centre. Frequency and vertical
    /// position stay fixed, so harmonics stretch apart in time instead of enlarging the entire picture.
    fn zoom(&mut self, plot: Rect, previous: Pos2, center: Pos2, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old = self.uv.width();
        let span = (old / factor).clamp(1.0 / 32.0, 1.0);
        let before = (previous.x - plot.left()) / plot.width();
        let after = (center.x - plot.left()) / plot.width();
        let anchor = self.uv.left() + before * old;
        let left = (anchor - after * span).clamp(0.0, 1.0 - span);
        self.uv = Rect::from_min_size(pos2(left, 0.0), vec2(span, 1.0));
    }

    fn source_range(&self, source: std::ops::Range<usize>) -> std::ops::Range<usize> {
        let last = source.end.saturating_sub(source.start + 1);
        let start = source.start + (self.uv.left() as f64 * last as f64).floor() as usize;
        let end = source.start + (self.uv.right() as f64 * last as f64).ceil() as usize + 1;
        start..end.min(source.end)
    }

    /// A single finger or mouse press decides between tap/drag seeking and a stationary long-press loop. A
    /// pinch owns its fingers until all lift. Holding never edits Time, including the eventual release.
    fn touch(
        &mut self,
        ui: &Ui,
        widget: Id,
        plot: Rect,
        u: f32,
        enabled: bool,
    ) -> (Option<Pos2>, bool, Option<Pos2>) {
        use crate::ui::{Finger, MOUSE};
        let frame = ui.ctx().cumulative_frame_nr();
        let lost = ui.input(crate::ui::focus_lost);
        if self.frame + 1 < frame || lost {
            self.touches.clear();
            self.pinched = false;
            self.scrubbed = false;
            self.holding = false;
        }
        self.frame = frame;
        if lost {
            return (None, false, None);
        }
        let now = ui.input(|i| i.time);
        let prior = (self.touches.len() >= 2).then(|| (self.touches[0].pos, self.touches[1].pos));
        let events = crate::ui::fingers(ui, widget);
        let has_touch = self.touches.iter().any(|t| t.id != MOUSE)
            || events.iter().any(|e| match e {
                Finger::Down(id, _) | Finger::Move(id, _) | Finger::Up(id, _) => *id != MOUSE,
            });
        let cancelled = ui.input(|i| {
            i.events.iter().any(|e| {
                matches!(
                    e,
                    eframe::egui::Event::Touch {
                        id,
                        phase: eframe::egui::TouchPhase::Cancel,
                        ..
                    } if self.touches.iter().any(|t| t.id == id.0)
                )
            })
        });
        let mut single = None;
        let mut selected = false;
        let mut hold = None;
        // Retain every owned start before movement or release. A primary pointer duplicate of a real touch
        // cannot become a second, mouse finger in a later quiet frame.
        for event in &events {
            if let Finger::Down(id, pos) = *event
                && (id != MOUSE || !has_touch)
                && !self.touches.iter().any(|t| t.id == id)
            {
                if self.touches.is_empty() {
                    self.scrubbed = false;
                    self.pinched = false;
                    self.holding = false;
                }
                self.touches.push(Touch {
                    id,
                    origin: pos,
                    pos,
                    down_at: now,
                });
            }
        }
        if self.touches.len() >= 2 {
            self.pinched = true;
            self.holding = false;
        }
        for event in &events {
            if let Finger::Move(id, pos) = *event
                && let Some(touch) = self.touches.iter_mut().find(|t| t.id == id)
            {
                touch.pos = pos;
            }
        }
        if !enabled {
            // Turning IMG back on under an old finger is not a new audition or seek.
            self.holding = false;
            self.pinched |= !self.touches.is_empty();
        }
        if self.touches.len() >= 2 {
            let (a, b) = (self.touches[0].pos, self.touches[1].pos);
            if let Some((pa, pb)) = prior {
                let separation = (pb.x - pa.x).abs();
                let factor = if separation > 1.0 {
                    (b.x - a.x).abs().max(1.0) / separation
                } else {
                    1.0
                };
                self.zoom(plot, pa + (pb - pa) * 0.5, a + (b - a) * 0.5, factor);
            }
        } else if !self.pinched
            && !cancelled
            && enabled
            && let Some(touch) = self.touches.first()
        {
            let released = events.iter().find_map(|event| match event {
                Finger::Up(id, pos) if *id == touch.id => Some(*pos),
                _ => None,
            });
            let moved = touch.pos.distance(touch.origin) > 0.15 * u;
            let elapsed = now - touch.down_at;
            if self.holding {
                if released.is_none() {
                    hold = Some(touch.pos);
                }
            } else if !self.scrubbed && !moved && released.is_none() {
                if elapsed >= HOLD_SECONDS {
                    self.holding = true;
                    hold = Some(touch.pos);
                } else {
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(HOLD_SECONDS - elapsed));
                }
            } else if released.is_some() || self.scrubbed || moved {
                single = Some(released.unwrap_or(touch.pos));
                selected = !self.scrubbed;
                self.scrubbed = true;
            }
        }
        for event in events {
            if let Finger::Up(id, _) = event {
                self.touches.retain(|t| t.id != id);
            }
        }
        if cancelled {
            self.touches.clear();
        }
        if self.touches.is_empty() {
            self.pinched = false;
            self.scrubbed = false;
            self.holding = false;
        }
        (single, selected, hold)
    }

    fn frequency_y(&self, image: &Image, hz: f32) -> f32 {
        if self.hz {
            (image.high_hz - hz) / (image.high_hz - image.low_hz)
        } else {
            1.0 - (hz / image.low_hz).ln() / (image.high_hz / image.low_hz).ln()
        }
    }
}

/// Time zoom keeps the complete frequency range fixed. Linear Hz uses readable 1/2/5 steps; Oct uses decade
/// subdivisions. Keep at least one label height between labels, even when the panel is short.
fn frequency_ticks(image: &Image, view: &View, plot: Rect, spacing: f32) -> Vec<(f32, f32)> {
    let frequency = |y: f32| {
        if view.hz {
            image.high_hz - y * (image.high_hz - image.low_hz)
        } else {
            image.low_hz * (image.high_hz / image.low_hz).powf(1.0 - y)
        }
    };
    let (low, high) = (frequency(1.0), frequency(0.0));
    let mut candidates = vec![low];
    if view.hz {
        let count = (plot.height() / spacing).floor().clamp(2.0, 8.0);
        let raw = (high - low) / count;
        let decade = 10.0_f32.powf(raw.log10().floor());
        let step = [1.0, 2.0, 5.0, 10.0]
            .into_iter()
            .map(|v| v * decade)
            .find(|&v| v >= raw)
            .unwrap_or(decade * 10.0);
        let first = (low / step).ceil() * step;
        for index in 0..=10 {
            let hz = first + index as f32 * step;
            if hz > high {
                break;
            }
            candidates.push(hz);
        }
    } else {
        for exponent in low.log10().floor() as i32..=high.log10().ceil() as i32 {
            for multiple in [1.0, 2.0, 5.0] {
                let hz = multiple * 10.0_f32.powi(exponent);
                if hz >= low && hz <= high {
                    candidates.push(hz);
                }
            }
        }
    }
    let mut ticks: Vec<(f32, f32)> = Vec::new();
    for hz in candidates {
        let y = plot.top() + view.frequency_y(image, hz) * plot.height();
        if ticks
            .last()
            .is_none_or(|&(_, previous)| previous - y >= spacing)
        {
            ticks.push((hz, y));
        }
    }
    ticks
}

/// Gain reprojects the analysed logarithmic bands. Freq draws measured peaks on the selected axis.
/// All overlays the measured peaks on Gain. The same source analysis serves all three planes.
fn display_image(image: &Image, view: &View) -> ColorImage {
    let mut out = if view.plane == 1 {
        ColorImage::new([WIDTH, HEIGHT], vec![DARK; WIDTH * HEIGHT])
    } else {
        color_image(image, DARK, TEAL)
    };
    if view.plane != 1 && view.hz {
        for y in 0..HEIGHT {
            let fraction = y as f32 / (HEIGHT - 1) as f32;
            let project = |fraction: f32| {
                let hz = image.high_hz - fraction.clamp(0.0, 1.0) * (image.high_hz - image.low_hz);
                ((1.0 - (hz / image.low_hz).ln() / (image.high_hz / image.low_hz).ln())
                    * (HEIGHT - 1) as f32)
                    .clamp(0.0, (HEIGHT - 1) as f32)
            };
            let source_y = project(fraction);
            let a = source_y.floor() as usize;
            let b = (a + 1).min(HEIGHT - 1);
            // A linear row can contain several logarithmic bins. Retain their peak instead of losing narrow
            // low-frequency harmonics between row centres when switching from Oct to Hz.
            let range = project(fraction - 0.5 / (HEIGHT - 1) as f32).round() as usize
                ..=project(fraction + 0.5 / (HEIGHT - 1) as f32).round() as usize;
            for x in 0..WIDTH {
                let level = if *range.end() > *range.start() {
                    range
                        .clone()
                        .map(|row| image.levels[row * WIDTH + x])
                        .max()
                        .unwrap_or(0) as f32
                } else {
                    f32::from(image.levels[a * WIDTH + x])
                        + (f32::from(image.levels[b * WIDTH + x])
                            - f32::from(image.levels[a * WIDTH + x]))
                            * source_y.fract()
                };
                let dark = DARK.to_array();
                let rgb: [u8; 3] = std::array::from_fn(|c| {
                    (f32::from(dark[c])
                        + level / 255.0 * (f32::from(TEAL.to_array()[c]) - f32::from(dark[c])))
                        as u8
                });
                out.pixels[y * WIDTH + x] = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
            }
        }
    }
    if view.plane == 0 {
        return out;
    }

    // Move each measured source peak to its actual location on the selected axis. A source band can be wider
    // than one display row, so retain the loudest contributor when several source bands land on one pixel.
    let mut levels = vec![0_u8; WIDTH * HEIGHT];
    let mut frequencies = vec![0.0_f32; WIDTH * HEIGHT];
    for source_y in 0..HEIGHT {
        for x in 0..WIDTH {
            let source = source_y * WIDTH + x;
            let frequency = image.frequencies[source];
            let level = image.levels[source];
            if !frequency.is_finite() || frequency <= 0.0 || level == 0 {
                continue;
            }
            let target_y = (view.frequency_y(image, frequency) * (HEIGHT - 1) as f32)
                .round()
                .clamp(0.0, (HEIGHT - 1) as f32) as usize;
            let target = target_y * WIDTH + x;
            if level > levels[target] {
                levels[target] = level;
                frequencies[target] = frequency;
            }
        }
    }

    let dark = DARK.to_array();
    let span = (image.high_hz / image.low_hz).ln();
    for (index, &level) in levels.iter().enumerate() {
        if level == 0 {
            continue;
        }
        // Use the same colour for a measured frequency on either axis.
        let f = ((frequencies[index] / image.low_hz).ln() / span).clamp(0.0, 1.0);
        let color = [80.0 + 170.0 * f, 230.0 - 120.0 * f, 240.0 - 160.0 * f];
        let base = out.pixels[index].to_array();
        let rgb: [u8; 3] = std::array::from_fn(|c| {
            let peak =
                f32::from(dark[c]) + f32::from(level) / 255.0 * (color[c] - f32::from(dark[c]));
            if view.plane == 1 {
                peak as u8
            } else {
                (0.5 * (f32::from(base[c]) + peak)) as u8
            }
        });
        out.pixels[index] = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    }
    out
}

fn texture<'a>(
    ui: &Ui,
    name: String,
    image: &Image,
    view: &View,
    cached: &'a mut Option<(TextureHandle, bool, usize)>,
) -> &'a TextureHandle {
    if cached
        .as_ref()
        .is_none_or(|(_, hz, plane)| *hz != view.hz || *plane != view.plane)
    {
        *cached = Some((
            ui.ctx()
                .load_texture(name, display_image(image, view), TextureOptions::LINEAR),
            view.hz,
            view.plane,
        ));
    }
    &cached.as_ref().unwrap().0
}

/// An older completed detail remains useful while the fingers move, but only where it overlaps the new time
/// view. Its axes refer to original sample frames, so stale detail cannot slide onto the wrong sample position.
fn detail_rects(
    source: std::ops::Range<usize>,
    detail: std::ops::Range<usize>,
    view: &View,
    plot: Rect,
) -> Option<(Rect, Rect)> {
    let length = source.end.saturating_sub(source.start + 1).max(1) as f64;
    let left = (detail.start - source.start) as f64 / length;
    let right = (detail.end.saturating_sub(source.start + 1)) as f64 / length;
    let (left, right) = (left as f32, right as f32);
    let from = left.max(view.uv.left());
    let to = right.min(view.uv.right());
    if to <= from || right <= left {
        return None;
    }
    let screen = Rect::from_min_max(
        pos2(
            plot.left() + (from - view.uv.left()) / view.uv.width() * plot.width(),
            plot.top(),
        ),
        pos2(
            plot.left() + (to - view.uv.left()) / view.uv.width() * plot.width(),
            plot.bottom(),
        ),
    );
    let uv = Rect::from_min_max(
        pos2((from - left) / (right - left), 0.0),
        pos2((to - left) / (right - left), 1.0),
    );
    Some((screen, uv))
}

fn view_controls(ui: &mut Ui, cx: &UiCtx, widget: Id, rect: Rect, view: &mut View) {
    let u = cx.m.u(1.0);
    let painter = ui.painter().clone();
    painter.rect_filled(rect.with_max_y(rect.top() + 0.65 * u), 0.0, BACK);
    painter.text(
        rect.min + vec2(0.2 * u, 0.31 * u),
        Align2::LEFT_CENTER,
        "PLANE",
        cx.m.font_id(FontSize::Pt8),
        TEXT,
    );
    let plane = Rect::from_min_size(rect.min + vec2(1.3 * u, 0.09 * u), vec2(1.55 * u, 0.44 * u));
    let mut value = view.plane as f32 / 2.0;
    widgets::menu_button(
        ui,
        cx,
        &widgets::Control {
            menu: widgets::ParamMenu::Unbound,
            ..widgets::Control::new(widget.with("plane"), plane, "", TEXT, 0.0)
        },
        &["Gain", "Freq", "All"],
        &mut value,
    );
    view.plane = (value * 2.0).round() as usize;
    painter.rect_filled(plane, 2.0, Color32::from_rgb(17, 23, 30));
    painter.text(
        plane.left_center() + vec2(0.12 * u, 0.0),
        Align2::LEFT_CENTER,
        ["Gain", "Freq", "All"][view.plane.min(2)],
        cx.m.font_id(FontSize::Pt8),
        TEXT,
    );
    let arrow = plane.right_center() - vec2(0.2 * u, 0.0);
    painter.add(eframe::egui::Shape::convex_polygon(
        vec![
            arrow + vec2(-0.07 * u, -0.035 * u),
            arrow + vec2(0.07 * u, -0.035 * u),
            arrow + vec2(0.0, 0.06 * u),
        ],
        TEXT,
        Stroke::NONE,
    ));
    for (index, label) in ["Oct", "Hz"].into_iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(
                rect.right() - 1.95 * u,
                rect.top() + (0.03 + index as f32 * 0.28) * u,
            ),
            vec2(0.88 * u, 0.28 * u),
        );
        if ui
            .interact(r, widget.with(("axis", index)), Sense::click())
            .clicked()
        {
            view.hz = index == 1;
            view.uv.min.y = 0.0;
            view.uv.max.y = 1.0;
        }
        painter.text(
            r.left_center(),
            Align2::LEFT_CENTER,
            label,
            cx.m.font_id(FontSize::Pt6),
            TEXT,
        );
        let active = view.hz == (index == 1);
        painter.circle_stroke(
            r.right_center() - vec2(0.08 * u, 0.0),
            0.075 * u,
            Stroke::new(cx.m.t(), TEXT),
        );
        if active {
            painter.circle_filled(
                r.right_center() - vec2(0.08 * u, 0.0),
                0.045 * u,
                Color32::from_rgb(65, 200, 210),
            );
        }
    }
    let reset = Rect::from_min_size(
        pos2(rect.right() - 0.85 * u, rect.top() + 0.12 * u),
        vec2(0.65 * u, 0.38 * u),
    );
    if ui
        .interact(reset, widget.with("fit"), Sense::click())
        .on_hover_text("Fit the whole sample")
        .clicked()
    {
        view.fit();
    }
    painter.rect_filled(reset, 2.0, Color32::from_rgb(27, 31, 37));
    painter.text(
        reset.center(),
        Align2::CENTER_CENTER,
        "1×",
        cx.m.font_id(FontSize::Pt6),
        TEXT,
    );
}

pub(super) fn spectrum(
    ui: &mut Ui,
    cx: &UiCtx,
    widget: Id,
    rect: Rect,
    module: &mut ModuleInstance,
    _: &mut PanelState,
    _: Color32,
) -> Vec<usize> {
    let (u, t) = (cx.m.u(1.0), cx.m.t());
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 0.0, BACK);
    let plot = plot_rect(rect, u);
    if plot.width() <= 0.0 || plot.height() <= 0.0 {
        return Vec::new();
    }
    let id = image_id(ui, module);
    let view_id = id.with("view");
    let mut view = ui.data(|d| d.get_temp::<View>(view_id)).unwrap_or_default();
    view_controls(ui, cx, widget, rect, &mut view);
    let mut posted = ui.data(|d| d.get_temp::<Posted>(id));
    painter.rect_filled(plot, 0.0, DARK);
    let mut ready = None;
    let mut status = "Load a sample using the preset picker";
    if let Some(posted) = &posted {
        let load = posted.load.lock().unwrap_or_else(PoisonError::into_inner);
        match &*load {
            Load::Ready(image) => ready = Some(image.clone()),
            Load::Waiting | Load::Pending => status = "Analysing sample…",
            Load::Failed => status = "Sample spectrum unavailable",
        }
    }
    let mut changed = Vec::new();
    view.held_time = None;
    let enabled = module.params.get(IMG_ENABLE).is_none_or(|&v| v >= 0.5);
    let short = enabled && module.params.get(IMG_SHORT_LOOP).is_some_and(|&v| v >= 0.5);
    let reverse = module.params.get(8).is_some_and(|&v| v != 0.0);
    let playback = crate::panels::fx::live_analysis(ui, module.instance_id)
        .and_then(|slab| ImgPlayback::read(&slab))
        .filter(|play| {
            enabled
                && posted
                    .as_ref()
                    .is_some_and(|p| p.identity.zone == play.zone)
        });
    // Keep processing the owning finger (especially its release) while the newly sounding zone loads.
    if ready.is_some() || !view.touches.is_empty() {
        let _ = ui.interact(plot, widget, Sense::click_and_drag());
        let (pointer, selected, hold) = view.touch(ui, widget, plot, u, enabled);
        let uv = view.uv;
        let source_time = |pointer: Pos2| {
            let fraction = (uv.left()
                + ((pointer.x - plot.left()) / plot.width()).clamp(0.0, 1.0) * uv.width())
            .clamp(0.0, 1.0);
            if reverse { 1.0 - fraction } else { fraction }
        };
        view.held_time = hold.map(source_time);
        if selected {
            ui.data_mut(|d| {
                d.get_temp_mut_or_default::<widgets::Signal>(widget.with("signal"))
                    .pressed = true
            });
        }
        if let Some(pointer) = pointer {
            let value = source_time(pointer);
            if let Some(time) = module.params.get_mut(TIME)
                && *time != value
            {
                *time = value;
                changed.push(TIME);
            }
        }
    }
    if let Some(image) = &ready {
        if let Some(posted) = &mut posted {
            posted.refine(ui.ctx(), &view);
            let overview = texture(
                ui,
                format!("dw image {}", module.instance_id),
                image,
                &view,
                &mut posted.texture,
            );
            painter.image(overview.id(), plot, view.uv, Color32::WHITE);
            let source = posted.source_range();
            if view.uv.width() < 1.0
                && let Some(refined) = &mut posted.refined
                && let Some((screen, uv)) = detail_rects(source, refined.range.clone(), &view, plot)
            {
                let texture = texture(
                    ui,
                    format!("dw detail {}", module.instance_id),
                    &refined.image,
                    &view,
                    &mut refined.texture,
                );
                painter.image(texture.id(), screen, uv, Color32::WHITE);
            }
        }
        let font = cx.m.font_id(FontSize::Pt6);
        for (hz, y) in frequency_ticks(image, &view, plot, font.size * 1.8) {
            painter.line_segment(
                [pos2(plot.left(), y), pos2(plot.right(), y)],
                Stroke::new(t * 0.5, TEXT.gamma_multiply(0.2)),
            );
            let label = if hz >= 1000.0 {
                format!("{:.1}k", hz / 1000.0).replace(".0k", "k")
            } else {
                format!("{hz:.0}")
            };
            painter.text(
                pos2(plot.left() - 0.08 * u, y),
                Align2::RIGHT_CENTER,
                label,
                font.clone(),
                TEXT,
            );
        }
    } else {
        widgets::truncated(
            &painter,
            plot.shrink(0.2 * u),
            Align2::CENTER_CENTER,
            status,
            cx.m.font_id(FontSize::Pt8),
            TEXT,
            0,
        );
    }
    for k in 0..=8 {
        let source_x = k as f32 / 8.0;
        if source_x < view.uv.left() || source_x > view.uv.right() {
            continue;
        }
        let x = plot.left() + (source_x - view.uv.left()) / view.uv.width() * plot.width();
        painter.line_segment(
            [pos2(x, plot.top()), pos2(x, plot.bottom())],
            Stroke::new(t * 0.5, TEXT.gamma_multiply(0.18)),
        );
    }
    let time = view.selection(
        module
            .params
            .get(TIME)
            .copied()
            .unwrap_or_default()
            .clamp(0.0, 1.0),
        short,
    );
    let overlay = painter.with_clip_rect(plot);
    let x =
        |fraction: f32| plot.left() + (fraction - view.uv.left()) / view.uv.width() * plot.width();
    let region = if let Some(play) = playback {
        play.short_loop
    } else if ready.is_some()
        && (short || view.held_time.is_some())
        && let Some(posted) = &posted
    {
        let frames = posted.source_range().len();
        let length = module.params.get(IMG_LOOP_LENGTH).copied().unwrap_or(0.5);
        let region = img_loop_range(
            frames,
            posted.sample_rate,
            time,
            reverse,
            img_loop_seconds(length),
        );
        (!region.is_empty()).then(|| {
            (
                region.start as f32 / frames as f32,
                region.end as f32 / frames as f32,
            )
        })
    } else {
        None
    };
    if let Some((start, end)) = region {
        let region = Rect::from_x_y_ranges(x(start)..=x(end), plot.y_range());
        overlay.rect_filled(region, 0.0, TEAL.gamma_multiply(0.13));
        for edge in [region.left(), region.right()] {
            overlay.vline(
                edge,
                plot.y_range(),
                Stroke::new(t, TEAL.gamma_multiply(0.8)),
            );
        }
        let visible = region.intersect(plot);
        if visible.width() >= 0.9 * u {
            overlay.text(
                visible.center_top() + vec2(0.0, 0.1 * u),
                Align2::CENTER_TOP,
                "LOOP",
                cx.m.font_id(FontSize::Pt6),
                TEAL,
            );
        }
    }
    if let Some(play) = playback {
        // Only the audio clock advances the playhead. Time is never written back on a repaint.
        if ui.is_rect_visible(plot) {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        let cursor = x(play.position);
        overlay.vline(
            cursor,
            plot.y_range(),
            Stroke::new(3.5 * t, Color32::from_black_alpha(140)),
        );
        overlay.vline(cursor, plot.y_range(), Stroke::new(1.8 * t, PLAYHEAD));
    } else if ready.is_some() && region.is_none() {
        let fraction = if reverse { 1.0 - time } else { time };
        overlay.vline(x(fraction), plot.y_range(), Stroke::new(t, TEAL));
    }
    let bar = Rect::from_min_max(
        pos2(plot.left(), plot.bottom() + 0.22 * u),
        pos2(plot.right(), rect.bottom() - 0.03 * u),
    );
    painter.rect_filled(bar, 1.0, Color32::from_rgb(20, 24, 30));
    let response = ui.interact(bar, widget.with("scroll"), Sense::click_and_drag());
    if response.is_pointer_button_down_on()
        && crate::ui::primary_down_live(ui, response.id)
        && let Some(pos) = response.interact_pointer_pos()
    {
        let width = view.uv.width();
        let left = ((pos.x - bar.left()) / bar.width() - width * 0.5).clamp(0.0, 1.0 - width);
        view.uv = Rect::from_min_size(pos2(left, 0.0), vec2(width, 1.0));
    }
    let thumb = Rect::from_min_max(
        pos2(bar.left() + view.uv.left() * bar.width(), bar.top()),
        pos2(bar.left() + view.uv.right() * bar.width(), bar.bottom()),
    );
    painter.rect_filled(thumb, 1.0, Color32::from_rgb(83, 87, 99));
    if let Some(posted) = posted {
        for (x, align, fraction) in [
            (plot.left(), Align2::LEFT_TOP, view.uv.left()),
            (plot.right(), Align2::RIGHT_TOP, view.uv.right()),
        ] {
            painter.text(
                pos2(x, plot.bottom() + 0.01 * u),
                align,
                format!(
                    "{:.2} s",
                    posted.source_range().len() as f32 * fraction / posted.sample_rate as f32
                ),
                cx.m.font_id(FontSize::Pt6),
                TEXT,
            );
        }
        let name_rect = Rect::from_min_max(
            rect.min + vec2(3.0 * u, 0.1 * u),
            pos2(rect.right() - 2.15 * u, rect.top() + 0.5 * u),
        );
        widgets::truncated(
            &painter,
            name_rect,
            Align2::LEFT_CENTER,
            &posted.label,
            cx.m.font_id(FontSize::Pt6),
            TEXT.gamma_multiply(0.7),
            0,
        );
        ui.ctx().data_mut(|d| d.insert_temp(id, posted));
    }
    view.frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|d| d.insert_temp(view_id, view));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::cstm::pick_dw_program;
    use crate::sample_cache::tests::wav;
    use crate::song::{ChannelKind, Song, SynthKind};
    use crate::ui::offscreen::{Offscreen, metrics};

    fn ready_posted() -> (Pcm, Posted) {
        let pcm: Pcm = Arc::new(SampleData {
            sample_rate: 48_000,
            left: vec![0.0; 2048].into(),
            ..Default::default()
        })
        .into();
        let image = sample_image::render(&pcm, 0..pcm.frames(), || false).unwrap();
        let posted = Posted {
            source: SourceRef::of(&pcm),
            identity: SourceId {
                pointer: pcm.ptr() as usize,
                start: 0,
                end: pcm.frames(),
                zone: 0,
            },
            label: "Selected.wav".into(),
            sample_rate: 48_000,
            load: Arc::new(Mutex::new(Load::Ready(Arc::new(image)))),
            texture: None,
            detail: None,
            refined: None,
        };
        (pcm, posted)
    }

    struct HoldRig {
        screen: Offscreen,
        module: ModuleInstance,
        state: PanelState,
        posted: Posted,
        _pcm: Pcm,
        rect: Rect,
        held: Option<f32>,
        changed: Vec<usize>,
        pressed: Vec<usize>,
    }

    impl HoldRig {
        fn new() -> Self {
            let (pcm, posted) = ready_posted();
            let mut module = ModuleInstance::new(1, 2);
            module.params[TIME] = 0.17;
            let mut rig = Self {
                screen: Offscreen::new(),
                module,
                state: PanelState::default(),
                posted,
                _pcm: pcm,
                rect: Rect::from_min_size(Pos2::ZERO, vec2(650.0, 220.0)),
                held: None,
                changed: Vec::new(),
                pressed: Vec::new(),
            };
            rig.frame(Vec::new());
            rig.frame(Vec::new());
            rig
        }

        fn point(&self, x: f32) -> Pos2 {
            let plot = plot_rect(self.rect, metrics().u(1.0));
            plot.min + plot.size() * vec2(x, 0.5)
        }

        fn frame(&mut self, events: Vec<eframe::egui::Event>) {
            let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
            self.screen.frame(events, &mut |ui, cx| {
                let id = image_id(ui, &self.module);
                if ui.data(|d| d.get_temp::<Posted>(id)).is_none() {
                    ui.data_mut(|d| d.insert_temp(id, self.posted.clone()));
                }
                let edits = crate::panels::show(
                    ui,
                    cx,
                    &panel,
                    &mut self.module,
                    &mut self.state,
                    self.rect,
                    Color32::RED,
                );
                self.changed.extend(edits.params);
                self.pressed.extend(edits.pressed);
                self.held = held_time(ui, &self.module);
                assert_eq!(
                    self.held,
                    held_time(ui, &self.module),
                    "read is not consuming"
                );
            });
        }

        fn wait(&mut self) {
            for _ in 0..20 {
                self.frame(Vec::new());
            }
        }
    }

    #[test]
    fn live_img_cursor_tracks_source_coordinates_under_zoom_without_editing_time() {
        let mut rig = HoldRig::new();
        rig.module.params[8] = 1.0; // Audio already accounts for Reverse.
        let plot = plot_rect(rig.rect, metrics().u(1.0));
        let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
        for (active, position, fraction) in
            [(1.0, 0.625, 0.75), (1.0, 0.375, 0.25), (0.0, 0.0, 0.0)]
        {
            let shapes = rig.screen.frame(vec![], &mut |ui, cx| {
                let id = image_id(ui, &rig.module);
                ui.data_mut(|d| {
                    d.insert_temp(
                        id.with("view"),
                        View {
                            uv: Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0)),
                            ..Default::default()
                        },
                    )
                });
                let slab = [active, position, 0.375, 0.625, 0.0, 0.0];
                crate::panels::post_feed(
                    ui,
                    rig.module.instance_id,
                    Some((Default::default(), &slab)),
                );
                let edits = crate::panels::show(
                    ui,
                    cx,
                    &panel,
                    &mut rig.module,
                    &mut rig.state,
                    rig.rect,
                    Color32::RED,
                );
                assert!(edits.params.is_empty());
                assert_eq!(rig.module.params[TIME], 0.17);
            });
            let cursor = shapes.iter().find_map(|shape| match &shape.shape {
                eframe::egui::Shape::LineSegment { points, stroke } if stroke.color == PLAYHEAD => {
                    Some(points)
                }
                _ => None,
            });
            assert_eq!(
                Offscreen::texts(&shapes)
                    .iter()
                    .any(|(text, _)| text == "LOOP"),
                active == 1.0
            );
            if active == 1.0 {
                let x = plot.left() + fraction * plot.width();
                assert_eq!(
                    cursor.unwrap(),
                    &[pos2(x, plot.top()), pos2(x, plot.bottom())]
                );
            } else {
                assert!(cursor.is_none());
            }
        }
    }

    fn mouse(pos: Pos2, pressed: bool) -> eframe::egui::Event {
        eframe::egui::Event::PointerButton {
            pos,
            button: eframe::egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }
    }

    fn touch(id: u64, phase: eframe::egui::TouchPhase, pos: Pos2) -> eframe::egui::Event {
        eframe::egui::Event::Touch {
            device_id: eframe::egui::TouchDeviceId(1),
            id: eframe::egui::TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    #[test]
    fn short_loop_remembers_the_audition_until_a_saved_time_edit() {
        let mut view = View {
            held_time: Some(0.75),
            ..Default::default()
        };
        assert_eq!(view.selection(0.25, false), 0.75);
        view.held_time = None;
        assert_eq!(view.selection(0.25, false), 0.25);
        assert_eq!(view.selection(0.25, true), 0.75);
        assert_eq!(view.selection(0.5, true), 0.5);
        assert_eq!(view.selection(0.25, true), 0.25);
    }

    #[test]
    fn a_mouse_hold_auditions_its_position_without_editing_time_and_a_release_stops_it() {
        use eframe::egui::Event;
        let mut rig = HoldRig::new();
        let at = rig.point(0.75);
        rig.frame(vec![Event::PointerMoved(at), mouse(at, true)]);
        assert_eq!(rig.held, None, "wait for a long press before auditioning");
        rig.wait();
        assert!((rig.held.unwrap() - 0.75).abs() < 1e-5);
        let moved = rig.point(0.4);
        rig.frame(vec![Event::PointerMoved(moved)]);
        assert!((rig.held.unwrap() - 0.4).abs() < 1e-5);
        rig.frame(vec![mouse(moved, false)]);
        assert_eq!(rig.held, None);
        assert_eq!(rig.module.params[TIME], 0.17);
        assert!(
            rig.changed.is_empty(),
            "audition never changes the saved Time"
        );
        assert!(
            rig.pressed.is_empty(),
            "audition never selects Time automation"
        );
        rig.frame(vec![mouse(at, true)]);
        rig.frame(vec![mouse(at, false)]);
        assert!(
            (rig.module.params[TIME] - 0.75).abs() < 1e-5,
            "a new tap still seeks"
        );
        assert_eq!(rig.changed, [TIME]);
    }

    #[test]
    fn touch_hold_uses_zoomed_reverse_time_and_a_pinch_cancels_until_every_finger_lifts() {
        use eframe::egui::TouchPhase;
        let mut rig = HoldRig::new();
        rig.module.params[8] = 1.0;
        let rect = rig.rect;
        let module = &rig.module;
        rig.screen.frame(Vec::new(), &mut |ui, _| {
            ui.data_mut(|d| {
                d.insert_temp(
                    image_id(ui, module).with("view"),
                    View {
                        uv: Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0)),
                        ..Default::default()
                    },
                )
            });
            let _ = ui.interact(
                plot_rect(rect, metrics().u(1.0)),
                ui.id()
                    .with(("module panel", module.instance_id))
                    .with(DISPLAY),
                Sense::click_and_drag(),
            );
        });
        let at = rig.point(0.75);
        rig.frame(vec![touch(1, TouchPhase::Start, at)]);
        rig.wait();
        assert!((rig.held.unwrap() - 0.375).abs() < 1e-5);
        let other = rig.point(0.2);
        rig.frame(vec![touch(2, TouchPhase::Start, other)]);
        assert_eq!(rig.held, None, "pinch stops an already sounding hold");
        rig.frame(vec![touch(2, TouchPhase::End, other)]);
        rig.wait();
        assert_eq!(
            rig.held, None,
            "remaining pinch finger cannot restart a hold"
        );
        rig.frame(vec![touch(1, TouchPhase::End, at)]);
        assert_eq!(rig.module.params[TIME], 0.17);
        assert!(rig.changed.is_empty());
        rig.frame(vec![touch(3, TouchPhase::Start, at)]);
        rig.wait();
        assert!(rig.held.is_some(), "a new complete gesture may hold again");
        rig.frame(vec![touch(3, TouchPhase::Cancel, at)]);
        assert_eq!(rig.held, None);
        assert!(rig.changed.is_empty());
    }

    #[test]
    fn a_hold_stops_on_focus_loss_hidden_frames_or_img_off_without_restarting_under_old_fingers() {
        use eframe::egui::{Event, TouchPhase};
        for reason in 0..3 {
            let mut rig = HoldRig::new();
            let at = rig.point(0.6);
            rig.frame(vec![touch(1, TouchPhase::Start, at)]);
            rig.wait();
            assert!(rig.held.is_some());
            match reason {
                0 => rig.frame(vec![Event::WindowFocused(false)]),
                1 => {
                    rig.screen.frame(Vec::new(), &mut |ui, _| {
                        assert_eq!(held_time(ui, &rig.module), None, "hidden frame is stale");
                    });
                    rig.frame(Vec::new());
                }
                _ => {
                    rig.module.params[48] = 0.0;
                    rig.frame(Vec::new());
                    rig.module.params[48] = 1.0;
                }
            }
            rig.wait();
            assert_eq!(rig.held, None);
            rig.frame(vec![touch(1, TouchPhase::End, at)]);
            assert_eq!(rig.module.params[TIME], 0.17);
            assert!(rig.changed.is_empty());
        }
    }

    #[test]
    fn pinch_zooms_and_pans_under_the_fingers_without_scrubbing_time() {
        use eframe::egui::{Event, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let (_pcm, posted) = ready_posted();
        let mut screen = Offscreen::new();
        let mut module = ModuleInstance::new(1, 2);
        module.params[TIME] = 0.17;
        let mut state = PanelState::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(650.0, 220.0));
        let plot = plot_rect(rect, metrics().u(1.0));
        let point = |x, y| plot.min + plot.size() * vec2(x, y);
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(1),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        let view_id = std::cell::Cell::new(Id::NULL);
        let time = std::cell::Cell::new(0.0);
        let mut changed = Vec::new();
        let mut pressed = Vec::new();
        let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
        let mut draw = |ui: &mut Ui, cx: &UiCtx| {
            let id = image_id(ui, &module);
            view_id.set(id.with("view"));
            if ui.data(|d| d.get_temp::<Posted>(id)).is_none() {
                ui.data_mut(|d| d.insert_temp(id, posted.clone()));
            }
            let edits =
                crate::panels::show(ui, cx, &panel, &mut module, &mut state, rect, Color32::RED);
            changed.extend(edits.params);
            pressed.extend(edits.pressed);
            time.set(module.params[TIME]);
        };
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        let a = point(0.3, 0.5);
        let b = point(0.7, 0.5);
        screen.frame(
            vec![
                Event::PointerMoved(a),
                touch(1, TouchPhase::Start, a),
                button(a, true),
            ],
            &mut draw,
        );
        assert_eq!(
            time.get(),
            0.17,
            "a stationary first touch has not decided between scrub and pinch"
        );
        screen.frame(vec![touch(2, TouchPhase::Start, b)], &mut draw);
        screen.frame(
            vec![
                touch(1, TouchPhase::Move, point(0.1, 0.5)),
                touch(2, TouchPhase::Move, point(0.9, 0.5)),
                Event::PointerMoved(point(0.1, 0.5)),
            ],
            &mut draw,
        );
        let view = screen
            .ctx
            .data(|d| d.get_temp::<View>(view_id.get()))
            .unwrap();
        assert!((view.uv.width() - 0.5).abs() < 1e-5);
        assert_eq!(view.uv.height(), 1.0);
        assert!((view.uv.left() - 0.25).abs() < 1e-5);
        assert_eq!(view.uv.top(), 0.0);
        let horizontal = view.uv;
        screen.frame(
            vec![
                touch(1, TouchPhase::Move, point(0.1, 0.3)),
                touch(2, TouchPhase::Move, point(0.9, 0.7)),
            ],
            &mut draw,
        );
        let view = screen
            .ctx
            .data(|d| d.get_temp::<View>(view_id.get()))
            .unwrap();
        assert_eq!(
            view.uv, horizontal,
            "vertical finger separation does not magnify sample time"
        );
        screen.frame(
            vec![
                touch(1, TouchPhase::Move, point(0.2, 0.6)),
                touch(2, TouchPhase::Move, point(1.0, 0.6)),
            ],
            &mut draw,
        );
        let view = screen
            .ctx
            .data(|d| d.get_temp::<View>(view_id.get()))
            .unwrap();
        assert!(
            (view.uv.left() - 0.2).abs() < 1e-5,
            "moving both fingers pans the visible source"
        );
        assert_eq!(
            view.uv.top(),
            0.0,
            "vertical finger motion never pans frequency"
        );
        screen.frame(
            vec![
                touch(1, TouchPhase::Move, point(0.55, 0.6)),
                touch(2, TouchPhase::Move, point(0.65, 0.6)),
            ],
            &mut draw,
        );
        let view = screen
            .ctx
            .data(|d| d.get_temp::<View>(view_id.get()))
            .unwrap();
        assert_eq!(
            view.uv,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            "zooming out stops at the full source"
        );
        screen.frame(vec![touch(2, TouchPhase::End, point(0.65, 0.6))], &mut draw);
        screen.frame(
            vec![
                touch(1, TouchPhase::Move, point(0.9, 0.6)),
                Event::PointerMoved(point(0.9, 0.6)),
            ],
            &mut draw,
        );
        assert_eq!(
            time.get(),
            0.17,
            "the finger left after a pinch cannot scrub Time"
        );
        screen.frame(
            vec![
                touch(1, TouchPhase::End, point(0.9, 0.6)),
                button(point(0.9, 0.6), false),
            ],
            &mut draw,
        );
        assert_eq!(time.get(), 0.17);
        assert!(
            changed.is_empty(),
            "view gestures do not report audio edits"
        );
        assert!(
            pressed.is_empty(),
            "view gestures do not select an automation control"
        );
        // All fingers are up: a new touch is a normal Time tap again.
        let mut draw = |ui: &mut Ui, cx: &UiCtx| {
            crate::panels::show(ui, cx, &panel, &mut module, &mut state, rect, Color32::RED);
        };
        let tap = point(0.4, 0.5);
        screen.frame(
            vec![
                Event::PointerMoved(tap),
                touch(3, TouchPhase::Start, tap),
                button(tap, true),
            ],
            &mut draw,
        );
        screen.frame(
            vec![touch(3, TouchPhase::End, tap), button(tap, false)],
            &mut draw,
        );
        assert!((module.params[TIME] - 0.4).abs() < 1e-5);
    }

    #[test]
    fn a_time_scrub_inside_a_zoomed_view_selects_the_visible_source_position() {
        let (_pcm, posted) = ready_posted();
        let mut screen = Offscreen::new();
        let mut module = ModuleInstance::new(1, 2);
        let mut state = PanelState::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(650.0, 220.0));
        let plot = plot_rect(rect, metrics().u(1.0));
        let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
        let mut draw = |ui: &mut Ui, cx: &UiCtx| {
            let id = image_id(ui, &module);
            if ui.data(|d| d.get_temp::<Posted>(id)).is_none() {
                ui.data_mut(|d| {
                    d.insert_temp(id, posted.clone());
                    d.insert_temp(
                        id.with("view"),
                        View {
                            uv: Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0)),
                            ..Default::default()
                        },
                    );
                });
            }
            crate::panels::show(ui, cx, &panel, &mut module, &mut state, rect, Color32::RED);
        };
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        screen.click(plot.min + plot.size() * vec2(0.75, 0.5), &mut draw);
        assert!((module.params[TIME] - 0.625).abs() < 1e-5);
    }

    #[test]
    fn view_zoom_stretches_sample_time_and_keeps_frequency_fixed() {
        let plot = Rect::from_min_size(pos2(20.0, 30.0), vec2(600.0, 200.0));
        let anchor = plot.min + plot.size() * vec2(0.3, 0.7);
        let mut view = View::default();
        view.zoom(plot, anchor, anchor, 4.0);
        let source = view.uv.min + vec2(0.3, 0.7) * view.uv.size();
        assert!((source.x - 0.3).abs() < 1e-6);
        assert_eq!(view.uv.top(), 0.0);
        assert_eq!(view.uv.bottom(), 1.0);
        assert_eq!(source.y, 0.7);
        view.zoom(plot, anchor, anchor + vec2(100_000.0, -100_000.0), 1e6);
        assert_eq!(view.uv.size(), vec2(1.0 / 32.0, 1.0));
        assert!(
            view.uv.left() >= 0.0
                && view.uv.top() >= 0.0
                && view.uv.right() <= 1.0
                && view.uv.bottom() <= 1.0
        );
        let before = view.uv;
        view.zoom(plot, anchor, anchor, f32::NAN);
        assert_eq!(view.uv, before);
        view.zoom(plot, anchor, anchor, 0.0);
        assert_eq!(view.uv, before);
    }

    #[test]
    fn frequency_labels_stay_separated_and_do_not_move_during_time_zoom() {
        let image = Image {
            levels: Vec::new(),
            frequencies: Vec::new(),
            low_hz: 50.0,
            high_hz: 24_000.0,
        };
        let plot = Rect::from_min_size(Pos2::ZERO, vec2(500.0, 160.0));
        let spacing = 16.0;
        let full = frequency_ticks(&image, &View::default(), plot, spacing);
        assert!(full.iter().any(|&(hz, _)| hz == 15_000.0));
        for pair in full.windows(2) {
            assert!(pair[0].1 - pair[1].1 >= spacing);
        }
        let zoom = View {
            uv: Rect::from_min_max(pos2(0.2, 0.0), pos2(0.23125, 1.0)),
            ..Default::default()
        };
        let ticks = frequency_ticks(&image, &zoom, plot, spacing);
        assert_eq!(
            ticks, full,
            "time magnification preserves the complete frequency scale"
        );
    }

    #[test]
    fn time_zoom_requests_original_pcm_frames_and_cancels_obsolete_detail() {
        let (_pcm, mut posted) = ready_posted();
        // No worker dispatch is needed to inspect request ownership and completion. Missing source data leaves
        // a newly requested range waiting, as it would while the cache is replacing a sample.
        posted.source = SourceRef::Ram(Weak::new());
        let mut view = View {
            uv: Rect::from_min_max(pos2(0.25, 0.0), pos2(0.5, 1.0)),
            ..Default::default()
        };
        let ctx = eframe::egui::Context::default();
        posted.refine(&ctx, &view);
        let first = posted.detail.as_ref().unwrap();
        assert_eq!(first.range, 511..1025);
        let owner = Arc::downgrade(&first.load);
        posted.refine(&ctx, &view);
        assert!(Arc::ptr_eq(
            &owner.upgrade().unwrap(),
            &posted.detail.as_ref().unwrap().load
        ));
        view.uv = Rect::from_min_max(pos2(0.5, 0.0), pos2(0.75, 1.0));
        posted.refine(&ctx, &view);
        assert!(
            owner.upgrade().is_none(),
            "obsolete worker results have no receiver"
        );
        let current = posted.detail.as_ref().unwrap();
        assert_eq!(current.range, 1023..1537);
        let overview = match &*posted.load.lock().unwrap() {
            Load::Ready(image) => image.clone(),
            _ => panic!("ready overview"),
        };
        *current.load.lock().unwrap() = Load::Ready(overview);
        posted.refine(&ctx, &view);
        assert_eq!(posted.refined.as_ref().unwrap().range, 1023..1537);
        view.fit();
        posted.refine(&ctx, &view);
        assert!(
            posted.detail.is_none(),
            "fit cancels refinement and uses the whole sample"
        );
    }

    #[test]
    fn completed_detail_is_drawn_at_the_correct_original_sample_time() {
        let plot = Rect::from_min_size(pos2(20.0, 30.0), vec2(600.0, 200.0));
        let view = View {
            uv: Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0)),
            ..Default::default()
        };
        let (screen, uv) = detail_rects(100..1101, 100..601, &view, plot).unwrap();
        assert_eq!(screen.left(), plot.left());
        assert_eq!(screen.right(), plot.center().x);
        assert_eq!(screen.top(), plot.top());
        assert_eq!(screen.bottom(), plot.bottom());
        assert_eq!(uv, Rect::from_min_max(pos2(0.5, 0.0), pos2(1.0, 1.0)));
        assert!(detail_rects(100..1101, 100..201, &view, plot).is_none());
    }

    #[test]
    fn a_disabled_img_keeps_the_spectrum_read_only_for_time_scrubs() {
        let (_pcm, posted) = ready_posted();
        let mut module = ModuleInstance::new(1, 2);
        module.params.resize(49, 0.0);
        module.params[48] = 0.25;
        module.params[TIME] = 0.17;
        let mut screen = Offscreen::new();
        let mut state = PanelState::default();
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(650.0, 220.0));
        let plot = plot_rect(rect, metrics().u(1.0));
        let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
        let mut draw = |ui: &mut Ui, cx: &UiCtx| {
            let id = image_id(ui, &module);
            if ui.data(|d| d.get_temp::<Posted>(id)).is_none() {
                ui.data_mut(|d| d.insert_temp(id, posted.clone()));
            }
            let edits =
                crate::panels::show(ui, cx, &panel, &mut module, &mut state, rect, Color32::RED);
            assert!(edits.params.is_empty());
            assert!(edits.pressed.is_none());
        };
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        screen.drag(plot.center(), &[vec2(plot.width() * 0.2, 0.0)], &mut draw);
        assert_eq!(module.params[TIME], 0.17);
        module.params[48] = 0.5;
        let mut changed = Vec::new();
        let mut draw = |ui: &mut Ui, cx: &UiCtx| {
            let edits =
                crate::panels::show(ui, cx, &panel, &mut module, &mut state, rect, Color32::RED);
            changed.extend(edits.params);
        };
        screen.click(plot.center(), &mut draw);
        assert!((module.params[TIME] - 0.5).abs() < 1e-5);
        assert_eq!(
            changed,
            [TIME],
            "IMG editing starts at the same midpoint as audio"
        );
    }

    #[test]
    fn frequency_axis_reprojection_and_plane_colours_use_the_analysed_bins() {
        let mut levels = vec![0; WIDTH * HEIGHT];
        let source_row = HEIGHT / 2;
        levels[source_row * WIDTH..(source_row + 1) * WIDTH].fill(255);
        let mut frequencies = vec![0.0; WIDTH * HEIGHT];
        frequencies[source_row * WIDTH..(source_row + 1) * WIDTH].fill(3000.0);
        let image = Image {
            levels,
            frequencies,
            low_hz: 50.0,
            high_hz: 24_000.0,
        };
        let octave = View {
            hz: false,
            ..Default::default()
        };
        let hz = View::default();
        let octave_pixels = display_image(&image, &octave);
        assert_eq!(octave_pixels.pixels[source_row * WIDTH], TEAL);
        assert_eq!(octave_pixels.pixels[0], DARK);
        let hz_pixels = display_image(&image, &hz);
        assert_ne!(hz_pixels.pixels, octave_pixels.pixels);
        assert_eq!(hz_pixels.pixels[0], DARK);
        for freq in [100.0, 1000.0, 10_000.0] {
            assert!((0.0..=1.0).contains(&hz.frequency_y(&image, freq)));
            assert!((0.0..=1.0).contains(&octave.frequency_y(&image, freq)));
        }
        let freq_octave = View { plane: 1, ..octave };
        let octave_row =
            (freq_octave.frequency_y(&image, 3000.0) * (HEIGHT - 1) as f32).round() as usize;
        let octave_freq_pixels = display_image(&image, &freq_octave);
        assert_ne!(octave_freq_pixels.pixels[octave_row * WIDTH], DARK);
        assert_eq!(octave_freq_pixels.pixels[source_row * WIDTH], DARK);
        let freq_hz = View { plane: 1, ..hz };
        let hz_row = (freq_hz.frequency_y(&image, 3000.0) * (HEIGHT - 1) as f32).round() as usize;
        let hz_freq_pixels = display_image(&image, &freq_hz);
        assert_ne!(hz_freq_pixels.pixels[hz_row * WIDTH], DARK);
        assert_eq!(hz_freq_pixels.pixels[0], DARK);
        assert_eq!(
            octave_freq_pixels.pixels[octave_row * WIDTH],
            hz_freq_pixels.pixels[hz_row * WIDTH]
        );
        let colour = display_image(
            &image,
            &View {
                plane: 2,
                ..freq_octave
            },
        );
        assert_ne!(colour.pixels[octave_row * WIDTH], DARK);
        assert_eq!(colour.pixels[source_row * WIDTH], TEAL);
        assert_eq!(
            colour.pixels[0], DARK,
            "empty sample bins stay dark in the frequency plane"
        );
    }

    #[test]
    fn representative_prefers_the_middle_c_zone_and_the_sounding_velocity() {
        let pcm: Pcm = Arc::new(SampleData::default()).into();
        let zone = |low, high, vel| Zone {
            key_low: low,
            key_high: high,
            vel_high: vel,
            ..Default::default()
        };
        let zones = vec![
            (zone(0, 59, 127), pcm.clone()),
            (zone(60, 72, 50), pcm.clone()),
            (zone(60, 72, 127), pcm),
        ];
        assert_eq!(representative(&zones), Some(2));
        assert_eq!(representative(&[]), None);
    }

    #[test]
    fn the_image_palette_maps_the_actual_sample_intensity() {
        let mut levels = vec![0; WIDTH * HEIGHT];
        levels[1] = 255;
        let image = Image {
            levels,
            frequencies: vec![0.0; WIDTH * HEIGHT],
            low_hz: 20.0,
            high_hz: 24_000.0,
        };
        let out = color_image(
            &image,
            Color32::from_rgb(10, 20, 30),
            Color32::from_rgb(90, 150, 200),
        );
        assert_eq!(out.pixels[0], Color32::from_rgb(10, 20, 30));
        assert_eq!(out.pixels[1], Color32::from_rgb(90, 150, 200));
    }

    #[test]
    fn multisample_spectrum_follows_the_played_zone_and_keeps_it_between_notes() {
        let mut song = Song::default();
        song.add_channel(ChannelKind::Synth(SynthKind::DwSampler));
        song.channels[1].rack.modules[0].file.custom_data =
            Some(crate::sample_cache::tests::dw_cstm(b"@L@\0Keys.sfz"));
        let module = &song.channels[1].rack.modules[0];
        let mut samples = SampleCache::default();
        samples.load(&song, &|path| match path {
            ContentPath::Shorthand { relative, .. } if relative.ends_with(".sfz") => {
                Some(b"<region> sample=a.wav key=60\n<region> sample=b.wav key=72".to_vec())
            }
            _ => Some(wav(&[0, 3000, -3000, 0])),
        });
        let mut screen = Offscreen::new();
        for (zone, expected) in [(None, 0), (Some(1), 1), (None, 1), (Some(0), 0)] {
            screen.frame(vec![], &mut |ui, _| {
                post_image(ui, module, &samples, zone);
                let posted = ui
                    .data(|d| d.get_temp::<Posted>(image_id(ui, module)))
                    .unwrap();
                assert_eq!(posted.identity.zone, expected);
            });
        }
    }

    #[test]
    fn an_unchanged_pcm_reuses_its_image_job_and_a_sample_pick_replaces_it() {
        let mut song = Song::default();
        song.add_channel(ChannelKind::Synth(SynthKind::DwSampler));
        let index = song.channels.len() - 1;
        let module = &mut song.channels[index].rack.modules[0];
        let first_path = ContentPath::Plain("First.wav".into());
        assert!(pick_dw_program(module, &first_path, None));
        let mut samples = SampleCache::default();
        samples.load(&song, &|_| Some(wav(&[0, 3000, -3000, 0])));
        let mut screen = Offscreen::new();
        let mut first = None;
        screen.frame(vec![], &mut |ui, _| {
            let module = &song.channels[index].rack.modules[0];
            post_image(ui, module, &samples, None);
            first = ui.data(|d| d.get_temp::<Posted>(image_id(ui, module)));
        });
        let first = first.unwrap();
        screen.frame(vec![], &mut |ui, _| {
            let module = &song.channels[index].rack.modules[0];
            post_image(ui, module, &samples, None);
            let again = ui
                .data(|d| d.get_temp::<Posted>(image_id(ui, module)))
                .unwrap();
            assert!(Arc::ptr_eq(&first.load, &again.load));
            assert!(again.label.contains("First.wav"));
        });
        let module = &mut song.channels[index].rack.modules[0];
        assert!(pick_dw_program(
            module,
            &ContentPath::Plain("Second.wav".into()),
            None
        ));
        samples.load(&song, &|_| Some(wav(&[3000, 0, -3000, 0])));
        screen.frame(vec![], &mut |ui, _| {
            let module = &song.channels[index].rack.modules[0];
            post_image(ui, module, &samples, None);
            let second = ui
                .data(|d| d.get_temp::<Posted>(image_id(ui, module)))
                .unwrap();
            assert!(!Arc::ptr_eq(&first.load, &second.load));
            assert!(second.label.contains("Second.wav"));
        });
        song.channels[index].rack.modules[0].file.custom_data = None;
        screen.frame(vec![], &mut |ui, _| {
            let module = &song.channels[index].rack.modules[0];
            post_image(ui, module, &samples, None);
            assert!(
                ui.data(|d| d.get_temp::<Posted>(image_id(ui, module)))
                    .is_none()
            );
        });
    }

    #[test]
    fn dragging_the_source_image_reports_time_as_a_real_parameter_edit() {
        let pcm: Pcm = Arc::new(SampleData {
            sample_rate: 48_000,
            left: vec![0.0; 2048].into(),
            ..Default::default()
        })
        .into();
        let image = sample_image::render(&pcm, 0..pcm.frames(), || false).unwrap();
        let posted = Posted {
            source: SourceRef::of(&pcm),
            identity: SourceId {
                pointer: pcm.ptr() as usize,
                start: 0,
                end: pcm.frames(),
                zone: 0,
            },
            label: "Selected.wav".into(),
            sample_rate: 48_000,
            load: Arc::new(Mutex::new(Load::Ready(Arc::new(image)))),
            texture: None,
            detail: None,
            refined: None,
        };
        for (reverse, expected) in [(0.0, 0.75), (1.0, 0.25), (0.25, 0.25)] {
            let mut screen = Offscreen::new();
            let mut module = ModuleInstance::new(1, 2);
            module.params[8] = reverse;
            let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 220.0));
            let plot = plot_rect(rect, metrics().u(1.0));
            let mut state = PanelState::default();
            let mut changed = Vec::new();
            let mut pressed = Vec::new();
            let panel = Panel::new(display(DISPLAY).p(TIME).draw(spectrum));
            let mut draw = |ui: &mut Ui, cx: &UiCtx| {
                let id = image_id(ui, &module);
                if ui.data(|d| d.get_temp::<Posted>(id)).is_none() {
                    ui.ctx().data_mut(|d| d.insert_temp(id, posted.clone()));
                }
                let edits = crate::panels::show(
                    ui,
                    cx,
                    &panel,
                    &mut module,
                    &mut state,
                    rect,
                    Color32::RED,
                );
                changed.extend(edits.params);
                pressed.extend(edits.pressed);
            };
            screen.frame(vec![], &mut draw);
            screen.frame(vec![], &mut draw);
            let from = pos2(plot.left() + plot.width() * 0.25, plot.center().y);
            screen.drag(from, &[vec2(plot.width() * 0.5, 0.0)], &mut draw);
            assert!((module.params[TIME] - expected).abs() < 0.001);
            assert!(!changed.is_empty() && changed.iter().all(|&p| p == TIME));
            assert_eq!(
                pressed,
                [TIME],
                "the initial image press selects the Time control"
            );
            let previous = module.params.clone();
            screen.frame(vec![], &mut |ui, cx| {
                let edits = crate::panels::show(
                    ui,
                    cx,
                    &panel,
                    &mut module,
                    &mut state,
                    rect,
                    Color32::RED,
                );
                assert!(edits.params.is_empty());
                assert!(edits.pressed.is_none());
            });
            assert_eq!(
                module.params, previous,
                "idle paint must not change audio parameters"
            );
        }
    }
}
