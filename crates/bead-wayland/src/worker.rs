// SPDX-License-Identifier: MIT
//! Script/CPU preparation actor; validated candidates cross the draw thread by value.
use crate::{InputRegion, PanelAnchor, SceneSource, UiEvent};
use bead_render::{Rect, Scene};
use std::{
    borrow::Cow,
    collections::VecDeque,
    error::Error,
    sync::{Arc, Weak, mpsc},
    thread::JoinHandle,
};
const STACK_BYTES: usize = 2 * bead_core::cache::MIB;
/// B0577: a shown session (a bar, an open panel) with no job for this long trims like an idle one.
const QUIET_TRIM: std::time::Duration = std::time::Duration::from_secs(5);
fn stack_charge(requested: Option<&str>) -> usize {
    requested
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(STACK_BYTES)
        .max(STACK_BYTES)
}
pub type Factory = Box<dyn FnOnce() -> Result<Box<dyn SceneSource>, String> + Send>;
#[derive(Default)]
struct Mirror {
    retained_bytes: Option<usize>,
    dormant_ready: bool,
    /// Resource jobs the worker had finished when this was read (B0392).
    resource_jobs: u64,
    /// B0547: `Restore`s the worker had staged when this was read.
    restores: u64,
    wakeup_at: Option<std::time::Instant>,
    drag_visuals: Vec<crate::DragVisual>,
    focused_dismiss: bool,
    focused_cancel: bool,
    tracks_origin: bool,
    outside_dismiss: bool,
    scroll_regions: Vec<Rect>,
    scroll_steps: Vec<crate::StepRegion>,
    viewports: Vec<bead_render::ScrollViewport>,
    regions: Vec<InputRegion>,
    surrounding: Option<(String, i32, i32)>,
    sensitive: bool,
    /// `SceneSource::state_revision` when the three shared copies below were read.
    revision: Option<u64>,
    tree: Option<Arc<accesskit::TreeUpdate>>,
    summary: Arc<str>,
    resources: String,
    saved_state: Arc<serde_json::Value>,
}
impl Mirror {
    fn region_at(&self, x: f32, y: f32) -> Option<&InputRegion> {
        self.regions.iter().rev().find(|r| r.contains(x, y))
    }

    /// Read `source` into a new `last`, sharing `last`'s accessibility tree, summary and
    /// saved state while the source's state revision is unchanged, and through an animation
    /// (B0391): every frame commits, but the copies are rebuilt only on the frame that ends it.
    /// B0562: the summary and the resource line are built only when a diagnostic reads them.
    /// B0571: the tree only while an assistive client is active; the first read after it turns
    /// on builds it although the revision is unchanged.
    /// B0586: `hover` is a hover that staged nothing, the only source call since `last` was read.
    /// While the revision, counts and flags hold and no deadline, drag or resource line is live,
    /// `last` is shared: such a hover moves no region, scroll region or focused text (spec 0245).
    fn read(
        source: &dyn SceneSource,
        cache: &bead_render::tree::TreeCache,
        stack_bytes: usize,
        (resource_jobs, restores): (u64, u64),
        (read_summary, read_resources): (bool, bool),
        (animation_frame, hover): (bool, bool),
        last: &mut Arc<Self>,
    ) -> Arc<Self> {
        let _profile = bead_core::profile::Span::new("mirror");
        let _phase = bead_core::profile::Phase::new("mirror");
        let wakeup_at = source.wakeup_at();
        let revision = source.state_revision();
        let active = crate::accessibility::active();
        let retained_bytes = source.warm_retained_bytes().and_then(|bytes| {
            bytes
                .checked_add(stack_bytes)?
                .checked_add(cache.retained_bytes())?
                .checked_add(4096)
        });
        let drag_visuals = source.drag_visuals();
        let (dormant_ready, focused_dismiss) = (source.dormant_ready(), source.focused_dismiss());
        let (focused_cancel, tracks_origin) = (source.focused_cancel(), source.tracks_origin());
        let (outside_dismiss, sensitive) = (source.outside_dismiss(), source.sensitive_input());
        if hover
            && revision.is_some()
            && revision == last.revision
            && wakeup_at.is_none()
            && last.wakeup_at.is_none()
            && drag_visuals.is_empty()
            && last.drag_visuals.is_empty()
            && !read_resources
            && active == last.tree.is_some()
            && (resource_jobs, restores) == (last.resource_jobs, last.restores)
            && retained_bytes == last.retained_bytes
            && (dormant_ready, focused_dismiss) == (last.dormant_ready, last.focused_dismiss)
            && (focused_cancel, tracks_origin) == (last.focused_cancel, last.tracks_origin)
            && (outside_dismiss, sensitive) == (last.outside_dismiss, last.sensitive)
        {
            return last.clone();
        }
        // A kept copy keeps its own revision, so the frame that ends the animation reads anew.
        let same = (revision.is_some() && revision == last.revision)
            || (animation_frame && wakeup_at.is_some());
        let revision = if same { last.revision } else { revision };
        *last = Arc::new(Self {
            dormant_ready,
            resource_jobs,
            restores,
            retained_bytes,
            wakeup_at,
            drag_visuals,
            focused_dismiss,
            focused_cancel,
            tracks_origin,
            outside_dismiss,
            scroll_regions: source.scroll_regions(),
            scroll_steps: source.scroll_step_regions(),
            viewports: source.scroll_viewports(),
            regions: source.input_regions(),
            surrounding: source.surrounding_text(),
            sensitive,
            tree: if !active {
                None
            } else if same && last.tree.is_some() {
                last.tree.clone()
            } else {
                source.accessibility_tree().map(Arc::new)
            },
            summary: if same {
                last.summary.clone()
            } else if read_summary {
                source.state_summary().into()
            } else {
                Arc::default()
            },
            resources: if read_resources {
                source.resource_counts()
            } else {
                String::new()
            },
            saved_state: if same {
                last.saved_state.clone()
            } else {
                Arc::new(source.saved_state())
            },
            revision,
        });
        last.clone()
    }
}
#[derive(Clone, Copy, Debug)]
enum Phase {
    Ready,
    Accepted,
    Settled,
    Failed,
}
pub struct Packet {
    resume: bool,
    animation_frame: bool,
    phase: Phase,
    token: u64,
    scene: Option<Arc<Scene>>,
    mirror: Option<Arc<Mirror>>,
    error: Option<String>,
    reload: bool,
    /// The staged palette last, after the queued ones it replaced (B0332).
    wallpaper_palette: Option<Vec<std::collections::BTreeMap<String, [u8; 4]>>>,
}
impl std::fmt::Debug for Packet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPacket")
            .field("phase", &self.phase)
            .field("token", &self.token)
            .finish()
    }
}
impl Packet {
    pub fn resumed(&self) -> bool {
        self.resume && matches!(self.phase, Phase::Accepted) && self.error.is_none()
    }
    pub fn resume_failed(&self) -> bool {
        self.resume && (matches!(self.phase, Phase::Failed) || self.error.is_some())
    }
    pub fn has_error(&self) -> bool {
        self.error.is_some()
    }
    pub fn is_reload(&self) -> bool {
        self.reload
    }
    pub fn wallpaper_palette(&self) -> Option<&std::collections::BTreeMap<String, [u8; 4]>> {
        self.wallpaper_palette.as_ref()?.last()
    }
    /// Every palette this packet settles, in send order: a replaced one settles with its
    /// replacement, just before it, so a fence sees the same acks, later but never earlier.
    pub(crate) fn wallpaper_palettes(&self) -> &[std::collections::BTreeMap<String, [u8; 4]>] {
        self.wallpaper_palette.as_deref().unwrap_or_default()
    }
    pub fn is_accepted(&self) -> bool {
        matches!(self.phase, Phase::Accepted)
    }
    pub fn is_settled(&self) -> bool {
        matches!(self.phase, Phase::Settled)
    }
    pub fn is_failed(&self) -> bool {
        matches!(self.phase, Phase::Failed)
    }
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}
#[derive(Debug)]
pub struct ResourceRetirement(std::sync::Mutex<Option<mpsc::Sender<Result<(), String>>>>);
impl ResourceRetirement {
    pub fn finish(&self, result: Result<(), String>) {
        if let Ok(mut response) = self.0.lock()
            && let Some(response) = response.take()
        {
            let _ = response.send(result);
        }
    }
}
enum Job {
    PrepareImages(Vec<Arc<bead_render::tree::ImagePayload>>),
    PrepareCpu(Arc<bead_render::tree::CpuPreparation>),
    ReleasePrepared(Vec<Weak<bead_render::tree::Frame>>),
    RestoreImagePolicy,
    PanelCenter(Option<f32>),
    PanelForm(bool),
    InitialModel(std::collections::BTreeMap<String, bead_core::Value>),
    PanelAnchor(Option<PanelAnchor>),
    Presented(u64),
    Idle(bool),
    FrameInterval(std::time::Duration),
    SlideFinished(bool),
    Stage(UiEvent, Vec<f32>),
    /// A held key's repeat (B0332): dropped while an earlier one is still queued.
    Repeat(UiEvent, Vec<f32>),
    /// B0416: a parked view's palette, baked although it is closed; no fence counts it.
    Dormant(UiEvent, Vec<f32>),
    Resume(Vec<f32>),
    ContentScroll(UiEvent, Vec<f32>),
    Viewport(u32, u32),
    Watch(Box<dyn Fn(Result<(), String>) + Send>),
    Ack(u64, Result<(), String>),
    /// B0599: a scene the window replaced. The worker built it and drops it between jobs.
    Discard(Arc<Scene>),
    Stop,
}
/// One window of worker CPU, printed as `WORKER_BUSY` only when it ran hot (B0296).
struct BusyWindow {
    seconds: u64,
    min_pct: f64,
    start: Option<std::time::Instant>,
    cpu_ns: u64,
    jobs: u32,
    animation: u32,
    /// Per kind: jobs, thread CPU, and the luau and layout phase CPU (B0402).
    kinds: std::collections::HashMap<String, (u32, u64, [u64; 2])>,
    keys: std::collections::HashMap<String, u32>,
    /// B0332: queued palettes replaced by a newer one, and key repeats dropped.
    palettes: u32,
    repeats: u32,
    /// B0384: thread CPU spent baking and rasters built, to split bake from stage.
    bake_ns: u64,
    rasters: usize,
    /// B0388: thread CPU by phase (session, luau, layout, mirror) and PrepareCpu jobs run.
    phases: [u64; 4],
    cpu_preps: u32,
}
impl BusyWindow {
    fn new(seconds: u64, min_pct: f64) -> Self {
        // Diagnostic arms only: BEAD_WORKER_BUSY_MIN_PCT replaces every window's threshold.
        static OVERRIDE: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
        let min_pct = OVERRIDE
            .get_or_init(|| {
                std::env::var("BEAD_WORKER_BUSY_MIN_PCT")
                    .ok()
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(min_pct);
        Self {
            seconds,
            min_pct,
            start: None,
            cpu_ns: 0,
            jobs: 0,
            animation: 0,
            kinds: Default::default(),
            keys: Default::default(),
            palettes: 0,
            repeats: 0,
            bake_ns: 0,
            rasters: 0,
            phases: [0; 4],
            cpu_preps: 0,
        }
    }
    /// Add one finished job that began at `at`; the line body when its window closed hot.
    fn record(
        &mut self,
        at: std::time::Instant,
        kind: &str,
        cpu_ns: u64,
        phases: [u64; 4],
        animation: bool,
        keys: &[String],
    ) -> Option<String> {
        let start = *self.start.get_or_insert(at);
        let wall = at.saturating_duration_since(start);
        let line = (wall.as_secs() >= self.seconds).then(|| {
            let pct = self.cpu_ns as f64 / wall.as_nanos() as f64 * 100.;
            let mut top = self.kinds.drain().collect::<Vec<_>>();
            top.sort_by(|a, b| b.1.1.cmp(&a.1.1).then_with(|| a.0.cmp(&b.0)));
            top.truncate(3);
            let ms = |ns: u64| ns / 1_000_000;
            let split = top
                .iter()
                .map(|(kind, (_, _, [luau, layout]))| {
                    format!("{kind}:{}/{}", ms(*luau), ms(*layout))
                })
                .collect::<Vec<_>>()
                .join(",");
            let top = top
                .iter()
                .map(|(kind, (n, ns, _))| format!("{kind}:{n}:{}", ms(*ns)))
                .collect::<Vec<_>>()
                .join(",");
            let key = self
                .keys
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(key, n)| format!(" top_key={key}:{n}"))
                .unwrap_or_default();
            let absorbed = if self.palettes + self.repeats > 0 {
                format!(
                    " coalesced_palette={} dropped_repeats={}",
                    self.palettes, self.repeats
                )
            } else {
                String::new()
            };
            (pct >= self.min_pct).then(|| {
                format!(
                    "window_s={} cpu_pct={pct:.0} jobs={} top={top} animation_packets={} bake_ms={} rasters={} session_ms={} luau_ms={} layout_ms={} mirror_ms={} cpu_preps={} top_phases={split}{key}{}",
                    wall.as_secs(),
                    self.jobs,
                    self.animation,
                    self.bake_ns / 1_000_000,
                    self.rasters,
                    self.phases[0] / 1_000_000,
                    self.phases[1] / 1_000_000,
                    self.phases[2] / 1_000_000,
                    self.phases[3] / 1_000_000,
                    self.cpu_preps,
                    absorbed
                )
            })
        });
        if line.is_some() {
            *self = Self::new(self.seconds, self.min_pct);
            self.start = Some(at);
        }
        // B0586: a kind already counted is found by reference, not copied.
        let entry = match self.kinds.get_mut(kind) {
            Some(entry) => entry,
            None => self.kinds.entry(kind.into()).or_default(),
        };
        for key in keys {
            *self.keys.entry(key.clone()).or_default() += 1;
        }
        entry.0 += 1;
        entry.1 += cpu_ns;
        entry.2[0] += phases[1];
        entry.2[1] += phases[2];
        for (total, ns) in self.phases.iter_mut().zip(phases) {
            *total += ns;
        }
        self.cpu_ns += cpu_ns;
        self.jobs += 1;
        self.animation += u32::from(animation);
        line.flatten()
    }
}
/// The leading identifier of a `Debug` value: formatting stops at the first other character.
struct Ident(String);
impl std::fmt::Write for Ident {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        for c in text.chars() {
            if !(c.is_alphanumeric() || c == '_') {
                return Err(std::fmt::Error);
            }
            self.0.push(c);
        }
        Ok(())
    }
}
fn event_kind(event: &UiEvent) -> String {
    let mut name = Ident(String::new());
    let _ = std::fmt::write(&mut name, format_args!("{event:?}"));
    match event {
        UiEvent::Output(_, _, inner)
        | UiEvent::Panel(_, inner)
        | UiEvent::Window(_, inner)
        | UiEvent::Overlay(_, inner)
        | UiEvent::Canvas(_, inner) => format!("{}/{}", name.0, event_kind(inner)),
        _ => name.0,
    }
}
/// Store keys a model update names (keys only, never values).
fn model_keys(job: &Job) -> Vec<String> {
    match job {
        Job::Stage(UiEvent::Model(values), _) => values.keys().cloned().collect(),
        _ => Vec::new(),
    }
}
/// B0586: a job's `WORKER_BUSY` kind, static for the common ones.
type JobKind = Cow<'static, str>;
fn job_kind(job: &Job) -> JobKind {
    match job {
        // B0586: the kinds a pointer motion or a frame stages are static: no copy per job.
        Job::Stage(UiEvent::Hover { .. }, _) => "Stage/Hover".into(),
        Job::Stage(UiEvent::Drag { .. }, _) => "Stage/Drag".into(),
        Job::Stage(UiEvent::LocalDrag { .. }, _) => "Stage/LocalDrag".into(),
        Job::Stage(UiEvent::Model(_), _) => "Stage/Model".into(),
        Job::Stage(event, _) | Job::Repeat(event, _) => {
            format!("Stage/{}", event_kind(event)).into()
        }
        Job::Dormant(event, _) => format!("Dormant/{}", event_kind(event)).into(),
        Job::ContentScroll(event, _) => format!("ContentScroll/{}", event_kind(event)).into(),
        Job::Resume(_) => "Resume".into(),
        Job::PrepareImages(_) => "PrepareImages".into(),
        Job::PrepareCpu(_) => "PrepareCpu".into(),
        _ => "Other".into(),
    }
}
// Pointer positions are replaceable only within the same gesture. Every other
// job is an ordering barrier (especially press, release and model updates).
fn enqueue(queue: &mut VecDeque<Job>, mut job: Job) -> bool {
    let counted = matches!(
        &job,
        Job::Stage(..) | Job::ContentScroll(..) | Job::Resume(..) | Job::Repeat(..)
    );
    let mut combined = false;
    // Combine content travel before doing layout, without combining wheel actions
    // on volume/workspace/tray controls or crossing an input/acknowledgement barrier.
    if let (Some(Job::ContentScroll(previous, old_scales)), Job::ContentScroll(next, scales)) =
        (queue.back(), &mut job)
        && old_scales == scales
    {
        let pair = match (previous, next) {
            (
                UiEvent::Scroll {
                    x: ax,
                    y: ay,
                    delta: a,
                },
                UiEvent::Scroll {
                    x: bx,
                    y: by,
                    delta: b,
                },
            )
            | (
                UiEvent::HorizontalScroll {
                    x: ax,
                    y: ay,
                    delta: a,
                },
                UiEvent::HorizontalScroll {
                    x: bx,
                    y: by,
                    delta: b,
                },
            ) if ax == bx && ay == by && a.signum() == b.signum() => Some((*a, b)),
            _ => None,
        };
        if let Some((previous, next)) = pair {
            *next += previous;
            queue.pop_back();
            combined = true;
        }
    }
    let replace = match (queue.back(), &job) {
        (Some(Job::FrameInterval(_)), Job::FrameInterval(_)) => true,
        (Some(Job::Stage(UiEvent::Hover { .. }, _)), Job::Stage(UiEvent::Hover { .. }, _))
        | (Some(Job::Stage(UiEvent::Drag { .. }, _)), Job::Stage(UiEvent::Drag { .. }, _))
        | (
            Some(Job::Stage(UiEvent::LocalDrag { .. }, _)),
            Job::Stage(UiEvent::LocalDrag { .. }, _),
        ) => true,
        (
            Some(Job::Stage(UiEvent::MotionAction { name: previous, .. }, _)),
            Job::Stage(UiEvent::MotionAction { name, .. }, _),
        ) => previous == name,
        // A host wakeup carries no data: one staging after a burst reads the same live state.
        (Some(Job::Stage(UiEvent::Model(old), _)), Job::Stage(UiEvent::Model(new), _)) => {
            old.is_empty() && new.is_empty()
        }
        _ => false,
    };
    if replace {
        queue.pop_back();
    }
    queue.push_back(job);
    counted && (replace || combined)
}
fn complete_pending(pending: &std::sync::atomic::AtomicUsize) {
    let _ = pending.try_update(
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
        |count| Some(count.saturating_sub(1)),
    );
}
/// What the queue absorbed (B0332): the palettes a newer queued one replaced (they settle with
/// it), and the `WORKER_BUSY` counts of those and of dropped key repeats.
#[derive(Default)]
struct Absorbed {
    palettes: Vec<std::collections::BTreeMap<String, [u8; 4]>>,
    replaced: u32,
    repeats: u32,
}
fn enqueue_pending(
    queue: &mut VecDeque<Job>,
    job: Job,
    pending: &std::sync::atomic::AtomicUsize,
    absorbed: &mut Absorbed,
) {
    match &job {
        // A held key waits behind at most one repeat; presses and other jobs are never dropped.
        Job::Repeat(..) if queue.iter().any(|queued| matches!(queued, Job::Repeat(..))) => {
            absorbed.repeats += 1;
            complete_pending(pending);
            return;
        }
        // A palette is a full overlay on the base palette: only the newest queued one is staged.
        Job::Stage(UiEvent::WallpaperPalette(_), _) => queue.retain_mut(|queued| {
            let Job::Stage(UiEvent::WallpaperPalette(palette), _) = queued else {
                return true;
            };
            absorbed.palettes.push(std::mem::take(palette));
            absorbed.replaced += 1;
            complete_pending(pending);
            false
        }),
        // B0599: a discarded scene is no job: it drops here, so it never bars a coalesce.
        Job::Discard(_) => return,
        _ => {}
    }
    if enqueue(queue, job) {
        complete_pending(pending);
    }
}

pub struct Source {
    factory: Option<Factory>,
    sender: Option<mpsc::Sender<Job>>,
    thread: Option<JoinHandle<()>>,
    mirror: Arc<Mirror>,
    scales: Vec<f32>,
    image_policy: bead_render::tree::ImagePolicy,
    preparation_retry: bool,
    retired: Arc<std::sync::atomic::AtomicBool>,
    /// Set by the worker thread before it reports a failed factory or a panic (B0345).
    dead: Arc<std::sync::atomic::AtomicBool>,
    token: u64,
    accepted: bool,
    frame_pending: bool,
    pending: Arc<std::sync::atomic::AtomicUsize>,
    /// B0534: every counted job ever sent; with `pending` it gives the answered count.
    sent: std::sync::atomic::AtomicU64,
    poisoned: bool,
    reported: Option<String>,
    /// Resource jobs sent: parking waits for a mirror read after the worker finished them all.
    resource_jobs: u64,
    /// B0547: the last `Restore` staged, and how many were: until a mirror read after the worker
    /// staged them all comes back, its state is the saved state (the mirror holds an older one).
    restoring: Option<serde_json::Value>,
    restores: u64,
    /// B0562: (summary, resource line) for mirror reads; only diagnostics print them: the
    /// summary under verbose logging or `BEAD_PRIVATE_INPUT_PROOF`, the resources under verbose.
    diagnostics: (bool, bool),
    /// B0599: shared with the window that draws them (`stage_shared`), never deep-copied there.
    current: Arc<Scene>,
    candidate: Option<Arc<Scene>>,
    viewport: Option<(u32, u32)>,
    frame_interval: Option<std::time::Duration>,
    label: String,
}
impl Source {
    pub fn new(factory: Factory, fallback: Scene) -> Self {
        Self {
            factory: Some(factory),
            sender: None,
            thread: None,
            mirror: Arc::new(Mirror::default()),
            image_policy: bead_render::tree::ImagePolicy::Dense,
            preparation_retry: false,
            retired: Default::default(),
            dead: Default::default(),
            scales: vec![1.],
            token: 0,
            accepted: false,
            frame_pending: false,
            pending: Default::default(),
            sent: Default::default(),
            poisoned: false,
            reported: None,
            resource_jobs: 0,
            restoring: None,
            restores: 0,
            diagnostics: (
                bead_core::profile::verbose()
                    || std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some(),
                bead_core::profile::verbose(),
            ),
            current: Arc::new(fallback),
            candidate: None,
            viewport: None,
            frame_interval: None,
            label: "worker".into(),
        }
    }
    /// Names this worker in its `WORKER_BUSY` line.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }
    pub fn with_image_policy(mut self, policy: bead_render::tree::ImagePolicy) -> Self {
        self.image_policy = policy;
        self
    }
    /// Ready and Accepted packets both carry a staging error, and a broken view fails again
    /// on later events: report each distinct error once until a clean frame is accepted.
    /// The host reports `Failed` errors itself when `stage` returns them.
    fn report(&mut self, packet: &Packet) -> bool {
        let Some(error) = &packet.error else {
            if packet.is_accepted() {
                self.reported = None;
            }
            return false;
        };
        let new = self.reported.as_ref() != Some(error);
        self.reported = Some(error.clone());
        new && !packet.is_failed()
    }
    fn send(&self, job: Job) -> Result<(), Box<dyn Error>> {
        self.sender
            .as_ref()
            .ok_or("script worker not started")?
            .send(job)
            .map_err(|_| "script worker disconnected".into())
    }
    /// Send a job whose packet (or its absorption into the queue) releases a pending credit.
    fn send_counted(&self, job: Job) -> Result<Option<Scene>, Box<dyn Error>> {
        self.pending
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.sent.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if let Err(error) = self.send(job) {
            complete_pending(&self.pending);
            return Err(error);
        }
        Ok(None)
    }
}
impl Source {
    /// Stop the worker; the returned handle finishes once its last job and session drop are done.
    fn stop(&mut self) -> Option<JoinHandle<()>> {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(Job::Stop);
        }
        self.thread.take()
    }
    /// `SceneSource::stage`, with the scene shared with the candidate (B0599): the window
    /// draws it as is, and only `stage` copies it for hosts that own their scene.
    pub(crate) fn stage_shared(
        &mut self,
        event: UiEvent,
    ) -> Result<Option<Arc<Scene>>, Box<dyn Error>> {
        if let UiEvent::ResourcesPrepared(result) = event {
            // B0553: a candidate whose image a budget refused stages without it; its draw asks
            // again (B0545). Before, an error scene, and a resuming panel restarted cold.
            if let Err(error) = result
                && !budget_refusal(&error)
            {
                return Err(error.into());
            }
            self.preparation_retry = false;
            return Ok(self.candidate.clone());
        }
        if let UiEvent::Worker(packet) = event {
            if packet.has_error() {
                self.poisoned = true;
            } else if packet.is_accepted() {
                self.poisoned = false;
            }
            if matches!(
                packet.phase,
                Phase::Accepted | Phase::Settled | Phase::Failed
            ) {
                complete_pending(&self.pending);
            }
            self.token = packet.token;
            if packet.animation_frame
                && matches!(
                    packet.phase,
                    Phase::Accepted | Phase::Settled | Phase::Failed
                )
            {
                self.frame_pending = false;
            }
            if let Some(mirror) = &packet.mirror {
                self.mirror = mirror.clone();
                if mirror.restores >= self.restores {
                    self.restoring = None;
                }
            }
            if self.report(&packet) {
                eprintln!("UI_ERROR {}", packet.error.as_deref().unwrap_or_default());
            }
            match packet.phase {
                Phase::Failed => {
                    self.retired
                        .store(false, std::sync::atomic::Ordering::Release);
                    return Err(packet
                        .error
                        .clone()
                        .unwrap_or_else(|| "worker failed".into())
                        .into());
                }
                Phase::Settled => return Ok(None),
                Phase::Ready => self.accepted = false,
                Phase::Accepted => self.accepted = true,
            }
            let scene = Arc::try_unwrap(packet)
                .map(|packet| packet.scene)
                .unwrap_or_else(|packet| packet.scene.clone());
            if scene.is_none() && self.accepted {
                // Accepting the Ready packet's candidate: it was delivered once already.
                return Ok(self.candidate.clone());
            }
            self.candidate = scene.clone();
            return Ok(scene);
        }
        if matches!(&event, UiEvent::Model(values) if values.is_empty())
            && self.mirror.wakeup_at.is_some()
        {
            if self.frame_pending {
                return Ok(None);
            }
            self.frame_pending = true;
        }
        if let UiEvent::Restore(state) = &event {
            (self.restoring, self.restores) = (Some(state.clone()), self.restores + 1);
        }
        let content_scroll = match &event {
            UiEvent::Scroll { x, y, .. } | UiEvent::HorizontalScroll { x, y, .. } => self
                .mirror
                .scroll_regions
                .iter()
                .any(|r| *x >= r.x && *y >= r.y && *x < r.x + r.w && *y < r.y + r.h),
            _ => false,
        };
        self.send_counted(if content_scroll {
            Job::ContentScroll(event, self.scales.clone())
        } else {
            Job::Stage(event, self.scales.clone())
        })?;
        Ok(None)
    }
    /// B0599: the window's replaced scene goes back to the worker, which drops it between jobs.
    pub(crate) fn discard(&self, scene: Arc<Scene>) {
        let _ = self.send(Job::Discard(scene));
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        // B0205: a worker only sees Stop between jobs, and dropping its session frees the
        // whole view. Joining here blocked the UI thread for up to ~0.5 s live when a panel
        // was replaced mid-stage; a reaper thread joins and returns the freed heap instead.
        if let Some(worker) = self.stop() {
            let _ = std::thread::Builder::new()
                .name("bead-reap".into())
                .spawn(move || {
                    let _ = worker.join();
                    #[cfg(all(target_os = "linux", target_env = "gnu"))]
                    unsafe {
                        libc::malloc_trim(0);
                    }
                });
        }
    }
}
fn bake(
    cache: &mut bead_render::tree::TreeCache,
    scene: &mut Scene,
    scales: &[f32],
    hand_off: bool,
) -> Result<(), String> {
    scene.prepared.clear();
    cache.hand_off_edges = hand_off;
    cache.retain_scales(scales);
    for &scale in scales {
        cache.prepare(scene, scale).map_err(|e| e.to_string())?;
        if let Some(frame) = cache.frame.clone() {
            if bead_core::profile::enabled() {
                let image_bytes: usize = frame
                    .items
                    .iter()
                    .filter(|item| matches!(item.primitive, bead_render::Primitive::Image { .. }))
                    .filter_map(|item| item.raster.as_ref())
                    .map(|raster| raster.pixels.data().len())
                    .sum();
                let encoded_bytes: usize = scene.asset_data.values().map(|bytes| bytes.len()).sum();
                let images = frame
                    .items
                    .iter()
                    .filter(|item| matches!(item.primitive, bead_render::Primitive::Image { .. }))
                    // Fully clipped descriptions intentionally need no raster.
                    .filter(|item| {
                        item.clip.is_none_or(|clip| {
                            let visible = bead_render::tree::rect(&item.primitive).intersect(clip);
                            visible.w > 0. && visible.h > 0.
                        })
                    });
                let image_count = images.clone().count();
                let missing_images = images
                    .filter(|item| item.raster.is_none() && item.image.is_none())
                    .count();
                bead_core::vprintln!(
                    "UI_IMAGE_BYTES scale={scale} raster_bytes={image_bytes} encoded_bytes={encoded_bytes} images={image_count} missing={missing_images} thread={:?}",
                    std::thread::current().id()
                );
            }
            scene.prepared.insert(scale.to_bits(), frame);
        }
    }
    Ok(())
}
/// B0390: a panel fallback's one-shot bake off the main thread: the worker's bake on a fresh
/// cache, which ends here; only the prepared frames it returns live on.
pub(crate) fn bake_fallback(
    mut scene: Scene,
    scales: &[f32],
    policy: bead_render::tree::ImagePolicy,
) -> Result<std::collections::BTreeMap<u32, Arc<bead_render::tree::Frame>>, String> {
    let mut cache = bead_render::tree::TreeCache::default().with_image_policy(policy);
    bake(&mut cache, &mut scene, scales, true)?;
    Ok(scene.prepared)
}
/// B0605: whether a bake hands its edge templates to the presenter. A body that moved at rest
/// (the open slide finished, no visibility change since) while a newer bake is armed hands off
/// none: that frame is posed at rest, and a reveal pose of it builds its own (the same pixels).
fn hands_off(at_rest: bool, armed: bool, body: Option<Rect>, last: &mut Option<Rect>) -> bool {
    let moved = std::mem::replace(last, body) != body;
    !(at_rest && armed && moved)
}
/// B0545: an image a budget refused; the draw that meets it asks again, so it is no failure.
pub(crate) fn budget_refusal(error: &str) -> bool {
    error.contains("cache byte budget exceeded")
}
fn prepare_resource_job(
    job: Job,
    cache: &mut bead_render::tree::TreeCache,
    policy: bead_render::tree::ImagePolicy,
) -> Result<Result<(), String>, Job> {
    match job {
        Job::PrepareImages(images) => {
            let mut result = Ok(());
            for image in images {
                let error = image.prepare().err().map(|error| error.to_string());
                image.finish_request(error.clone());
                // B0545: an image that failed for good just draws nothing; only a refusal is an error.
                if let Some(error) = error.filter(|e| budget_refusal(e)) {
                    result = Err(error);
                }
            }
            Ok(result)
        }
        Job::PrepareCpu(request) => {
            // B0396: Dense already paints on CPU; the snapshot's cache would drop the warm rasters.
            if policy == bead_render::tree::ImagePolicy::Dense {
                return Ok(request.prepare().map(drop));
            }
            let result = request.prepare();
            let frame = cache.frame.take();
            // B0332: an empty cache keeps the worker's own image policy. B0336: an adopted CPU
            // cache stays Dense, so the next bakes give the CPU presenter rasters it can paint;
            // `RestoreImagePolicy` brings the worker's policy back once the companion is on GL.
            *cache = bead_render::tree::TreeCache::default().with_image_policy(policy);
            let result = result.map(|prepared| {
                if let Some(mut prepared) = prepared {
                    // ReleasePrepared names the source frame, which can still
                    // be a native recipe while its CPU pixels are already warm.
                    prepared.frame = frame;
                    *cache = prepared;
                }
            });
            Ok(result)
        }
        job => Err(job),
    }
}
/// The next job. B0377: between frames, while none waits, hydrate the frame's zero-opacity images
/// one by one, so they are ready before they show and never hold the frame that hides them.
fn next_job(
    receiver: &mpsc::Receiver<Job>,
    cache: &bead_render::tree::TreeCache,
    drained: &mut dyn FnMut(),
) -> Result<Job, mpsc::RecvError> {
    let mut hydrated = false;
    while let Some(image) = cache.next_prefetch() {
        match receiver.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                hydrated = true;
                if let Err(error) = image.prepare() {
                    image.finish_request(Some(error.to_string()));
                }
            }
            job => return job.map_err(|_| mpsc::RecvError),
        }
    }
    if hydrated {
        drained();
    }
    receiver.recv()
}
/// B0577: how long to wait for a job before the trim a bake made due: 250 ms once idle, and
/// `QUIET_TRIM` while shown unless a deadline (animation, pose) or an image to hydrate is live.
fn quiet(
    needs_trim: bool,
    idle: bool,
    source: &dyn SceneSource,
    cache: &bead_render::tree::TreeCache,
) -> Option<std::time::Duration> {
    if !needs_trim {
        None
    } else if idle {
        Some(std::time::Duration::from_millis(250))
    } else {
        (source.wakeup_at().is_none() && cache.next_prefetch().is_none()).then_some(QUIET_TRIM)
    }
}
fn release_cached_prepared(
    cache: &mut bead_render::tree::TreeCache,
    expected: &[Weak<bead_render::tree::Frame>],
) -> bool {
    let Some(frame) = cache.frame.as_ref() else {
        return false;
    };
    let current = Arc::downgrade(frame);
    if !expected.iter().any(|frame| frame.ptr_eq(&current)) {
        return false;
    }
    cache.release_pixel_storage();
    true
}
impl SceneSource for Source {
    fn warm_retained_bytes(&self) -> Option<usize> {
        self.mirror.retained_bytes
    }
    fn dormant_ready(&self) -> bool {
        !self.poisoned
            && self.mirror.resource_jobs == self.resource_jobs
            && self.mirror.dormant_ready
            && self.pending.load(std::sync::atomic::Ordering::Acquire) == 0
            && self.candidate.is_none()
            && !self.retired.load(std::sync::atomic::Ordering::Acquire)
    }
    fn resume(&mut self) -> Result<Option<Scene>, Box<dyn Error>> {
        self.send_counted(Job::Resume(self.scales.clone()))
    }

    fn wakeup_at(&self) -> Option<std::time::Instant> {
        if self.frame_pending {
            None
        } else {
            self.mirror.wakeup_at
        }
    }
    fn resources_retired(&self) -> bool {
        self.retired.load(std::sync::atomic::Ordering::Acquire)
    }
    fn preparation_retry_pending(&self) -> bool {
        self.preparation_retry
    }
    fn prepare_cpu(
        &mut self,
        request: Arc<bead_render::tree::CpuPreparation>,
    ) -> Result<(), Box<dyn Error>> {
        self.preparation_retry |= self.candidate.is_some();
        if request.mark_requested() {
            // Resource jobs can grow the baker after its mirrored byte snapshot (B0392).
            self.send(Job::PrepareCpu(request))?;
            self.resource_jobs += 1;
        }
        Ok(())
    }

    fn release_prepared(&mut self, scene: &Scene) {
        let matching = scene
            .prepared
            .iter()
            .filter_map(|(scale, frame)| {
                self.current
                    .prepared
                    .get(scale)
                    .filter(|current| Arc::ptr_eq(current, frame))
                    .map(|current| (*scale, Arc::downgrade(current)))
            })
            .collect::<Vec<_>>();
        if matching.is_empty() {
            return;
        }
        for (scale, _) in &matching {
            Arc::make_mut(&mut self.current).prepared.remove(scale);
        }
        let _ = self.send(Job::ReleasePrepared(
            matching.into_iter().map(|(_, frame)| frame).collect(),
        ));
    }

    fn prepare_images(
        &mut self,
        images: Vec<Arc<bead_render::tree::ImagePayload>>,
    ) -> Result<(), Box<dyn Error>> {
        self.preparation_retry |= self.candidate.is_some();
        let images = images
            .into_iter()
            .filter(|image| image.pending() && image.mark_requested())
            .collect::<Vec<_>>();
        if images.is_empty() {
            return Ok(());
        }
        if let Err(error) = self.send(Job::PrepareImages(images.clone())) {
            for image in images {
                image.finish_request(None);
            }
            return Err(error);
        }
        self.resource_jobs += 1;
        Ok(())
    }

    fn deferred_updates(&self) -> bool {
        true
    }
    fn wallpaper_palette_pending(&self) -> bool {
        true
    }
    fn dormant_palette(
        &mut self,
        palette: std::collections::BTreeMap<String, [u8; 4]>,
    ) -> Result<(), Box<dyn Error>> {
        let palette = UiEvent::WallpaperPalette(palette);
        self.send_counted(Job::Dormant(palette, self.scales.clone()))
            .map(drop)
    }
    fn services(&mut self, wakeup: Box<dyn Fn(UiEvent) + Send + Sync>) {
        let Some(factory) = self.factory.take() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.sender = Some(sender);
        bead_core::profile::mark("worker_spawn");
        let image_policy = self.image_policy;
        let label = self.label.clone();
        let retired = self.retired.clone();
        let dead = self.dead.clone();
        let pending = self.pending.clone();
        let diagnostics = self.diagnostics;
        // Leave Rust's stack-size policy intact; only admission accounting reads
        // the request, conservatively charging at least the ordinary default.
        let stack_bytes = stack_charge(std::env::var("RUST_MIN_STACK").ok().as_deref());
        self.thread = Some(std::thread::Builder::new().name("bead-worker".into()).spawn(move || {
            bead_core::profile::mark("worker_started");
            let wakeup: Arc<dyn Fn(UiEvent) + Send + Sync> = Arc::from(wakeup);
            let report = wakeup.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let factory_started = bead_core::profile::monotonic_ns();
                let mut source = match factory() {
                    Ok(source) => source,
                    Err(error) => {
                        dead.store(true, std::sync::atomic::Ordering::Release);
                        wakeup(UiEvent::Worker(Arc::new(Packet {
                            resume: false,
                            animation_frame: false,
                            phase: Phase::Failed,
                            token: 0,
                            scene: None,
                            mirror: None,
                            error: Some(error),
                            reload: false,
                            wallpaper_palette: None,
                        })));
                        return;
                    }
                };
                bead_core::profile::mark("runtime_ready");
                bead_core::profile::trace("worker_session", || {
                    format!(
                        "wall_ms={:.3} thread_cpu_ms={:.3}",
                        bead_core::profile::monotonic_ns().saturating_sub(factory_started) as f64
                            / 1e6,
                        bead_core::profile::thread_cpu_ns() as f64 / 1e6
                    )
                });
                let service_wakeup = wakeup.clone();
                source.services(Box::new(move |event| service_wakeup(event)));
                let mut cache =
                    bead_render::tree::TreeCache::default().with_image_policy(image_policy);
                let mut queue = VecDeque::new();
                let mut token = 0;
                // B0573: the key of the frame the last bake prepared (worker_scene same_frame).
                let mut last_key = None;
                let mut idle = false;
                // B0363: once an open scene was staged, a close must reach the host before stages settle.
                let mut opened = false;
                let mut needs_trim = false;
                // B0605: whether the open slide finished (no visibility change since), and the
                // body of the last bake (`hands_off`).
                let (mut at_rest, mut last_body) = (false, None);
                let mut accepted_resource_revision = None;
                let mut mirrored = Arc::new(Mirror::default());
                // B0586: whether the last source call read `mirrored` (a no-op hover may share it).
                let mut read_last = false;
                // Stretches (30 s at 25%) and the steady idle tick (10 min at 1%).
                let mut busy = [BusyWindow::new(30, 25.), BusyWindow::new(600, 1.)];
                let mut absorbed = Absorbed::default();
                let mut cpu_preps = 0u32;
                let mut resource_jobs = 0u64;
                let mut restores = 0u64; // B0547: `Restore`s staged, for the mirror
                let mut scales = Vec::new(); // B0586: the bakes' copy of the stage's scales
                let mut running: Option<(std::time::Instant, u64, JobKind, bool, Vec<String>)> = None;
                'actor: loop {
                    if let Some((at, cpu, kind, animation, keys)) = running.take() {
                        let cpu = bead_core::profile::thread_cpu_ns().saturating_sub(cpu);
                        // The first window also gets the factory's session CPU (it ran before any job).
                        let phases = bead_core::profile::take_phases();
                        for window in &mut busy {
                            window.palettes += absorbed.replaced;
                            window.repeats += absorbed.repeats;
                            window.cpu_preps += cpu_preps;
                            if let Some(line) = window.record(at, &kind, cpu, phases, animation, keys.as_slice()) {
                                bead_core::profile::eline(format_args!("WORKER_BUSY session={label} {line}"));
                            }
                        }
                        (absorbed.replaced, absorbed.repeats, cpu_preps) = (0, 0, 0);
                    }
                    for job in receiver.try_iter() {
                        match job {
                            Job::Stop => break 'actor,
                            job => enqueue_pending(&mut queue, job, &pending, &mut absorbed),
                        }
                    }
                    let mut fresh = std::mem::take(&mut read_last);
                    let job = if let Some(job) = queue.pop_front() {
                        job
                    } else if let Some(wait) = quiet(needs_trim, idle, source.as_ref(), &cache) {
                        match receiver.recv_timeout(wait) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                // B0577: the garbage goes first, so the trim can return its
                                // pages. A shown session drops its render scratch as well.
                                source.collect_garbage();
                                cache.trim_idle();
                                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                                unsafe {
                                    libc::malloc_trim(0);
                                }
                                needs_trim = false;
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match next_job(&receiver, &cache, &mut || {
                            fresh = false;
                            source.images_pending(false)
                        }) {
                            Ok(job) => job,
                            Err(_) => break,
                        }
                    };
                    // B0599: a discarded scene drops here. It is no job and no source call.
                    if let Job::Discard(scene) = job {
                        drop(scene);
                        read_last = fresh;
                        continue;
                    }
                    let hover = fresh && matches!(&job, Job::Stage(UiEvent::Hover { .. }, _));
                    running = Some((
                        std::time::Instant::now(),
                        bead_core::profile::thread_cpu_ns(),
                        job_kind(&job),
                        matches!(&job, Job::Stage(UiEvent::Model(v), _) if v.is_empty()),
                        model_keys(&job),
                    ));
                    cpu_preps += u32::from(matches!(job, Job::PrepareCpu(_)));
                    let job = match prepare_resource_job(job, &mut cache, image_policy) {
                        Ok(result) => {
                            resource_jobs += 1;
                            wakeup(UiEvent::ResourcesPrepared(result));
                            continue;
                        }
                        Err(job) => job,
                    };
                    let resume = matches!(&job, Job::Resume(_));
                    let dormant = matches!(&job, Job::Dormant(..));
                    let job = match job {
                        Job::Resume(scales) => Job::Stage(UiEvent::Relayout, scales),
                        Job::Repeat(event, scales) | Job::Dormant(event, scales) => {
                            Job::Stage(event, scales)
                        }
                        job => job,
                    };
                    match job {
                        Job::Resume(_) | Job::Repeat(..) | Job::Dormant(..) => {
                            unreachable!("converted above")
                        }
                        Job::PrepareImages(_) | Job::PrepareCpu(_) => {
                            unreachable!("resource jobs handled above")
                        }
                        Job::ReleasePrepared(frames) => {
                            release_cached_prepared(&mut cache, &frames);
                        }
                        Job::RestoreImagePolicy => cache.set_image_policy(image_policy),
                        Job::PanelCenter(center) => source.panel_center(center),
                        Job::PanelForm(window) => source.panel_form(window),
                        Job::InitialModel(values) => {
                            if let Err(error) = source.initial_model(values) {
                                wakeup(UiEvent::WatchError(error.to_string()));
                            }
                        }
                        Job::PanelAnchor(anchor) => source.panel_anchor(anchor),
                        Job::Stop => break,
                        Job::Presented(revision) => source.presented(revision),
                        Job::Idle(value) => {
                            idle = value;
                            source.set_idle(value);
                            if !idle {
                                continue;
                            }
                            needs_trim = false;
                            source.collect_garbage();
                            cache.trim_idle();
                            #[cfg(all(target_os = "linux", target_env = "gnu"))]
                            unsafe {
                                libc::malloc_trim(0);
                            }
                        }
                        Job::FrameInterval(interval) => source.frame_interval(interval),
                        Job::SlideFinished(open) => {
                            at_rest = open;
                            source.slide_finished(open)
                        }
                        Job::Viewport(w, h) => {
                            source.viewport(w, h);
                        }
                        Job::Watch(callback) => {
                            if let Err(error) = source.watch(callback) {
                                wakeup(UiEvent::WatchError(error.to_string()));
                            }
                        }
                        Job::Ack(_, _) | Job::Discard(_) => {}
                        Job::Stage(event, job_scales) | Job::ContentScroll(event, job_scales) => {
                            // B0586: the job's own scales move to the source, not a copy.
                            scales.clone_from(&job_scales);
                            source.scales(job_scales);
                            match &event {
                                UiEvent::Hover { x, y } => {
                                    bead_core::profile::position("worker_hover", *x, *y)
                                }
                                UiEvent::Drag { x, y } | UiEvent::LocalDrag { x, y } => {
                                    bead_core::profile::position("worker_drag", *x, *y)
                                }
                                UiEvent::Click { x, y } => {
                                    bead_core::profile::position("worker_click", *x, *y)
                                }
                                _ => {}
                            }
                            bead_core::profile::mark(match &event {
                                UiEvent::Hover { .. } => "worker_hover",
                                UiEvent::Drag { .. } | UiEvent::LocalDrag { .. } => "worker_drag",
                                UiEvent::Click { .. } => "worker_click",
                                _ => "worker_input",
                            });
                            let animation_frame =
                                matches!(&event, UiEvent::Model(values) if values.is_empty());
                            let reload = matches!(event, UiEvent::Reload);
                            restores += u64::from(matches!(event, UiEvent::Restore(_)));
                            // Not empty-Model frames: a closing animation runs on them.
                            let closed_settles = matches!(&event, UiEvent::Model(values) if !values.is_empty())
                                || matches!(&event, UiEvent::WallpaperPalette(_));
                            // Detaching or docking gives the panel another look: once it
                            // is accepted, the rasters only the old look used can go.
                            let look_change = matches!(event, UiEvent::PanelDetached(_));
                            at_rest &= !matches!(event, UiEvent::PanelVisibility(_));
                            let baked_after = cache.serial();
                            let wallpaper_palette =
                                if let UiEvent::WallpaperPalette(values) = &event
                                    && !dormant
                                {
                                    let mut palettes = std::mem::take(&mut absorbed.palettes);
                                    palettes.push(values.clone());
                                    Some(palettes)
                                } else {
                                    None
                                };
                            let _profile = bead_core::profile::Span::new("worker");
                            let started = std::time::Instant::now();
                            token += 1;
                            let stage = if bead_core::profile::frame_trace() {
                                event_kind(&event)
                            } else {
                                String::new()
                            };
                            let staged = if resume {
                                source.resume().and_then(|scene| {
                                    scene
                                        .map(Some)
                                        .ok_or_else(|| "resume must return a current scene".into())
                                })
                            } else {
                                source.stage(event)
                            };
                            let (mut scene, fault) = match staged {
                                Ok(Some(scene)) => (scene, None),
                                Ok(None) => {
                                    wakeup(UiEvent::Worker(Arc::new(Packet {
                                        resume,
                                        animation_frame,
                                        phase: Phase::Settled,
                                        token,
                                        scene: None,
                                        mirror: Some(Mirror::read(
                                            source.as_ref(),
                                            &cache,
                                            stack_bytes,
                                            (resource_jobs, restores),
                                            diagnostics,
                                            (animation_frame, hover),
                                            &mut mirrored,
                                        )),
                                        error: None,
                                        reload,
                                        wallpaper_palette,
                                    })));
                                    read_last = true;
                                    continue;
                                }
                                Err(error) if resume => {
                                    wakeup(UiEvent::Worker(Arc::new(Packet {
                                        resume,
                                        animation_frame: false,
                                        phase: Phase::Failed,
                                        token,
                                        scene: None,
                                        mirror: None,
                                        error: Some(error.to_string()),
                                        reload: false,
                                        wallpaper_palette: None,
                                    })));
                                    continue;
                                }
                                Err(error) => {
                                    let error = error.to_string();
                                    (source.error_scene(error.clone()), Some(error))
                                }
                            };
                            let resource_revision = scene.resource_revision;
                            let look_change = look_change
                                || accepted_resource_revision != Some(resource_revision);
                            bead_core::profile::mark("worker_layout_ready");
                            // B0351: nobody sees a closed panel's pixels, and its next open re-stages
                            // anyway. A data update or palette only advances the source:
                            // no bake, no host commit. Closed means the host already holds a closed
                            // scene (idle), or the panel never opened; the stage that closes an open
                            // panel still bakes, or the host never runs its close. B0416: a parked
                            // view's background palette bakes, so its next open finds it warm.
                            opened |= scene.motion.as_ref().is_some_and(|motion| motion.open);
                            if closed_settles
                                && !dormant
                                && (idle || !opened)
                                && fault.is_none()
                                && !resume
                                && scene.motion.as_ref().is_some_and(|motion| !motion.open)
                                && source.validate().is_ok()
                            {
                                source.commit();
                                wakeup(UiEvent::Worker(Arc::new(Packet {
                                    resume,
                                    animation_frame,
                                    phase: Phase::Settled,
                                    token,
                                    scene: None,
                                    mirror: Some(Mirror::read(
                                        source.as_ref(),
                                        &cache,
                                        stack_bytes,
                                        (resource_jobs, restores),
                                        diagnostics,
                                        (animation_frame, false),
                                        &mut mirrored,
                                    )),
                                    error: None,
                                    reload,
                                    wallpaper_palette,
                                })));
                                continue;
                            }
                            needs_trim = true;
                            let bake_profile = bead_core::profile::Span::new("bake");
                            let (bake_cpu, bake_builds) =
                                (bead_core::profile::thread_cpu_ns(), cache.builds);
                            let hand_off = hands_off(
                                at_rest,
                                source.wakeup_at().is_some(),
                                scene.motion.as_ref().and_then(|motion| motion.body),
                                &mut last_body,
                            );
                            let mut baked = bake(&mut cache, &mut scene, &scales, hand_off);
                            if baked
                                .as_ref()
                                .err()
                                .is_some_and(|error| budget_refusal(error))
                                && image_policy != bead_render::tree::ImagePolicy::Dense
                            {
                                // Retire textures, never the last presented compositor buffer.
                                retired.store(true, std::sync::atomic::Ordering::Release);
                                let (response, released) = mpsc::channel();
                                wakeup(UiEvent::RetireResources(Arc::new(ResourceRetirement(
                                    std::sync::Mutex::new(Some(response)),
                                ))));
                                let release = loop {
                                    match released.recv_timeout(std::time::Duration::from_millis(8))
                                    {
                                        Ok(result) => break result,
                                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                                            break Err("resource retirement disconnected".into());
                                        }
                                        Err(mpsc::RecvTimeoutError::Timeout) => {
                                            for job in receiver.try_iter() {
                                                match job {
                                                    Job::Stop => break 'actor,
                                                    job => enqueue_pending(
                                                        &mut queue,
                                                        job,
                                                        &pending,
                                                        &mut absorbed,
                                                    ),
                                                }
                                            }
                                        }
                                    }
                                };
                                baked = release
                                    .and_then(|()| bake(&mut cache, &mut scene, &scales, hand_off));
                            }
                            if let Err(error) = baked {
                                wakeup(UiEvent::Worker(Arc::new(Packet {
                                    resume,
                                    animation_frame,
                                    phase: Phase::Failed,
                                    token,
                                    scene: None,
                                    mirror: None,
                                    error: Some(error),
                                    reload,
                                    wallpaper_palette: wallpaper_palette.clone(),
                                })));
                                continue;
                            }
                            drop(bake_profile);
                            source.images_pending(cache.next_prefetch().is_some());
                            let bake_ns = bead_core::profile::thread_cpu_ns().saturating_sub(bake_cpu);
                            let rasters = cache.builds.saturating_sub(bake_builds);
                            for window in &mut busy {
                                window.bake_ns += bake_ns;
                                window.rasters += rasters;
                            }
                            bead_core::profile::mark("worker_paint_ready");
                            let key = cache.frame.as_ref().map(|frame| frame.key);
                            let same_frame = key.is_some() && key == last_key;
                            last_key = key;
                            bead_core::profile::trace("worker_scene", || {
                                format!(
                                    "token={token} reload={reload} wall_ms={:.3} thread_cpu_ms={:.3} builds={} same_frame={same_frame} stage={stage}",
                                    started.elapsed().as_secs_f64() * 1000.,
                                    bead_core::profile::thread_cpu_ns() as f64 / 1e6,
                                    cache.builds
                                )
                            });
                            bead_core::vprintln!(
                                "WORKER_PREPARE token={token} reload={reload} total_ms={:.3} builds={}",
                                started.elapsed().as_secs_f64() * 1000.,
                                cache.builds
                            );
                            wakeup(UiEvent::Worker(Arc::new(Packet {
                                resume,
                                animation_frame,
                                phase: Phase::Ready,
                                token,
                                // The UI keeps this as its candidate; Accepted does not resend it.
                                scene: Some(Arc::new(scene)),
                                mirror: None,
                                error: fault.clone(),
                                reload,
                                wallpaper_palette: wallpaper_palette.clone(),
                            })));
                            // B0337: the host may withhold the Ack until a resource job queued
                            // behind this stage is done: run those now, in send order.
                            for job in std::mem::take(&mut queue) {
                                match job {
                                    Job::RestoreImagePolicy => cache.set_image_policy(image_policy),
                                    job => {
                                        cpu_preps += u32::from(matches!(job, Job::PrepareCpu(_)));
                                        match prepare_resource_job(job, &mut cache, image_policy) {
                                            Ok(result) => {
                                                resource_jobs += 1;
                                                wakeup(UiEvent::ResourcesPrepared(result))
                                            }
                                            Err(job) => queue.push_back(job),
                                        }
                                    }
                                }
                            }
                            // No later script event may overwrite this staged transaction before its GPU acknowledgement.
                            loop {
                                match receiver.recv() {
                                    Ok(Job::Stop) | Err(_) => break 'actor,
                                    Ok(job @ (Job::PrepareImages(_) | Job::PrepareCpu(_))) => {
                                        cpu_preps += u32::from(matches!(job, Job::PrepareCpu(_)));
                                        resource_jobs += 1;
                                        wakeup(UiEvent::ResourcesPrepared(
                                            prepare_resource_job(job, &mut cache, image_policy)
                                                .unwrap_or_else(|_| unreachable!()),
                                        ));
                                    }
                                    // In send order with PrepareCpu, which runs here too.
                                    Ok(Job::RestoreImagePolicy) => {
                                        cache.set_image_policy(image_policy)
                                    }
                                    Ok(Job::Ack(id, result)) if id == token => {
                                        let validated = result.and_then(|()| {
                                            if fault.is_some() {
                                                Ok(())
                                            } else {
                                                source.validate().map_err(|e| e.to_string())
                                            }
                                        });
                                        match validated {
                                            Ok(()) => {
                                                if fault.is_none() {
                                                    source.commit();
                                                    accepted_resource_revision =
                                                        Some(resource_revision);
                                                }
                                                if look_change {
                                                    cache.drop_unused_since(baked_after);
                                                    #[cfg(all(
                                                        target_os = "linux",
                                                        target_env = "gnu"
                                                    ))]
                                                    unsafe {
                                                        libc::malloc_trim(0);
                                                    }
                                                }
                                                wakeup(UiEvent::Worker(Arc::new(Packet {
                                                    resume,
                                                    animation_frame,
                                                    phase: Phase::Accepted,
                                                    token,
                                                    scene: None,
                                                    mirror: Some(Mirror::read(
                                                        source.as_ref(),
                                                        &cache,
                                                        stack_bytes,
                                                        (resource_jobs, restores),
                                                        diagnostics,
                                                        (animation_frame, false),
                                                        &mut mirrored,
                                                    )),
                                                    error: fault,
                                                    reload,
                                                    wallpaper_palette: wallpaper_palette.clone(),
                                                })));
                                                read_last = true;
                                            }
                                            Err(error) => {
                                                let mut overlay = source.error_scene(error.clone());
                                                if bake(&mut cache, &mut overlay, &scales, true).is_ok() {
                                                    wakeup(UiEvent::Worker(Arc::new(Packet {
                                                        resume,
                                                        animation_frame,
                                                        phase: Phase::Accepted,
                                                        token,
                                                        scene: Some(Arc::new(overlay)),
                                                        mirror: Some(Mirror::read(
                                                            source.as_ref(),
                                                            &cache,
                                                            stack_bytes,
                                                            (resource_jobs, restores),
                                                            diagnostics,
                                                            (animation_frame, false),
                                                            &mut mirrored,
                                                        )),
                                                        error: Some(error),
                                                        reload,
                                                        wallpaper_palette: wallpaper_palette
                                                            .clone(),
                                                    })));
                                                } else {
                                                    wakeup(UiEvent::WatchError(error));
                                                }
                                            }
                                        }
                                        break;
                                    }
                                    Ok(job) => {
                                        enqueue_pending(&mut queue, job, &pending, &mut absorbed)
                                    }
                                }
                            }
                        }
                    }
                }
            }));
            if result.is_err() {
                dead.store(true, std::sync::atomic::Ordering::Release);
                report(UiEvent::Fatal("script worker panicked".into()));
            }
        }).expect("spawn bead-worker"));
        if let Some(interval) = self.frame_interval {
            let _ = self.send(Job::FrameInterval(interval));
        }
    }
    fn frame_interval(&mut self, interval: std::time::Duration) {
        if self.frame_interval == Some(interval) {
            return;
        }
        self.frame_interval = Some(interval);
        if self.sender.is_some() {
            let _ = self.send(Job::FrameInterval(interval));
        }
    }
    fn slide_finished(&mut self, open: bool) {
        let _ = self.send(Job::SlideFinished(open));
    }
    fn set_idle(&mut self, idle: bool) {
        let _ = self.send(Job::Idle(idle));
    }
    fn panel_center(&mut self, center: Option<f32>) {
        let _ = self.send(Job::PanelCenter(center));
    }
    fn panel_form(&mut self, window: bool) {
        let _ = self.send(Job::PanelForm(window));
    }
    fn transactions(&self) -> Option<(u64, usize)> {
        let order = std::sync::atomic::Ordering::Acquire;
        let pending = self.pending.load(order);
        Some((
            self.sent.load(order).saturating_sub(pending as u64),
            pending,
        ))
    }
    fn restore_image_policy(&mut self) {
        if self.image_policy != bead_render::tree::ImagePolicy::Dense {
            let _ = self.send(Job::RestoreImagePolicy);
        }
    }
    fn initial_model(
        &mut self,
        values: std::collections::BTreeMap<String, bead_core::Value>,
    ) -> Result<(), Box<dyn Error>> {
        self.send(Job::InitialModel(values))
    }
    fn panel_anchor(&mut self, anchor: Option<PanelAnchor>) {
        let _ = self.send(Job::PanelAnchor(anchor));
    }
    fn scales(&mut self, scales: Vec<f32>) {
        self.scales = scales;
    }
    fn viewport(&mut self, w: u32, h: u32) -> bool {
        if self.viewport == Some((w, h)) {
            return false;
        }
        self.viewport = Some((w, h));
        let _ = self.send(Job::Viewport(w, h));
        true
    }
    fn watch(
        &mut self,
        callback: Box<dyn Fn(Result<(), String>) + Send>,
    ) -> Result<(), Box<dyn Error>> {
        // A fast-failing factory may already be gone: its Failed packet reports it (B0345).
        self.send(Job::Watch(callback))
            .or_else(|error| if self.alive() { Err(error) } else { Ok(()) })
    }
    fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
        self.stage_shared(event)
            .map(|scene| scene.map(Arc::unwrap_or_clone))
    }
    fn stage_repeat(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
        self.send_counted(Job::Repeat(event, self.scales.clone()))
    }
    fn validate(&self) -> Result<(), Box<dyn Error>> {
        Ok(())
    }
    fn presented(&mut self, revision: u64) {
        let _ = self.send(Job::Presented(revision));
    }
    fn commit(&mut self) -> bool {
        if self.accepted {
            self.retired
                .store(false, std::sync::atomic::Ordering::Release);
            self.accepted = false;
            if let Some(scene) = self.candidate.take() {
                self.current = scene;
            }
            true
        } else {
            let _ = self.send(Job::Ack(self.token, Ok(())));
            false
        }
    }
    fn error_scene(&mut self, error: String) -> Scene {
        let _ = self.send(Job::Ack(self.token, Err(error)));
        Scene::clone(&self.current)
    }
    fn state_summary(&self) -> String {
        self.mirror.summary.to_string()
    }
    fn saved_state(&self) -> serde_json::Value {
        let restoring = self.restoring.clone();
        restoring.unwrap_or_else(|| (*self.mirror.saved_state).clone())
    }
    fn resource_counts(&self) -> String {
        self.mirror.resources.clone()
    }
    fn accessibility_tree(&self) -> Option<accesskit::TreeUpdate> {
        self.mirror.tree.as_deref().cloned()
    }
    fn surrounding_text(&self) -> Option<(String, i32, i32)> {
        self.mirror.surrounding.clone()
    }
    fn sensitive_input(&self) -> bool {
        self.mirror.sensitive
    }
    fn input_regions(&self) -> Vec<InputRegion> {
        self.mirror.regions.clone()
    }
    fn input_regions_ref(&self) -> Option<&[InputRegion]> {
        Some(&self.mirror.regions)
    }
    fn drag_visuals(&self) -> Vec<crate::DragVisual> {
        self.mirror.drag_visuals.clone()
    }
    fn scroll_regions(&self) -> Vec<Rect> {
        self.mirror.scroll_regions.clone()
    }
    fn scroll_step_regions(&self) -> Vec<crate::StepRegion> {
        self.mirror.scroll_steps.clone()
    }
    fn scroll_viewports(&self) -> Vec<bead_render::ScrollViewport> {
        self.mirror.viewports.clone()
    }
    fn outside_dismiss(&self) -> bool {
        self.mirror.outside_dismiss
    }
    fn alive(&self) -> bool {
        !self.dead.load(std::sync::atomic::Ordering::Acquire)
    }
    fn dismiss_at(&self, x: f32, y: f32) -> bool {
        self.mirror.region_at(x, y).is_some_and(|r| r.dismiss)
    }
    fn tracks_origin(&self) -> bool {
        self.mirror.tracks_origin
    }
    fn focused_dismiss(&self) -> bool {
        self.mirror.focused_dismiss
    }
    fn focused_cancel(&self) -> bool {
        self.mirror.focused_cancel
    }
    fn pointer_cursor(&self, x: f32, y: f32) -> &str {
        self.mirror.region_at(x, y).map_or("default", |r| r.cursor)
    }
    fn allows_edge_hover(&self, x: f32, y: f32) -> bool {
        self.mirror
            .region_at(x, y)
            .is_none_or(|r| r.edge_hover || r.cursor == "default")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    // B0586: this test binary's allocator counts each thread's allocations, as bead-ui's (B0579).
    use std::alloc::{GlobalAlloc, Layout, System};
    thread_local! {
        static ALLOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    struct Counting;
    // SAFETY: every call goes to the system allocator unchanged; this only counts them.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
            unsafe { System.realloc(ptr, layout, size) }
        }
    }
    #[global_allocator]
    static COUNTING: Counting = Counting;
    /// What `f` returns, and the allocations and reallocations it made on this thread.
    pub(crate) fn allocations<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = ALLOCATIONS.get();
        let value = f();
        (value, ALLOCATIONS.get() - before)
    }
    #[test]
    fn busy_window_prints_only_hot_windows_with_top_three_by_cpu() {
        let t0 = std::time::Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let ms = 1_000_000;
        let mut busy = BusyWindow::new(30, 25.);
        for (s, kind, cpu) in [
            (0, "A", 2),
            (1, "B", 3000),
            (2, "C", 2000),
            (3, "D", 1000),
            (4, "A", 4000),
        ] {
            assert!(
                busy.record(
                    at(s),
                    kind,
                    cpu * ms,
                    [0, cpu * ms / 2, cpu * ms / 4, 0],
                    s == 4,
                    &[]
                )
                .is_none()
            );
        }
        // B0384: bake CPU and rasters print when the window closes, then reset.
        (busy.bake_ns, busy.rasters) = (7_000_000, 3);
        // B0388: phase CPU (session, luau, layout, mirror) and PrepareCpu jobs, in that order.
        (busy.phases, busy.cpu_preps) = ([40 * ms, 9 * ms, 5 * ms, 3 * ms], 4);
        let line = busy
            .record(
                at(30),
                "E",
                0,
                [0; 4],
                false,
                &["bead.desktop.clock.seconds".into()],
            )
            .expect("hot window");
        assert_eq!(
            line,
            "window_s=30 cpu_pct=33 jobs=5 top=A:2:4002,B:1:3000,C:1:2000 animation_packets=1 bake_ms=7 rasters=3 session_ms=40 luau_ms=9 layout_ms=5 mirror_ms=3 cpu_preps=4 top_phases=A:2001/1000,B:1500/750,C:1000/500"
        );
        // The next window starts empty and stays under the threshold: no line.
        assert!(
            busy.record(at(31), "A", 100 * ms, [0; 4], false, &[])
                .is_none()
        );
        assert!(busy.record(at(61), "A", 0, [0; 4], false, &[]).is_none());
        assert_eq!((busy.bake_ns, busy.rasters), (0, 0));
        assert_eq!((busy.phases, busy.cpu_preps), ([0; 4], 0));
    }
    #[test]
    fn idle_tick_window_prints_a_steady_one_percent_with_the_top_key() {
        let t0 = std::time::Instant::now();
        let mut busy = BusyWindow::new(600, 1.);
        let key = ["bead.desktop.clock.seconds".to_string()];
        // A 1 Hz store update costing 20 ms: 2% of a core, silent under the 30 s tier.
        for s in 0..600 {
            let at = t0 + Duration::from_secs(s);
            assert!(
                busy.record(at, "Stage/Model", 20_000_000, [0; 4], false, &key)
                    .is_none()
            );
        }
        let line = busy
            .record(
                t0 + Duration::from_secs(600),
                "Stage/Model",
                0,
                [0; 4],
                false,
                &key,
            )
            .expect("steady tick");
        assert_eq!(
            line,
            "window_s=600 cpu_pct=2 jobs=600 top=Stage/Model:600:12000 animation_packets=0 bake_ms=0 rasters=0 session_ms=0 luau_ms=0 layout_ms=0 mirror_ms=0 cpu_preps=0 top_phases=Stage/Model:0/0 top_key=bead.desktop.clock.seconds:600"
        );
        assert!(
            BusyWindow::new(30, 25.)
                .record(t0, "A", 1, [0; 4], false, &[])
                .is_none()
        );
    }
    #[test]
    fn event_kind_stops_at_the_first_non_identifier_and_names_nested_events() {
        let inner = UiEvent::LivePalette(BTreeMap::from([("k".into(), [0; 4])]));
        assert_eq!(event_kind(&inner), "LivePalette");
        let nested = UiEvent::Output(
            1,
            "DP-1".into(),
            Box::new(UiEvent::Panel(2, Box::new(inner))),
        );
        assert_eq!(event_kind(&nested), "Output/Panel/LivePalette");
        assert_eq!(event_kind(&UiEvent::Reload), "Reload");
    }
    use std::{
        collections::BTreeMap,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };
    fn scene() -> Scene {
        Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 0,
            asset_data: BTreeMap::new(),
            clips: BTreeMap::new(),
            layers: vec![],
            prepared: BTreeMap::new(),
            font_files: vec![],
            width: 16.,
            slide: None,
            primitives: vec![bead_render::Primitive::Rounded {
                rect: bead_render::Rect::new(0., 0., 16., 16.),
                radius: 0.,
                fill: [20, 30, 40, 255],
                border: None,
                radial: None,
            }],
            offset: (0., 0.),
            bounds: bead_render::Rect::new(0., 0., 16., 16.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        }
    }
    fn prepared_frame(scene: &mut Scene) -> Arc<bead_render::tree::Frame> {
        let mut cache = bead_render::tree::TreeCache::default();
        cache.prepare(scene, 1.).unwrap();
        cache.frame.take().unwrap()
    }

    #[test]
    fn prepared_release_clears_only_matching_current_scene_and_uses_weak_job() {
        let mut current = scene();
        let current_frame = prepared_frame(&mut current);
        let current_weak = Arc::downgrade(&current_frame);
        current
            .prepared
            .insert(1_f32.to_bits(), current_frame.clone());
        drop(current_frame);

        let mut candidate = scene();
        candidate.resource_revision = 1;
        let candidate_frame = prepared_frame(&mut candidate);
        let candidate_weak = Arc::downgrade(&candidate_frame);
        candidate
            .prepared
            .insert(1_f32.to_bits(), candidate_frame.clone());
        drop(candidate_frame);

        let mut source = Source::new(Box::new(|| Err("unused".into())), current);
        source.candidate = Some(Arc::new(candidate));
        source.mirror = Arc::new(Mirror {
            summary: "unchanged model".into(),
            ..Default::default()
        });
        let (sender, receiver) = mpsc::channel();
        source.sender = Some(sender);
        let expected = Scene::clone(&source.current);
        source.release_prepared(&expected);
        drop(expected);

        assert!(source.current.prepared.is_empty());
        assert_eq!(source.current.resource_revision, 0);
        assert!(!source.accepted, "release never commits a candidate");
        assert_eq!(source.state_summary(), "unchanged model");
        assert!(
            source
                .candidate
                .as_ref()
                .unwrap()
                .prepared
                .contains_key(&1_f32.to_bits())
        );
        assert!(current_weak.upgrade().is_none());
        assert!(candidate_weak.upgrade().is_some());
        let Ok(Job::ReleasePrepared(frames)) = receiver.try_recv() else {
            panic!("release must enqueue an actor barrier");
        };
        assert_eq!(frames.len(), 1);
        assert!(frames[0].ptr_eq(&current_weak));
    }

    #[test]
    fn stale_prepared_release_does_not_drop_a_newer_actor_frame() {
        let old_scene = scene();
        let mut cache = bead_render::tree::TreeCache::default();
        cache.prepare(&old_scene, 1.).unwrap();
        let old_frame = cache.frame.as_ref().unwrap().clone();
        let old = Arc::downgrade(&old_frame);

        let mut newer_scene = scene();
        newer_scene.primitives[0] = bead_render::Primitive::Rounded {
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            radius: 0.,
            fill: [80, 30, 40, 255],
            border: None,
            radial: None,
        };
        cache.prepare(&newer_scene, 1.).unwrap();
        let newer = cache.frame.as_ref().unwrap().clone();
        assert!(!Arc::ptr_eq(cache.frame.as_ref().unwrap(), &old_frame));
        drop(old_scene);
        drop(old_frame);

        assert!(!release_cached_prepared(&mut cache, &[old]));
        assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &newer));
        let current = Arc::downgrade(&newer);
        drop(newer);
        assert!(release_cached_prepared(
            &mut cache,
            std::slice::from_ref(&current)
        ));
        assert!(cache.frame.is_none());
        assert!(current.upgrade().is_none());
    }

    #[test]
    fn cpu_preparation_keeps_dense_pixels_warm_and_source_release_identity() {
        use bead_render::Renderer;
        for changed_before_close in [false, true] {
            let mut fixture = scene();
            fixture.primitives[0] = bead_render::Primitive::Image {
                opacity: 1.,
                rect: bead_render::Rect::new(0., 0., 16., 16.),
                path: "proof.svg".into(),
                blur: 0.,
                fit: bead_render::ImageFit::Fill,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
            };
            fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
            // A raster item under every policy: the warm CPU pixels the close keeps and releases.
            fixture.primitives.push(bead_render::Primitive::Shadow {
                rect: bead_render::Rect::new(2., 2., 12., 12.),
                radius: 4.,
                blur: 2.,
                spread: 0.,
                dy: 0.,
                alpha: 1.,
            });
            let mut cache = bead_render::tree::TreeCache::default()
                .with_image_policy(bead_render::tree::ImagePolicy::UploadOnly);
            bake(&mut cache, &mut fixture, &[1.], true).unwrap();
            let source_frame = fixture.prepared[&1_f32.to_bits()].clone();
            assert!(source_frame.items[0].image.is_some());
            let mut renderer = bead_render::tree::TreeCpuRenderer::default();
            let error = renderer.prepare_on_ui(&fixture, 1.).unwrap_err();
            let request = error
                .downcast_ref::<bead_render::tree::CpuResourcesPending>()
                .unwrap()
                .request
                .clone();
            assert!(matches!(
                prepare_resource_job(
                    Job::PrepareCpu(request),
                    &mut cache,
                    bead_render::tree::ImagePolicy::UploadOnly
                ),
                Ok(Ok(()))
            ));
            assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &source_frame));
            renderer.prepare_on_ui(&fixture, 1.).unwrap();
            drop(renderer);
            let builds = cache.builds;
            assert!(builds > 0);
            fixture.prepared.clear();
            if changed_before_close {
                fixture.resource_revision += 1;
                cache.prepare(&fixture, 1.).unwrap();
                assert_eq!(
                    cache.builds, builds,
                    "the first scene update reuses baked CPU pixels"
                );
                // B0336: the adopted cache is Dense for the CPU presenter.
                assert!(cache.frame.as_ref().unwrap().items[0].raster.is_some());
                assert!(cache.frame.as_ref().unwrap().items[0].image.is_none());
            }
            let current = Arc::downgrade(cache.frame.as_ref().unwrap());
            assert!(release_cached_prepared(&mut cache, &[current]));
            assert!(cache.frame.is_none());
            cache.prepare(&fixture, 1.).unwrap();
            assert!(
                cache.builds > builds,
                "close releases the warm pixels even without an intervening scene update"
            );
        }
    }
    #[test]
    fn a_fallback_baked_on_a_thread_is_adopted_by_its_presenter_without_a_build() {
        use bead_render::{Renderer, tree::ImagePolicy};
        let mut fallback = scene();
        fallback.primitives[0] = bead_render::Primitive::Image {
            opacity: 1.,
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: Some((16., 16.)),
            radius: 0.,
            tint: None,
        };
        fallback.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        fallback.primitives.push(bead_render::Primitive::Shadow {
            rect: bead_render::Rect::new(2., 2., 12., 12.),
            radius: 4.,
            blur: 2.,
            spread: 0.,
            dy: 0.,
            alpha: 1.,
        });
        let scale = 1.5_f32;
        // B0390: Dense for a CPU presenter; a ready GL one bakes the worker's policy and adopts
        // with its own DeferredUpload cache.
        for (policy, presenter) in [
            (ImagePolicy::Dense, ImagePolicy::Dense),
            (ImagePolicy::UploadOnly, ImagePolicy::DeferredUpload),
        ] {
            let baked = {
                let fallback = fallback.clone();
                std::thread::spawn(move || bake_fallback(fallback, &[scale], policy))
                    .join()
                    .unwrap()
                    .unwrap()
            };
            let frame = baked[&scale.to_bits()].clone();
            assert!(frame.items[1].raster.is_some(), "the shadow comes baked");
            assert_eq!(
                frame.items[0].image.is_some(),
                policy != ImagePolicy::Dense,
                "Dense images come as rasters, GL ones as upload payloads"
            );
            let mut shown = fallback.clone();
            shown.prepared = baked;
            let mut cache = bead_render::tree::TreeCache::default().with_image_policy(presenter);
            cache.prepare(&shown, scale).unwrap();
            assert!(Arc::ptr_eq(cache.frame.as_ref().unwrap(), &frame));
            assert_eq!(cache.builds, 0);
            if policy == ImagePolicy::Dense {
                // The CPU presenter's own first draw adopts it too.
                let mut cpu = bead_render::tree::TreeCpuRenderer::default();
                cpu.prepare_on_ui(&shown, scale).unwrap();
                assert!(Arc::ptr_eq(&cpu.prepared_frame().unwrap(), &frame));
            }
        }
    }
    #[test]
    fn cpu_preparation_keeps_one_upload_payload_for_a_bake_size_image() {
        use bead_render::Renderer;
        let sized = |w: f32| {
            let mut fixture = scene();
            fixture.primitives[0] = bead_render::Primitive::Image {
                opacity: 1.,
                rect: bead_render::Rect::new(0., 0., w, w),
                path: "proof.svg".into(),
                blur: 0.,
                fit: bead_render::ImageFit::Fill,
                clip_polygon: None,
                bake_size: Some((16., 16.)),
                radius: 0.,
                tint: None,
            };
            fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
            fixture
        };
        let policy = bead_render::tree::ImagePolicy::UploadOnly;
        let mut cache = bead_render::tree::TreeCache::default().with_image_policy(policy);
        let mut first = sized(8.);
        bake(&mut cache, &mut first, &[1.], true).unwrap();
        let error = bead_render::tree::TreeCpuRenderer::default()
            .prepare_on_ui(&first, 1.)
            .unwrap_err();
        let request = error
            .downcast_ref::<bead_render::tree::CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(matches!(
            prepare_resource_job(Job::PrepareCpu(request), &mut cache, policy),
            Ok(Ok(()))
        ));
        // B0336: the adopted cache is Dense while the companion paints on CPU.
        cache.prepare(&sized(20.), 1.).unwrap();
        let item = &cache.frame.as_ref().unwrap().items[0];
        assert!(
            item.raster.is_some() && item.image.is_none(),
            "dense for the CPU presenter"
        );
        // The companion is on GL: what Job::RestoreImagePolicy runs.
        cache.set_image_policy(policy);
        let builds = cache.builds;
        let payloads: Vec<_> = (9..13)
            .map(|w| {
                cache.prepare(&sized(w as f32), 1.).unwrap();
                let item = &cache.frame.as_ref().unwrap().items[0];
                assert!(item.raster.is_none(), "a GL worker's image stays a payload");
                item.image.clone().unwrap()
            })
            .collect();
        assert!(
            payloads.iter().all(|p| Arc::ptr_eq(p, &payloads[0])),
            "one build"
        );
        assert_eq!((payloads[0].width, payloads[0].height), (16, 16));
        assert_eq!(cache.builds, builds, "no image raster");
    }
    #[test]
    fn a_cpu_companion_paints_the_next_bake_after_adoption_without_another_preparation() {
        use bead_render::Renderer;
        let image = |w: f32| {
            let mut fixture = scene();
            fixture.primitives[0] = bead_render::Primitive::Image {
                opacity: 1.,
                rect: bead_render::Rect::new(0., 0., w, w),
                path: "proof.svg".into(),
                blur: 0.,
                fit: bead_render::ImageFit::Fill,
                clip_polygon: None,
                bake_size: None,
                radius: 0.,
                tint: None,
            };
            fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
            fixture
        };
        // A femtovg-gl panel's worker opens on a CPU companion (lazy GL).
        let policy = bead_render::tree::ImagePolicy::UploadOnly;
        let mut cache = bead_render::tree::TreeCache::default().with_image_policy(policy);
        let mut first = image(8.);
        bake(&mut cache, &mut first, &[1.], true).unwrap();
        let mut presenter = bead_render::tree::TreeCpuRenderer::default();
        let request = presenter
            .prepare_on_ui(&first, 1.)
            .unwrap_err()
            .downcast_ref::<bead_render::tree::CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(matches!(
            prepare_resource_job(Job::PrepareCpu(request), &mut cache, policy),
            Ok(Ok(()))
        ));
        // The next scene's bake is paintable as is: no second PrepareCpu.
        let mut next = image(12.);
        bake(&mut cache, &mut next, &[1.], true).unwrap();
        let item = &next.prepared[&1_f32.to_bits()].items[0];
        assert!(
            item.raster.is_some() && item.image.is_none(),
            "B0336: baked Dense"
        );
        presenter.prepare_on_ui(&next, 1.).unwrap();
        assert!(cpu_pixels(&mut presenter, &next) == cold_pixels(&next));
    }
    fn cpu_pixels(renderer: &mut bead_render::tree::TreeCpuRenderer, scene: &Scene) -> Vec<u8> {
        use bead_render::Renderer;
        let (width, height) = (scene.bounds.w.ceil() as u32, scene.bounds.h.ceil() as u32);
        let mut bytes = vec![0; width as usize * height as usize * 4];
        let target = bead_render::ShmTarget {
            bytes: &mut bytes,
            width,
            height,
            scale: 1.,
            format: bead_render::PixelFormat::Rgba,
        };
        let damage = bead_render::Damage::full(width, height);
        renderer.render(scene, target, damage).unwrap();
        bytes
    }
    /// The same scene prepared from scratch on a fresh CPU renderer.
    fn cold_pixels(scene: &Scene) -> Vec<u8> {
        use bead_render::Renderer;
        let mut cold = scene.clone();
        cold.prepared.clear();
        let mut renderer = bead_render::tree::TreeCpuRenderer::default();
        renderer.prepare(&cold, 1.).unwrap();
        cpu_pixels(&mut renderer, &cold)
    }
    #[test]
    fn a_snapshot_cpu_companion_resumes_the_dense_bake_and_the_worker_cache_stays_warm() {
        use bead_render::{
            Primitive, Renderer,
            tree::{CpuResourcesPending, ImagePolicy, TreeCpuRenderer},
        };
        const TEXTS: usize = 12;
        let mut view = scene();
        view.width = 96.;
        view.bounds = Rect::new(0., 0., 96., 16. + 12. * TEXTS as f32);
        view.primitives[0] = Primitive::image(Rect::new(0., 0., 16., 16.), "proof.svg");
        view.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        view.font_files = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../bead-test/fonts/IBMPlexSans.ttf"),
        ];
        for row in 0..TEXTS {
            let rect = Rect::new(0., 16. + 12. * row as f32, 96., 12.);
            let text = format!("row {row}");
            view.primitives
                .push(Primitive::text(rect, text, "IBM Plex Sans", 10., [230; 4]));
        }
        // A resting floating panel: open, not a reveal.
        view.motion = Some(bead_render::Motion {
            id: "pearl".into(),
            open: true,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: false,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let policy = ImagePolicy::Dense;
        let mut cache = bead_render::tree::TreeCache::default().with_image_policy(policy);
        bake(&mut cache, &mut view, &[1.], true).unwrap();
        let edit = |text: &str| {
            let mut edited = view.clone();
            if let Primitive::Text { text: row, .. } = &mut edited.primitives[1] {
                *row = text.into();
            }
            edited
        };
        // Into snapshot mode, as after a frame presented at a scale the worker had not baked.
        let mut cold = view.clone();
        cold.prepared.clear();
        let mut presenter = TreeCpuRenderer::default();
        let request = presenter
            .prepare_on_ui(&cold, 1.)
            .unwrap_err()
            .downcast_ref::<CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        assert!(matches!(
            prepare_resource_job(Job::PrepareCpu(request), &mut cache, policy),
            Ok(Ok(()))
        ));
        presenter.prepare_on_ui(&cold, 1.).unwrap();
        assert!(presenter.cache.frame.is_none(), "a frozen snapshot");

        let mut first = edit("first edit");
        bake(&mut cache, &mut first, &[1.], true).unwrap();
        let resumed = presenter.prepare_on_ui(&first, 1.);
        let error = resumed.as_ref().err();
        if let Some(pending) = error.and_then(|e| e.downcast_ref::<CpuResourcesPending>()) {
            // What the host does with a pending preparation.
            let job = Job::PrepareCpu(pending.request.clone());
            assert!(matches!(
                prepare_resource_job(job, &mut cache, policy),
                Ok(Ok(()))
            ));
            presenter.prepare_on_ui(&first, 1.).unwrap();
        }
        let builds = cache.builds;
        let mut second = edit("second edit");
        bake(&mut cache, &mut second, &[1.], true).unwrap();
        assert_eq!(cache.builds, builds + 1, "only the edited text rebuilds");
        assert!(
            resumed.is_ok(),
            "resumes the dense bake: no worker snapshot"
        );
        for shown in [&first, &second] {
            presenter.prepare_on_ui(shown, 1.).unwrap();
            assert!(cpu_pixels(&mut presenter, shown) == cold_pixels(shown));
        }
    }
    #[test]
    fn only_a_gl_policy_worker_is_told_to_restore_its_image_policy() {
        for (policy, sent) in [
            (bead_render::tree::ImagePolicy::UploadOnly, true),
            (bead_render::tree::ImagePolicy::Dense, false),
        ] {
            let mut source =
                Source::new(Box::new(|| Err("unused".into())), scene()).with_image_policy(policy);
            let (sender, receiver) = mpsc::channel();
            source.sender = Some(sender);
            source.restore_image_policy();
            assert_eq!(
                matches!(receiver.try_recv(), Ok(Job::RestoreImagePolicy)),
                sent
            );
        }
    }

    #[test]
    fn prepared_release_is_deferred_to_the_ordered_actor_loop() {
        let mut cache = bead_render::tree::TreeCache::default();
        let job = Job::ReleasePrepared(Vec::new());
        assert!(matches!(
            prepare_resource_job(job, &mut cache, Default::default()),
            Err(Job::ReleasePrepared(_))
        ));
    }

    #[test]
    fn compositor_frame_coalesces_until_its_own_transaction_settles() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        let deadline = std::time::Instant::now();
        source.mirror = Arc::new(Mirror {
            wakeup_at: Some(deadline),
            ..Default::default()
        });
        let (sender, receiver) = mpsc::channel();
        source.sender = Some(sender);
        assert_eq!(source.wakeup_at(), Some(deadline));
        source.stage(UiEvent::Model(Default::default())).unwrap();
        assert!(source.wakeup_at().is_none());
        source.stage(UiEvent::Model(Default::default())).unwrap();
        assert!(matches!(
            receiver.try_recv(),
            Ok(Job::Stage(UiEvent::Model(_), _))
        ));
        assert!(receiver.try_recv().is_err());
        let packet = |animation_frame, phase, mirror| {
            UiEvent::Worker(Arc::new(Packet {
                resume: false,
                animation_frame,
                phase,
                token: 1,
                scene: None,
                mirror,
                error: None,
                reload: false,
                wallpaper_palette: None,
            }))
        };
        source.stage(packet(false, Phase::Accepted, None)).unwrap();
        assert!(
            source.wakeup_at().is_none(),
            "an earlier input cannot release frame credit"
        );
        source.stage(packet(true, Phase::Ready, None)).unwrap();
        assert!(
            source.wakeup_at().is_none(),
            "GPU preparation is still in flight"
        );
        source
            .stage(packet(
                true,
                Phase::Settled,
                Some(Arc::new(Mirror::default())),
            ))
            .unwrap();
        assert!(!source.frame_pending);
        assert!(
            source.wakeup_at().is_none(),
            "settled idle view has no more callback work"
        );
    }

    /// B0553: a refusal of a staged candidate's image stages the candidate (it draws without the
    /// image and asks again); any other preparation error is still an error.
    #[test]
    fn a_refused_image_stages_its_candidate_and_a_failure_does_not() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        (source.candidate, source.preparation_retry) = (Some(Arc::new(scene())), true);
        let prepared = |error: &str| UiEvent::ResourcesPrepared(Err(error.into()));
        let staged = source.stage(prepared("retained cache byte budget exceeded"));
        assert!(staged.unwrap().is_some());
        assert!(!source.preparation_retry_pending());
        assert!(source.stage(prepared("CPU snapshot failed")).is_err());
    }

    #[test]
    fn slide_finished_reaches_the_worker_as_a_job() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        let (sender, receiver) = mpsc::channel();
        source.sender = Some(sender);
        source.slide_finished(true);
        source.slide_finished(false);
        assert!(matches!(receiver.try_recv(), Ok(Job::SlideFinished(true))));
        assert!(matches!(receiver.try_recv(), Ok(Job::SlideFinished(false))));
    }

    /// B0605: a bake hands off no edge template only at rest, armed, with its body moved.
    #[test]
    fn a_body_moving_at_rest_while_armed_hands_off_no_edge_template() {
        let tall = |h: f32| Some(Rect::new(0., 0., 320., h));
        // (case, at rest, armed, body, hands off), in production order.
        let rows = [
            ("open", false, true, tall(120.), true),
            ("open slide frame", false, true, tall(120.), true),
            ("grow tick", true, true, tall(140.), false),
            ("grow tick", true, true, tall(160.), false),
            ("final tick", true, false, tall(180.), true),
            ("colour-only tick", true, true, tall(180.), true),
            ("shrink tick", true, true, tall(170.), false),
            ("mid-shrink close", false, true, tall(160.), true),
            ("close tick", false, true, tall(150.), true),
            ("reopen, settled", true, true, tall(150.), true),
        ];
        let mut last = None;
        for (case, at_rest, armed, body, want) in rows {
            assert_eq!(hands_off(at_rest, armed, body, &mut last), want, "{case}");
            assert_eq!(last, body, "{case}: the last body");
        }
        // A panel with no named body always hands off.
        let mut last = None;
        assert!((0..3).all(|_| hands_off(true, true, None, &mut last)));
    }

    #[test]
    fn unchanged_frame_interval_sends_no_worker_job_and_queued_changes_coalesce() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        let (sender, receiver) = mpsc::channel();
        source.sender = Some(sender);
        let slow = Duration::from_nanos(1_000_000_000_000 / 60_000);
        let fast = Duration::from_nanos(1_000_000_000_000 / 120_000);
        source.frame_interval(slow);
        source.frame_interval(slow);
        assert!(
            matches!(receiver.try_recv(), Ok(Job::FrameInterval(interval)) if interval == slow)
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        let mut queue = VecDeque::new();
        enqueue(&mut queue, Job::FrameInterval(slow));
        enqueue(&mut queue, Job::FrameInterval(fast));
        assert_eq!(queue.len(), 1);
        assert!(
            matches!(queue.pop_front(), Some(Job::FrameInterval(interval)) if interval == fast)
        );
        source.frame_interval(fast);
        assert!(
            matches!(receiver.try_recv(), Ok(Job::FrameInterval(interval)) if interval == fast)
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    #[test]
    fn worker_dismissal_and_cursor_use_the_topmost_clipped_polygon_hit() {
        let background = InputRegion {
            include_in_bounds: true,
            id: "background".into(),
            rect: bead_render::Rect::new(0., 0., 100., 100.),
            clip: None,
            hit_polygon: None,
            cursor: "default",
            edge_hover: false,
            dismiss: true,
            prepare_panel: false,
            prepare_view: None,
            prepare_center: None,
        };
        let mut card = background.clone();
        card.id = "card".into();
        card.rect = bead_render::Rect::new(10., 10., 80., 80.);
        card.hit_polygon = Some(vec![
            [0.25, 0.],
            [0.75, 0.],
            [1., 0.5],
            [0.75, 1.],
            [0.25, 1.],
            [0., 0.5],
        ]);
        card.dismiss = false;
        card.cursor = "pointer";
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        source.mirror = Arc::new(Mirror {
            regions: vec![background, card],
            ..Default::default()
        });
        assert!(
            !source.dismiss_at(50., 50.),
            "a card press must not activate its background"
        );
        assert!(
            source.dismiss_at(11., 11.),
            "a hexagon corner belongs to the background"
        );
        assert_eq!(source.pointer_cursor(50., 50.), "pointer");
        assert_eq!(source.pointer_cursor(11., 11.), "default");
        Arc::get_mut(&mut source.mirror).unwrap().regions[1].clip =
            Some(bead_render::Rect::new(20., 20., 60., 60.));
        assert!(
            source.dismiss_at(15., 50.),
            "clipped-out card pixels belong to the background"
        );
        assert!(!source.dismiss_at(50., 50.));
    }
    struct Mock {
        commits: Arc<AtomicUsize>,
        panic: bool,
        scales: Vec<f32>,
        expected_scales: Option<Vec<f32>>,
    }
    impl SceneSource for Mock {
        fn scales(&mut self, scales: Vec<f32>) {
            self.scales = scales;
        }
        fn input_regions(&self) -> Vec<InputRegion> {
            vec![InputRegion {
                include_in_bounds: true,
                hit_polygon: None,
                id: "button".into(),
                rect: bead_render::Rect::new(0., 0., 16., 16.),
                clip: None,
                cursor: "pointer",
                edge_hover: true,
                dismiss: false,
                prepare_panel: false,
                prepare_view: None,
                prepare_center: None,
            }]
        }
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            if self.panic {
                panic!("worker proof panic");
            }
            if let Some(expected) = &self.expected_scales {
                assert_eq!(&self.scales, expected, "scale hint must precede projection");
            }
            Ok(Some(scene()))
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            "accepted".into()
        }
        fn saved_state(&self) -> serde_json::Value {
            serde_json::json!({"page":"details"})
        }
        fn commit(&mut self) -> bool {
            self.commits.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    #[test]
    fn a_source_without_scroll_viewports_lists_none() {
        let mock = Mock {
            commits: Default::default(),
            panic: false,
            scales: vec![],
            expected_scales: None,
        };
        assert!(mock.scroll_viewports().is_empty());
    }
    /// B0562: a mirror read builds the summary and the resource line only for a diagnostic.
    #[test]
    fn b0562_mirror_builds_summary_and_resources_only_for_diagnostics() {
        struct Counted(Arc<AtomicUsize>);
        impl SceneSource for Counted {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(None)
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_summary(&self) -> String {
                self.0.fetch_add(1, Ordering::SeqCst);
                r#"{"count":1}"#.into()
            }
            fn resource_counts(&self) -> String {
                self.0.fetch_add(1, Ordering::SeqCst);
                "markup_vm_bytes=4096".into()
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        let builds = Arc::new(AtomicUsize::new(0));
        let source = Counted(builds.clone());
        let cache = bead_render::tree::TreeCache::default();
        let mut last = Arc::new(Mirror::default());
        let read = |wanted, last: &mut Arc<Mirror>| {
            Mirror::read(&source, &cache, 0, (0, 0), wanted, (false, false), last)
        };
        let quiet = read((false, false), &mut last);
        assert_eq!(builds.load(Ordering::SeqCst), 0, "no diagnostic, no build");
        assert_eq!((&*quiet.summary, quiet.resources.as_str()), ("", ""));
        let verbose = read((true, true), &mut last);
        assert_eq!(builds.load(Ordering::SeqCst), 2);
        assert_eq!(*verbose.summary, source.state_summary());
        assert_eq!(verbose.resources, source.resource_counts());
    }
    #[test]
    fn settled_packets_share_state_copies_until_the_source_revision_changes() {
        struct Settled {
            revision: Option<Arc<std::sync::atomic::AtomicU64>>,
            reads: Arc<AtomicUsize>,
        }
        impl SceneSource for Settled {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(None)
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_revision(&self) -> Option<u64> {
                self.revision.as_ref().map(|r| r.load(Ordering::SeqCst))
            }
            fn state_summary(&self) -> String {
                let read = self.reads.fetch_add(1, Ordering::SeqCst);
                format!("read {read}")
            }
            fn saved_state(&self) -> serde_json::Value {
                serde_json::json!({"page": "details"})
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        for revisioned in [true, false] {
            let revision = Arc::new(std::sync::atomic::AtomicU64::new(7));
            let reads = Arc::new(AtomicUsize::new(0));
            let source_revision = revisioned.then(|| revision.clone());
            let source_reads = reads.clone();
            let mut source = Source::new(
                Box::new(move || {
                    Ok(Box::new(Settled {
                        revision: source_revision,
                        reads: source_reads,
                    }))
                }),
                scene(),
            );
            source.diagnostics = (true, true); // as under verbose logging (B0562)
            let (sender, receiver) = mpsc::channel();
            source.services(Box::new(move |event| {
                let _ = sender.send(event);
            }));
            let settle = |source: &mut Source| {
                source.stage(UiEvent::Hover { x: 1., y: 1. }).unwrap();
                let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
                let UiEvent::Worker(packet) = &event else {
                    panic!("worker packet expected")
                };
                assert!(packet.is_settled());
                let mirror = packet.mirror.clone().unwrap();
                assert!(source.stage(event).unwrap().is_none());
                assert_eq!(source.state_summary(), *mirror.summary);
                assert_eq!(source.saved_state(), serde_json::json!({"page": "details"}));
                mirror
            };
            let first = settle(&mut source);
            let second = settle(&mut source);
            assert_eq!(&*first.summary, "read 0");
            if revisioned {
                assert_eq!(&*second.summary, "read 0");
                assert_eq!(
                    reads.load(Ordering::SeqCst),
                    1,
                    "no-change packet reuses its copies"
                );
                assert!(Arc::ptr_eq(&first.summary, &second.summary));
                assert!(Arc::ptr_eq(&first.saved_state, &second.saved_state));
                revision.store(8, Ordering::SeqCst);
                let third = settle(&mut source);
                assert_eq!(&*third.summary, "read 1", "a new revision reads again");
            } else {
                assert_eq!(
                    &*second.summary, "read 1",
                    "an unknown revision always reads"
                );
            }
        }
    }
    #[test]
    fn animation_frames_share_state_copies_and_the_last_frame_reads_anew() {
        struct Animated {
            revision: Arc<std::sync::atomic::AtomicU64>,
            frames: Arc<AtomicUsize>,
            reads: Arc<AtomicUsize>,
        }
        impl SceneSource for Animated {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(None)
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_revision(&self) -> Option<u64> {
                Some(self.revision.load(Ordering::SeqCst))
            }
            fn wakeup_at(&self) -> Option<std::time::Instant> {
                (self.frames.load(Ordering::SeqCst) > 0)
                    .then(|| std::time::Instant::now() + Duration::from_secs(1))
            }
            fn state_summary(&self) -> String {
                let read = self.reads.fetch_add(1, Ordering::SeqCst);
                format!("read {read}")
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        // The last frame ends the animation with and without a new revision; both read anew.
        for last_commits in [true, false] {
            let revision = Arc::new(std::sync::atomic::AtomicU64::new(1));
            let frames = Arc::new(AtomicUsize::new(2));
            let reads = Arc::new(AtomicUsize::new(0));
            let (source_revision, source_frames, source_reads) =
                (revision.clone(), frames.clone(), reads.clone());
            let mut source = Source::new(
                Box::new(move || {
                    Ok(Box::new(Animated {
                        revision: source_revision,
                        frames: source_frames,
                        reads: source_reads,
                    }))
                }),
                scene(),
            );
            source.diagnostics = (true, true); // as under verbose logging (B0562)
            let (sender, receiver) = mpsc::channel();
            source.services(Box::new(move |event| {
                let _ = sender.send(event);
            }));
            let run = |source: &mut Source, event: UiEvent| {
                source.stage(event).unwrap();
                let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
                let UiEvent::Worker(packet) = &event else {
                    panic!("worker packet expected")
                };
                let mirror = packet.mirror.clone().unwrap();
                assert!(source.stage(event).unwrap().is_none());
                mirror
            };
            let frame = || UiEvent::Model(Default::default());
            // An input starts the animation: its copies are read once.
            let start = run(&mut source, UiEvent::Hover { x: 1., y: 1. });
            assert_eq!(&*start.summary, "read 0");
            // Frames that schedule another commit (a new revision each) but share the copies.
            for _ in 0..2 {
                revision.fetch_add(1, Ordering::SeqCst);
                let moving = run(&mut source, frame());
                assert!(moving.wakeup_at.is_some());
                assert!(Arc::ptr_eq(&start.summary, &moving.summary));
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1, "no copies during motion");
            // The frame that ends the animation, where the content settles, reads it.
            frames.store(0, Ordering::SeqCst);
            if last_commits {
                revision.fetch_add(1, Ordering::SeqCst);
            }
            let settled = run(&mut source, frame());
            assert!(settled.wakeup_at.is_none());
            assert_eq!(&*settled.summary, "read 1", "the end of motion reads anew");
            // An input after the animation shares the settled copies again.
            let after = run(&mut source, UiEvent::Hover { x: 2., y: 2. });
            assert!(Arc::ptr_eq(&settled.summary, &after.summary));
            assert_eq!(reads.load(Ordering::SeqCst), 2);
        }
    }
    /// B0586: a mirrored view whose state (revision, deadline, drag, a flag) a test sets; it
    /// keeps the address of the last scales it was given.
    #[derive(Default)]
    struct Still {
        revision: Arc<std::sync::atomic::AtomicU64>,
        deadline: std::cell::Cell<bool>,
        drag: std::cell::Cell<bool>,
        cancel: std::cell::Cell<bool>,
        scales: Arc<AtomicUsize>,
    }
    impl SceneSource for Still {
        fn scales(&mut self, scales: Vec<f32>) {
            self.scales
                .store(scales.as_ptr() as usize, Ordering::SeqCst);
        }
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            Ok(None)
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn state_revision(&self) -> Option<u64> {
            Some(self.revision.load(Ordering::SeqCst))
        }
        fn wakeup_at(&self) -> Option<std::time::Instant> {
            self.deadline.get().then(std::time::Instant::now)
        }
        fn drag_visuals(&self) -> Vec<crate::DragVisual> {
            if !self.drag.get() {
                return Vec::new();
            }
            vec![crate::DragVisual {
                id: "thumb".into(),
                grab: bead_render::Rect::new(0., 0., 4., 4.),
                travel: (0., 10.),
                pointer: (0., 4.),
                fill: None,
                local_feedback: false,
                release_serial: 0,
            }]
        }
        fn focused_cancel(&self) -> bool {
            self.cancel.get()
        }
        fn input_regions(&self) -> Vec<InputRegion> {
            vec![InputRegion {
                include_in_bounds: true,
                hit_polygon: None,
                id: "button".into(),
                rect: bead_render::Rect::new(0., 0., 16., 16.),
                clip: None,
                cursor: "pointer",
                edge_hover: false,
                dismiss: false,
                prepare_panel: true,
                prepare_view: Some("calendar".into()),
                prepare_center: None,
            }]
        }
        fn surrounding_text(&self) -> Option<(String, i32, i32)> {
            Some(("text".into(), 4, 4))
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    /// B0586: a no-op hover's read shares the last mirror and allocates nothing (a fresh read of
    /// this view allocates its region, id, view and text); a new revision, a live deadline or
    /// drag, a changed flag or count, a resource line or a read for another job reads anew.
    #[test]
    fn b0586_a_no_op_hover_shares_the_last_mirror_while_nothing_it_holds_may_change() {
        let source = Still::default();
        let cache = bead_render::tree::TreeCache::default();
        let mut last = Arc::new(Mirror::default());
        let mut read = |hover: bool, jobs: (u64, u64), resources: bool| {
            let wanted = (false, resources);
            Mirror::read(&source, &cache, 0, jobs, wanted, (false, hover), &mut last)
        };
        // Whether a hover's read after `change` shared the read before it, and its allocations.
        // B0571's test turns accessibility on for a moment, which reads anew: try that pair again.
        let mut shares = |change: &dyn Fn(bool), counts: (u64, u64), resources: bool| {
            (0..20)
                .find_map(|_| {
                    let quiet = !crate::accessibility::active();
                    let before = read(false, (0, 0), false);
                    change(true);
                    let (after, made) = allocations(|| read(true, counts, resources));
                    change(false);
                    let shared = Arc::ptr_eq(&before, &after);
                    (quiet && !crate::accessibility::active()).then_some((shared, made))
                })
                .expect("accessibility turned off again")
        };
        let none = |_: bool| {};
        assert_eq!(
            shares(&none, (0, 0), false),
            (true, 0),
            "shared, without an allocation"
        );
        let changes: [&dyn Fn(bool); 4] = [
            &|on| source.revision.store(u64::from(on), Ordering::SeqCst),
            &|on| source.deadline.set(on),
            &|on| source.drag.set(on),
            &|on| source.cancel.set(on),
        ];
        for (n, change) in changes.into_iter().enumerate() {
            assert!(!shares(change, (0, 0), false).0, "change {n} reads anew");
        }
        assert!(!shares(&none, (1, 0), false).0, "a resource job reads anew");
        assert!(!shares(&none, (0, 1), false).0, "a restore reads anew");
        assert!(!shares(&none, (0, 0), true).0, "a resource line reads anew");
        let (plain, made) = allocations(|| read(false, (0, 0), false));
        assert_eq!(
            (plain.regions.len(), made),
            (1, 5),
            "the mirror, region, id, view and text"
        );
        let again = read(false, (0, 0), false);
        assert!(!Arc::ptr_eq(&plain, &again), "only a hover shares");
    }
    /// B0586: only a hover whose stage was the sole source call since the last read shares that
    /// read; a job in between (a viewport) or a new revision reads anew.
    #[test]
    fn b0586_a_hover_shares_a_mirror_only_right_after_its_read() {
        let revision = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let shared_revision = revision.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Still {
                    revision: shared_revision,
                    ..Default::default()
                }))
            }),
            scene(),
        );
        source.diagnostics = (false, false);
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let settle = |source: &mut Source, event: UiEvent| {
            source.stage(event).unwrap();
            let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            let UiEvent::Worker(packet) = &event else {
                panic!("worker packet expected")
            };
            assert!(packet.is_settled());
            let mirror = packet.mirror.clone().unwrap();
            assert!(source.stage(event).unwrap().is_none());
            mirror
        };
        let pair = |source: &mut Source, first: UiEvent, between: &dyn Fn(&mut Source)| {
            let first = settle(source, first);
            between(source);
            Arc::ptr_eq(&first, &settle(source, UiEvent::Hover { x: 2., y: 1. }))
        };
        let hover = || UiEvent::Hover { x: 1., y: 1. };
        let quiet = || !crate::accessibility::active();
        // B0571's test turns accessibility on for a moment, which reads anew: try again.
        assert!(
            (0..20).any(|_| quiet() && pair(&mut source, hover(), &|_| {}) && quiet()),
            "a no-op hover right after a read shares it"
        );
        let click = || UiEvent::Click { x: 1., y: 1. };
        assert!(
            (0..20).any(|_| quiet() && pair(&mut source, click(), &|_| {}) && quiet()),
            "a click that staged nothing was read too"
        );
        // B0599: the worker waits for a job when the window hands it a scene to drop.
        let discard = |source: &mut Source| {
            std::thread::sleep(Duration::from_millis(20));
            source.discard(Arc::new(scene()));
        };
        assert!(
            (0..20).any(|_| quiet() && pair(&mut source, hover(), &discard) && quiet()),
            "a discarded scene in between is no job"
        );
        let viewport = |source: &mut Source| assert!(source.viewport(8, 8));
        assert!(
            !pair(&mut source, hover(), &viewport),
            "a job in between reads anew"
        );
        let next = |_: &mut Source| {
            revision.fetch_add(1, Ordering::SeqCst);
        };
        assert!(
            !pair(&mut source, hover(), &next),
            "a new revision reads anew"
        );
    }
    /// B0586: a bar's prepare lookup borrows a worker's mirrored regions (no copy per motion)
    /// and finds the topmost hit, as the copied lookup does for a source that lends none.
    #[test]
    fn b0586_a_prepare_lookup_borrows_the_mirrored_regions() {
        use crate::protocols::prepare_region_at;
        let still = Still::default();
        let parent = still.input_regions().remove(0);
        let mut child = parent.clone();
        (child.id, child.rect) = ("child".to_owned(), bead_render::Rect::new(4., 4., 8., 8.));
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        source.mirror = Arc::new(Mirror {
            regions: vec![parent, child],
            ..Default::default()
        });
        let (child, made) = allocations(|| {
            let hit = prepare_region_at(&source, (5., 5.));
            matches!(hit, Some(Cow::Borrowed(r)) if r.id == "child")
        });
        assert_eq!((child, made), (true, 0), "the child, borrowed");
        let parent = prepare_region_at(&source, (1., 1.));
        assert!(matches!(parent, Some(Cow::Borrowed(r)) if r.id == "button"));
        assert!(prepare_region_at(&source, (20., 1.)).is_none());
        let owned = prepare_region_at(&still, (5., 5.));
        assert!(matches!(owned, Some(Cow::Owned(r)) if r.id == "button"));
    }
    /// B0586: the job kinds a pointer motion or a frame stages are static and spelled as the
    /// formatted ones; a busy window counts a kind it has seen without copying it.
    #[test]
    fn b0586_motion_kinds_are_static_and_a_seen_kind_is_counted_in_place() {
        let events = [
            UiEvent::Hover { x: 1., y: 1. },
            UiEvent::Drag { x: 1., y: 1. },
            UiEvent::LocalDrag { x: 1., y: 1. },
            UiEvent::Model(Default::default()),
        ];
        for event in events {
            let formatted = format!("Stage/{}", event_kind(&event));
            let job = Job::Stage(event, vec![1.]);
            let (kind, made) = allocations(|| job_kind(&job));
            assert!(matches!(kind, Cow::Borrowed(_)), "{formatted} is static");
            assert_eq!((&*kind, made), (formatted.as_str(), 0));
        }
        let mut busy = BusyWindow::new(30, 25.);
        let at = std::time::Instant::now();
        busy.record(at, "Stage/Hover", 1, [0; 4], false, &[]);
        let (_, made) = allocations(|| busy.record(at, "Stage/Hover", 1, [0; 4], false, &[]));
        assert_eq!((made, busy.kinds["Stage/Hover"].0), (0, 2), "in place");
    }
    /// B0586: a stage hands the source its job's own scales (no copy per job).
    #[test]
    fn b0586_a_stage_moves_its_scales_into_the_source() {
        let given = Arc::new(AtomicUsize::new(0));
        let source_given = given.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Still {
                    scales: source_given,
                    ..Default::default()
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let scales = vec![1.5];
        let sent = scales.as_ptr() as usize;
        let hover = UiEvent::Hover { x: 1., y: 1. };
        source.send_counted(Job::Stage(hover, scales)).unwrap();
        let packet = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(packet, UiEvent::Worker(_)));
        assert_eq!(given.load(Ordering::SeqCst), sent, "the job's own vector");
    }
    /// B0586: the `ui:` busy labels of a pointer motion's events and packets are static, with the
    /// bytes of the formatted labels.
    #[test]
    fn b0586_motion_busy_labels_are_static() {
        let hover = || Box::new(UiEvent::Hover { x: 1., y: 1. });
        let packet = Packet {
            resume: false,
            animation_frame: false,
            phase: Phase::Settled,
            token: 1,
            scene: None,
            mirror: None,
            error: None,
            reload: false,
            wallpaper_palette: None,
        };
        for event in [
            UiEvent::Output(1, "DP-1".into(), hover()),
            UiEvent::Panel(1, hover()),
            UiEvent::Window(1, hover()),
            *hover(),
            UiEvent::Drag { x: 1., y: 1. },
            UiEvent::Worker(Arc::new(packet)),
            UiEvent::Model(Default::default()),
        ] {
            let formatted = format!("ui:{}", bead_core::profile::variant_name(&event));
            let (label, made) = allocations(|| crate::transactions::ui_label(&event));
            assert!(matches!(label, Cow::Borrowed(_)), "{formatted} is static");
            assert_eq!((&*label, made), (formatted.as_str(), 0));
        }
    }
    #[test]
    fn accepted_packets_accept_the_ready_candidate_without_resending_it() {
        let commits = Arc::new(AtomicUsize::new(0));
        let count = commits.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Mock {
                    commits: count,
                    panic: false,
                    scales: vec![],
                    expected_scales: None,
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.stage(UiEvent::Reload).unwrap();
        let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let staged = source.stage(ready).unwrap().unwrap();
        assert!(!source.commit(), "Ready only acknowledges");
        let accepted = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let UiEvent::Worker(packet) = &accepted else {
            panic!("worker packet expected")
        };
        assert!(packet.is_accepted() && packet.scene.is_none());
        let shared = source
            .stage(accepted)
            .unwrap()
            .expect("the candidate is accepted");
        let json = |scene: &Scene| serde_json::to_value(&scene.primitives).unwrap();
        assert_eq!(json(&shared), json(&staged));
        let frame = |scene: &Scene| scene.prepared[&1_f32.to_bits()].clone();
        assert!(Arc::ptr_eq(&frame(&shared), &frame(&staged)));
        assert!(source.commit());
        assert_eq!(json(&source.current), json(&staged));
        assert!(Arc::ptr_eq(&frame(&source.current), &frame(&staged)));
        assert_eq!(commits.load(Ordering::SeqCst), 1);
    }
    /// B0599: the window stages one shared scene from its Ready packet through the commit, with
    /// no copy on the UI thread, and hands the scene it replaces back to the worker to drop.
    #[test]
    fn b0599_the_window_shares_its_staged_scene_and_hands_the_old_one_back() {
        let mut source = Source::new(
            Box::new(|| {
                Ok(Box::new(Mock {
                    commits: Default::default(),
                    panic: false,
                    scales: vec![],
                    expected_scales: None,
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let packet = || receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        // What the window draws: its fallback, then each committed scene.
        let mut drawn = Arc::new(scene());
        let mut replaced = vec![Arc::downgrade(&drawn)];
        for _ in 0..2 {
            source.stage(UiEvent::Reload).unwrap();
            let staged = source.stage_shared(packet()).unwrap().unwrap();
            let candidate = source.candidate.as_ref().unwrap();
            assert!(Arc::ptr_eq(&staged, candidate), "Ready: no copy");
            assert!(!source.commit(), "Ready only acknowledges");
            let accepted = source.stage_shared(packet()).unwrap().unwrap();
            assert!(Arc::ptr_eq(&accepted, &staged), "Accepted: the Ready scene");
            assert!(source.commit());
            assert!(Arc::ptr_eq(&source.current, &staged), "the commit moves it");
            drop(staged);
            replaced.push(Arc::downgrade(&accepted));
            source.discard(std::mem::replace(&mut drawn, accepted));
            assert_eq!(Arc::strong_count(&drawn), 2, "the window and the source");
        }
        source.stage(UiEvent::Reload).unwrap();
        let _ready = packet();
        let alive = replaced.iter().map(|scene| scene.upgrade().is_some());
        assert_eq!(alive.collect::<Vec<_>>(), [false, false, true]);
    }
    /// B0599: a discarded scene reaches the worker alive, and its queue drops it there without
    /// queueing it: it takes no pending credit and bars no hover coalesce.
    #[test]
    fn b0599_a_discarded_scene_drops_on_the_worker_and_is_no_job() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        let (sender, receiver) = mpsc::channel();
        source.sender = Some(sender);
        let old = Arc::new(scene());
        let weak = Arc::downgrade(&old);
        source.discard(old);
        assert!(weak.upgrade().is_some(), "the UI thread does not drop it");
        assert_eq!(source.pending.load(Ordering::SeqCst), 0);
        let job = receiver.try_recv().expect("a Discard job");
        let Job::Discard(scene) = &job else {
            panic!("a Discard job expected")
        };
        assert!(std::ptr::eq(Arc::as_ptr(scene), weak.as_ptr()));
        let hover = |x| Job::Stage(UiEvent::Hover { x, y: 1. }, vec![1.]);
        let (mut queue, pending) = (VecDeque::from([hover(1.)]), AtomicUsize::new(1));
        enqueue_pending(&mut queue, job, &pending, &mut Absorbed::default());
        assert!(weak.upgrade().is_none(), "dropped, never queued");
        enqueue_pending(&mut queue, hover(2.), &pending, &mut Absorbed::default());
        assert_eq!(queue.len(), 1, "the hovers still coalesce");
    }
    #[test]
    fn content_scroll_queue_preserves_travel_without_replaying_every_sample() {
        let mut queue = VecDeque::new();
        for delta in [8., 8., -3.] {
            enqueue(
                &mut queue,
                Job::ContentScroll(
                    UiEvent::Scroll {
                        x: 10.,
                        y: 20.,
                        delta,
                    },
                    vec![1.],
                ),
            );
        }
        assert_eq!(
            queue.len(),
            2,
            "a reversal preserves clamping at the content edge"
        );
        assert!(matches!(
            queue.pop_front(),
            Some(Job::ContentScroll(UiEvent::Scroll { delta: 16., .. }, _))
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::ContentScroll(UiEvent::Scroll { delta: -3., .. }, _))
        ));
        for _ in 0..2 {
            enqueue(
                &mut queue,
                Job::Stage(
                    UiEvent::Scroll {
                        x: 10.,
                        y: 20.,
                        delta: 1.,
                    },
                    vec![1.],
                ),
            );
        }
        assert_eq!(
            queue.len(),
            2,
            "action scrolls must retain every physical event"
        );
        enqueue(&mut queue, Job::Stage(UiEvent::Release, vec![1.]));
        enqueue(
            &mut queue,
            Job::ContentScroll(
                UiEvent::Scroll {
                    x: 10.,
                    y: 20.,
                    delta: -1.,
                },
                vec![1.],
            ),
        );
        assert_eq!(queue.len(), 4, "release is an ordering barrier");
    }

    #[test]
    fn pointer_queue_keeps_latest_position_and_gesture_barriers() {
        let mut queue = VecDeque::new();
        for x in 0..100 {
            enqueue(
                &mut queue,
                Job::Stage(UiEvent::Hover { x: x as f32, y: 1. }, vec![1.5]),
            );
        }
        enqueue(
            &mut queue,
            Job::Stage(UiEvent::Click { x: 99., y: 1. }, vec![1.5]),
        );
        for x in 100..200 {
            enqueue(
                &mut queue,
                Job::Stage(UiEvent::Drag { x: x as f32, y: 1. }, vec![1.5]),
            );
        }
        enqueue(&mut queue, Job::Stage(UiEvent::Release, vec![1.5]));
        enqueue(
            &mut queue,
            Job::Stage(UiEvent::Hover { x: 200., y: 1. }, vec![1.5]),
        );
        assert_eq!(queue.len(), 5);
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Hover { x: 99., .. }, _))
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Click { .. }, _))
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Drag { x: 199., .. }, _))
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Release, _))
        ));
    }
    #[test]
    fn adjacent_empty_models_merge_and_everything_else_is_a_barrier() {
        let empty = || Job::Stage(UiEvent::Model(Default::default()), vec![1.]);
        let full = || {
            Job::Stage(
                UiEvent::Model([("k".to_string(), bead_core::Value::Text("v".into()))].into()),
                vec![1.],
            )
        };
        let run = |jobs: Vec<Job>| {
            let mut queue = VecDeque::new();
            for job in jobs {
                enqueue(&mut queue, job);
            }
            queue.len()
        };
        assert_eq!(run(vec![empty(), empty(), empty()]), 1);
        assert_eq!(run(vec![empty(), full(), empty()]), 3);
        let click = || Job::Stage(UiEvent::Click { x: 1., y: 1. }, vec![1.]);
        assert_eq!(run(vec![empty(), click(), empty()]), 3);
        let scroll = || {
            Job::ContentScroll(
                UiEvent::Scroll {
                    x: 1.,
                    y: 1.,
                    delta: 1.,
                },
                vec![1.],
            )
        };
        assert_eq!(run(vec![scroll(), empty(), scroll(), empty()]), 4);
    }
    #[test]
    fn budget_retirement_retries_once_and_shutdown_never_waits_for_ui_ack() {
        struct Large(Scene);
        impl SceneSource for Large {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(Some(self.0.clone()))
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_summary(&self) -> String {
                String::new()
            }
            fn commit(&mut self) -> bool {
                panic!("failed resources must never commit")
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        let mut fixture = scene();
        fixture.asset_data.insert(
            "too-large-unused".into(),
            Arc::from(vec![0u8; 40 * bead_core::cache::MIB]),
        );
        for acknowledge in [true, false] {
            let fixture = fixture.clone();
            let mut source = Source::new(Box::new(move || Ok(Box::new(Large(fixture)))), scene())
                .with_image_policy(bead_render::tree::ImagePolicy::UploadOnly);
            let (sender, receiver) = mpsc::channel();
            source.services(Box::new(move |event| {
                let _ = sender.send(event);
            }));
            source.stage(UiEvent::Reload).unwrap();
            let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            let UiEvent::RetireResources(request) = event else {
                panic!("retirement request expected")
            };
            assert!(source.resources_retired());
            if acknowledge {
                request.finish(Ok(()));
                let failed = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
                assert!(matches!(&failed, UiEvent::Worker(packet) if packet.is_failed()));
                assert!(source.stage(failed).is_err());
                assert!(source.alive(), "a failed bake keeps its worker");
                assert!(!source.resources_retired());
                assert!(
                    receiver.try_recv().is_err(),
                    "one retirement/retry, no busy loop"
                );
            }
            let (done, completed) = mpsc::channel();
            let dropper = std::thread::spawn(move || {
                if let Some(worker) = source.stop() {
                    let _ = worker.join();
                }
                let _ = done.send(());
            });
            completed
                .recv_timeout(Duration::from_secs(2))
                .expect("shutdown must service Stop while retirement Ack is missing");
            dropper.join().unwrap();
        }
    }
    #[test]
    fn cpu_resource_job_completes_while_worker_waits_for_gpu_ack() {
        let mut fixture = scene();
        fixture.primitives[0] = bead_render::Primitive::Image {
            opacity: 1.,
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        let mut renderer = bead_render::renderer(bead_render::RendererKind::Cpu).unwrap();
        let error = renderer.prepare_on_ui(&fixture, 1.).unwrap_err();
        let request = error
            .downcast_ref::<bead_render::tree::CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        let commits = Arc::new(AtomicUsize::new(0));
        let count = commits.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Mock {
                    commits: count,
                    panic: false,
                    scales: vec![],
                    expected_scales: None,
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send((event, std::thread::current().id()));
        }));
        source.stage(UiEvent::Reload).unwrap();
        let (ready, _) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let staged = source.stage(ready).unwrap().unwrap();
        source.prepare_cpu(request.clone()).unwrap();
        assert!(source.preparation_retry_pending());
        let (event, worker) = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("resource job must not wait for Ack");
        assert_ne!(worker, std::thread::current().id());
        assert!(matches!(event, UiEvent::ResourcesPrepared(Ok(()))));
        let retry = source.stage(event).unwrap().unwrap();
        assert_eq!(retry.resource_revision, staged.resource_revision);
        assert!(!source.preparation_retry_pending());
        renderer.prepare_on_ui(&fixture, 1.).unwrap();
        assert!(!source.commit());
        let (accepted, _) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        source.stage(accepted).unwrap();
        assert!(source.commit());
        assert_eq!(
            commits.load(Ordering::SeqCst),
            1,
            "hydration never duplicates source commit"
        );
    }
    #[test]
    fn image_hydration_is_deduplicated_and_runs_on_the_source_worker() {
        let mut fixture = scene();
        fixture.primitives[0] = bead_render::Primitive::Image {
            opacity: 1.,
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        let mut cache = bead_render::tree::TreeCache::default()
            .with_image_policy(bead_render::tree::ImagePolicy::DeferredUpload);
        cache.prepare(&fixture, 1.).unwrap();
        let payload = cache.frame.as_ref().unwrap().items[0]
            .image
            .clone()
            .unwrap();
        assert!(payload.pending());
        let commits = Arc::new(AtomicUsize::new(0));
        let count = commits.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Mock {
                    commits: count,
                    panic: false,
                    scales: vec![],
                    expected_scales: None,
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send((event, std::thread::current().id()));
        }));
        let caller = std::thread::current().id();
        source
            .prepare_images(vec![payload.clone(), payload.clone()])
            .unwrap();
        let (event, worker) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(event, UiEvent::ResourcesPrepared(Ok(()))));
        assert_ne!(caller, worker);
        assert!(!payload.pending());
        assert!(
            payload.mark_requested(),
            "worker completes the in-flight flag"
        );
        payload.finish_request(None);
        assert_eq!(
            commits.load(Ordering::SeqCst),
            0,
            "hydration never commits source state"
        );
        assert!(
            receiver.try_recv().is_err(),
            "duplicate payload produces one hydration job"
        );
    }
    #[test]
    fn an_idle_worker_hydrates_the_zero_opacity_images_its_frame_skipped() {
        // B0377: a far pick's new pearls start at opacity 0; they bake behind the frame.
        let mut fixture = scene();
        fixture.primitives[0] = bead_render::Primitive::Image {
            opacity: 0.,
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        let mut cache = bead_render::tree::TreeCache::default()
            .with_image_policy(bead_render::tree::ImagePolicy::UploadOnly);
        cache.prepare(&fixture, 1.).unwrap();
        let payload = cache.next_prefetch().expect("skipped by the frame");
        let (sender, receiver) = mpsc::channel();
        sender.send(Job::Idle(false)).unwrap();
        assert!(matches!(
            next_job(&receiver, &cache, &mut || {}),
            Ok(Job::Idle(false))
        ));
        assert!(payload.pending(), "a waiting job goes first");
        let worker = std::thread::spawn(move || {
            matches!(next_job(&receiver, &cache, &mut || {}), Ok(Job::Stop))
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while payload.pending() {
            assert!(std::time::Instant::now() < deadline, "hydrated unasked");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        sender.send(Job::Stop).unwrap();
        assert!(worker.join().unwrap(), "then it waits for the next job");
    }
    #[test]
    fn images_pending_follows_each_stage_and_the_prefetch_drain() {
        // B0466: a host holding an entrance learns when the scene's skipped images are ready.
        struct Recorder(Scene, mpsc::Sender<bool>);
        impl SceneSource for Recorder {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(Some(self.0.clone()))
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_summary(&self) -> String {
                String::new()
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
            fn images_pending(&mut self, pending: bool) {
                let _ = self.1.send(pending);
            }
        }
        let svg = |c: &str| -> Arc<[u8]> {
            Arc::from(format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#{c}"/></svg>"##).into_bytes())
        };
        let run = |images: &[(&str, Arc<[u8]>)]| {
            let mut fixture = scene();
            for (path, bytes) in images {
                fixture.primitives.push(bead_render::Primitive::Image {
                    opacity: 0.,
                    rect: bead_render::Rect::new(0., 0., 16., 16.),
                    path: (*path).into(),
                    blur: 0.,
                    fit: bead_render::ImageFit::Fill,
                    clip_polygon: None,
                    bake_size: None,
                    radius: 0.,
                    tint: None,
                });
                fixture.asset_data.insert((*path).into(), bytes.clone());
            }
            let (pending, seen) = mpsc::channel();
            let mut source = Source::new(
                Box::new(move || Ok(Box::new(Recorder(fixture, pending)))),
                scene(),
            )
            .with_image_policy(bead_render::tree::ImagePolicy::UploadOnly);
            let (sender, receiver) = mpsc::channel();
            source.services(Box::new(move |event| {
                let _ = sender.send(event);
            }));
            source.stage(UiEvent::Reload).unwrap();
            // The worker holds its next job until the host acknowledges the stage.
            let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            source.stage(ready).unwrap();
            source.commit();
            let mut values = vec![seen.recv_timeout(Duration::from_secs(2)).unwrap()];
            values.extend(seen.recv_timeout(Duration::from_millis(500)));
            assert!(
                seen.try_recv().is_err(),
                "one call per stage and per drained batch"
            );
            if let Some(worker) = source.stop() {
                let _ = worker.join();
            }
            values
        };
        let (a, b) = (("a.svg", svg("123456")), ("b.svg", svg("654321")));
        assert_eq!(
            run(&[a.clone(), b.clone()]),
            [true, false],
            "drain reports false"
        );
        assert_eq!(
            run(&[]),
            [false],
            "a warm scene is not pending from its first stage"
        );
        let bad = ("bad.png", Arc::from(&b"not an image"[..]));
        assert_eq!(
            run(&[a, bad]),
            [true, false],
            "a failed image is not pending"
        );
    }
    #[test]
    fn motion_actions_keep_latest_same_name_and_preserve_action_barriers() {
        let mut queue = VecDeque::new();
        let motion = |name: &str, x| {
            Job::Stage(
                UiEvent::MotionAction {
                    name: name.into(),
                    argument: bead_core::Value::list(vec![serde_json::json!({
                        "phase":"move", "x":x
                    })]),
                },
                vec![1.5],
            )
        };
        let action = |phase: &str| {
            Job::Stage(
                UiEvent::Action {
                    name: "test.drag".into(),
                    argument: bead_core::Value::list(vec![serde_json::json!({
                        "phase":phase
                    })]),
                },
                vec![1.5],
            )
        };
        for x in 0..100 {
            enqueue(&mut queue, motion("test.drag", x));
        }
        enqueue(&mut queue, action("start"));
        enqueue(&mut queue, motion("test.other", 100));
        enqueue(&mut queue, motion("test.drag", 101));
        enqueue(&mut queue, action("drop"));
        enqueue(&mut queue, motion("test.drag", 102));

        assert_eq!(queue.len(), 6);
        let Some(Job::Stage(UiEvent::MotionAction { name, argument }, _)) = queue.pop_front()
        else {
            panic!("latest matching motion was not retained")
        };
        assert_eq!(name, "test.drag");
        assert_eq!(
            argument,
            bead_core::Value::list(vec![serde_json::json!({
                "phase":"move", "x":99
            })])
        );
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Action { argument, .. }, _))
                if argument == bead_core::Value::list(vec![serde_json::json!({"phase":"start"})])
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::MotionAction { name, .. }, _)) if name == "test.other"
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::MotionAction { name, argument, .. }, _))
                if name == "test.drag" && argument == bead_core::Value::list(vec![serde_json::json!({"phase":"move","x":101})])
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::Action { argument, .. }, _))
                if argument == bead_core::Value::list(vec![serde_json::json!({"phase":"drop"})])
        ));
        assert!(matches!(
            queue.pop_front(),
            Some(Job::Stage(UiEvent::MotionAction { argument, .. }, _))
                if argument == bead_core::Value::list(vec![serde_json::json!({"phase":"move","x":102})])
        ));
    }
    /// B0547: a source's saved state is read for the store, an unplug and a shell hide. A fresh
    /// worker's mirror is empty until it answers its `Restore`, so a hide or a save before that
    /// wrote nothing over the state; until a mirror read after the Restore comes back (not one
    /// of a job before it, not a count a queue merge moved on), the staged state is the saved one.
    #[test]
    fn a_restore_is_the_saved_state_until_its_worker_answers() {
        struct Saves(serde_json::Value);
        impl SceneSource for Saves {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                if let UiEvent::Restore(state) = event {
                    self.0 = serde_json::json!({ "restored": state });
                }
                Ok(Some(scene()))
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_summary(&self) -> String {
                String::new()
            }
            fn saved_state(&self) -> serde_json::Value {
                self.0.clone()
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        let factory = || Ok(Box::new(Saves(serde_json::Value::Null)) as Box<dyn SceneSource>);
        let mut source = Source::new(Box::new(factory), scene());
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let state = serde_json::json!({"tab": 2});
        // A job before it answers first: its mirror predates the Restore.
        source.stage(UiEvent::Reload).unwrap();
        source.stage(UiEvent::Restore(state.clone())).unwrap();
        while source.transactions().unwrap().1 > 0 {
            assert_eq!(source.saved_state(), state, "staged, not answered yet");
            let packet = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            source.stage(packet).unwrap();
            source.commit();
        }
        let answered = serde_json::json!({ "restored": state });
        assert_eq!(
            source.saved_state(),
            answered,
            "the worker's own, once it answered"
        );
    }
    #[test]
    fn worker_requires_gpu_ack_before_store_commit_and_supplies_prebaked_pixels() {
        let commits = Arc::new(AtomicUsize::new(0));
        let count = commits.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Mock {
                    commits: count,
                    panic: false,
                    scales: Vec::new(),
                    expected_scales: Some(vec![1.5]),
                }))
            }),
            scene(),
        );
        source.diagnostics = (true, true); // as under verbose logging (B0562)
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.scales(vec![1.5]);
        assert!(source.stage(UiEvent::Reload).unwrap().is_none());
        let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        let prepared = source.stage(ready).unwrap().unwrap();
        assert!(prepared.prepared.contains_key(&1.5_f32.to_bits()));
        assert_eq!(commits.load(Ordering::SeqCst), 0);
        assert!(!source.commit());
        let accepted = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        source.stage(accepted).unwrap();
        assert!(source.commit());
        assert_eq!(commits.load(Ordering::SeqCst), 1);
        assert_eq!(source.state_summary(), "accepted");
        assert_eq!(source.saved_state(), serde_json::json!({"page":"details"}));
        assert_eq!(source.pointer_cursor(8., 8.), "pointer");
        assert!(
            source.allows_edge_hover(8., 8.),
            "the accepted worker mirror must preserve edge-hover opt-in"
        );
    }
    #[test]
    fn worker_stop_in_initial_drain_cancels_unacknowledged_stage() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut source = Source::new(
            Box::new(move || {
                let _ = started_tx.send(());
                release_rx.recv().map_err(|error| error.to_string())?;
                Ok(Box::new(Mock {
                    commits: Arc::new(AtomicUsize::new(0)),
                    panic: false,
                    scales: Vec::new(),
                    expected_scales: None,
                }) as Box<dyn SceneSource>)
            }),
            scene(),
        );
        let (wakeup, _events) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = wakeup.send(event);
        }));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker factory should start");

        assert!(source.stage(UiEvent::Reload).unwrap().is_none());
        // Send exactly one Stop and take the sender so Source::drop only joins;
        // otherwise a second Stop could conceal the local-queue deadlock.
        let stop_sender = source.sender.take().expect("worker sender");
        assert!(stop_sender.send(Job::Stop).is_ok());

        let (dropped_tx, dropped_rx) = mpsc::channel();
        let dropper = std::thread::spawn(move || {
            drop(source);
            let _ = dropped_tx.send(());
        });
        release_tx.send(()).expect("release worker factory");
        dropped_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Stop queued behind Stage must not wait for an acknowledgement");
        // Keep the channel connected until the assertion: disconnecting it
        // would also unblock the old ack loop and mask the regression.
        drop(stop_sender);
        dropper.join().expect("source drop thread should finish");
    }
    #[test]
    fn worker_panic_becomes_fatal_event_instead_of_silent_frozen_ui() {
        let mut source = Source::new(
            Box::new(|| {
                Ok(Box::new(Mock {
                    commits: Arc::new(AtomicUsize::new(0)),
                    panic: true,
                    scales: Vec::new(),
                    expected_scales: None,
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        assert!(source.alive());
        assert!(source.stage(UiEvent::Reload).unwrap().is_none());
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(2)).unwrap(),
            UiEvent::Fatal(_)
        ));
        assert!(!source.alive(), "dead before its Fatal arrives (B0345)");
    }
    #[test]
    fn failed_factory_is_dead_before_its_failed_packet_arrives() {
        let mut source = Source::new(Box::new(|| Err("boom".into())), scene());
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let failed = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            matches!(&failed, UiEvent::Worker(packet) if packet.is_failed() && packet.error() == Some("boom"))
        );
        assert!(!source.alive());
        // The host still installs it; the queued Failed packet then tears its panel down.
        assert!(source.watch(Box::new(|_| {})).is_ok());
    }
    struct Warm {
        stages: Arc<AtomicUsize>,
        fail: Arc<std::sync::atomic::AtomicBool>,
        scene: Scene,
    }
    impl SceneSource for Warm {
        fn warm_retained_bytes(&self) -> Option<usize> {
            Some(16 * 1024)
        }
        fn resume(&mut self) -> Result<Option<Scene>, Box<dyn Error>> {
            if self.fail.load(Ordering::SeqCst) {
                return Err("stale source".into());
            }
            Ok(Some(self.scene.clone()))
        }
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            self.stages.fetch_add(1, Ordering::SeqCst);
            // B0416: a palette tints the shadow, so its raster tells which palette baked it.
            if let UiEvent::WallpaperPalette(palette) = &event {
                for primitive in &mut self.scene.primitives {
                    if let bead_render::Primitive::Shadow { alpha, .. } = primitive {
                        *alpha = f32::from(palette["primary"][0]) / 255.;
                    }
                }
            }
            Ok(Some(self.scene.clone()))
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    fn warm_worker(
        factories: Arc<AtomicUsize>,
        stages: Arc<AtomicUsize>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    ) -> (Box<dyn SceneSource>, mpsc::Receiver<UiEvent>) {
        warm_worker_showing(scene(), factories, stages, fail)
    }
    fn warm_worker_showing(
        shown: Scene,
        factories: Arc<AtomicUsize>,
        stages: Arc<AtomicUsize>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    ) -> (Box<dyn SceneSource>, mpsc::Receiver<UiEvent>) {
        let mut source: Box<dyn SceneSource> = Box::new(Source::new(
            Box::new(move || {
                factories.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Warm {
                    stages,
                    fail,
                    scene: shown,
                }))
            }),
            scene(),
        ));
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.stage(UiEvent::Reload).unwrap();
        settle(source.as_mut(), &receiver);
        (source, receiver)
    }
    fn settle(source: &mut dyn SceneSource, receiver: &mpsc::Receiver<UiEvent>) {
        let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(&ready, UiEvent::Worker(packet) if matches!(packet.phase, Phase::Ready)));
        assert!(source.stage(ready).unwrap().is_some());
        assert!(!source.dormant_ready(), "Ready is not committed");
        assert!(!source.commit());
        let accepted = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(&accepted, UiEvent::Worker(packet) if packet.is_accepted()));
        source.stage(accepted).unwrap();
        assert!(source.commit());
        assert!(source.dormant_ready());
    }
    #[test]
    fn six_dormant_cycles_reuse_one_factory_and_resume_through_ack() {
        let factories = Arc::new(AtomicUsize::new(0));
        let stages = Arc::new(AtomicUsize::new(0));
        let (mut source, receiver) =
            warm_worker(factories.clone(), stages.clone(), Default::default());
        let charge = source.warm_retained_bytes().unwrap();
        assert!(
            charge >= STACK_BYTES,
            "charge includes the reserved stack, not an RSS claim"
        );
        let mut cache = crate::warm::Cache::default();
        for _ in 0..6 {
            cache.park(false, "view".into(), 7, source, charge + 1024);
            let entry = cache.take(false, "view").expect("admitted settled worker");
            assert_eq!(entry.epoch, 7);
            source = entry.source;
            assert!(
                source.resume().unwrap().is_none(),
                "cached pixels wait for Accepted"
            );
            assert!(!source.dormant_ready(), "queued resume cannot park");
            settle(source.as_mut(), &receiver);
        }
        assert_eq!(factories.load(Ordering::SeqCst), 1);
        assert_eq!(
            stages.load(Ordering::SeqCst),
            1,
            "resume does not replay initial stage"
        );
        println!("warm_cycles=6 factories=1 initial_stages=1 admission_charge_bytes={charge}");
    }
    #[test]
    fn dormant_admission_rejects_queued_transactions_and_over_budget_sources() {
        let (mut source, receiver) =
            warm_worker(Default::default(), Default::default(), Default::default());
        assert!(source.dormant_ready());
        source.stage(UiEvent::Relayout).unwrap();
        assert!(
            !source.dormant_ready(),
            "counter covers the gap before Ready arrives"
        );
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "pending".into(), 1, source, usize::MAX);
        assert!(cache.take(false, "pending").is_none());
        drop(receiver);
        let (source, _receiver) =
            warm_worker(Default::default(), Default::default(), Default::default());
        let charge = source.warm_retained_bytes().unwrap();
        cache.park(false, "large".into(), 2, source, charge - 1);
        assert!(cache.take(false, "large").is_none());
    }
    #[test]
    fn dormant_budget_evicts_oldest_and_wakeups_match_slot_and_original_epoch() {
        let mut cache = crate::warm::Cache::default();
        for epoch in [1, 2] {
            let (source, _receiver) =
                warm_worker(Default::default(), Default::default(), Default::default());
            let budget = source.warm_retained_bytes().unwrap() + 1024;
            cache.park(false, epoch.to_string(), epoch, source, budget);
        }
        assert!(
            cache.take(false, "1").is_none(),
            "oldest source evicted before admission"
        );
        assert!(
            !cache.invalidate(true, 2),
            "overlay epochs cannot evict panels"
        );
        assert!(
            !cache.invalidate(false, 1),
            "stale epochs cannot evict a replacement"
        );
        assert!(
            cache.invalidate(false, 2),
            "any dormant source wakeup retires the worker"
        );
        assert!(cache.take(false, "2").is_none());
    }
    #[test]
    fn rejected_resume_returns_no_cached_pixels_and_cannot_be_reparked() {
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (mut source, receiver) =
            warm_worker(Default::default(), Default::default(), fail.clone());
        fail.store(true, Ordering::SeqCst);
        assert!(source.resume().unwrap().is_none());
        let failed = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            matches!(&failed, UiEvent::Worker(packet) if packet.resume_failed() && packet.scene.is_none())
        );
        assert!(source.stage(failed).is_err());
        assert!(source.alive(), "a rejected resume keeps its worker");
        assert!(!source.dormant_ready());
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "failed".into(), 3, source, usize::MAX);
        assert!(cache.take(false, "failed").is_none());
    }
    #[test]
    fn coalesced_pointer_jobs_release_pending_credit_before_parking() {
        let stages = Arc::new(AtomicUsize::new(0));
        let (mut source, receiver) =
            warm_worker(Default::default(), stages.clone(), Default::default());
        source.stage(UiEvent::Relayout).unwrap();
        let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        source.stage(ready).unwrap();
        // Hold Ack until all samples are queued, so the actor combines them while
        // waiting for this first transaction's GPU acceptance.
        for x in 0..100 {
            source.stage(UiEvent::Hover { x: x as f32, y: 1. }).unwrap();
        }
        assert!(!source.dormant_ready());
        assert!(!source.commit());
        let accepted = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        source.stage(accepted).unwrap();
        assert!(source.commit());
        settle(source.as_mut(), &receiver);
        assert_eq!(
            stages.load(Ordering::SeqCst),
            3,
            "initial + relayout + one combined hover"
        );
        let budget = source.warm_retained_bytes().unwrap() + 1024;
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "coalesced".into(), 8, source, budget);
        assert!(cache.take(false, "coalesced").is_some());
    }
    #[test]
    fn six_alternating_named_cycles_keep_two_factories_with_one_dormant_slot() {
        for overlay in [false, true] {
            let factories = Arc::new(AtomicUsize::new(0));
            let stages = Arc::new(AtomicUsize::new(0));
            let (mut active, a_events) =
                warm_worker(factories.clone(), stages.clone(), Default::default());
            let (mut other, b_events) =
                warm_worker(factories.clone(), stages.clone(), Default::default());
            let budget = active
                .warm_retained_bytes()
                .unwrap()
                .max(other.warm_retained_bytes().unwrap())
                + 1024;
            other.stage(UiEvent::PanelVisibility(false)).unwrap();
            settle(other.as_mut(), &b_events);
            let mut cache = crate::warm::Cache::default();
            cache.park(overlay, "B".into(), 2, other, budget);
            let (mut active_name, mut active_epoch) = ("A", 1);
            for requested in ["B", "A"].into_iter().cycle().take(12) {
                active.stage(UiEvent::PanelVisibility(false)).unwrap();
                settle(
                    active.as_mut(),
                    if active_name == "A" {
                        &a_events
                    } else {
                        &b_events
                    },
                );
                // Match both slot lifecycles: reserve requested source FIRST,
                // then retire the current source into the one-entry budget.
                let next = cache
                    .take(overlay, requested)
                    .expect("alternating target stays warm");
                cache.park(overlay, active_name.into(), active_epoch, active, budget);
                active = next.source;
                active_name = requested;
                active_epoch = next.epoch;
                active.stage(UiEvent::PanelVisibility(true)).unwrap();
                settle(
                    active.as_mut(),
                    if requested == "A" {
                        &a_events
                    } else {
                        &b_events
                    },
                );
                assert!(active.resume().unwrap().is_none());
                settle(
                    active.as_mut(),
                    if requested == "A" {
                        &a_events
                    } else {
                        &b_events
                    },
                );
            }
            assert_eq!(
                factories.load(Ordering::SeqCst),
                2,
                "one initial factory per named view"
            );
            assert_eq!(
                stages.load(Ordering::SeqCst),
                27,
                "two initial stages, one initial close, and close/open for twelve swaps"
            );
            assert!(
                cache.take(overlay, "B").is_some(),
                "inactive B still occupies the single budget slot"
            );
        }
    }
    #[test]
    fn a_worker_parks_once_its_resource_jobs_finish_and_a_later_mirror_reads_them() {
        let mut fixture = scene();
        fixture.primitives[0] = bead_render::Primitive::Image {
            opacity: 1.,
            rect: bead_render::Rect::new(0., 0., 16., 16.),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        // The CPU presenter's request and a GL frame's image payload, as hosts send them.
        let mut renderer = bead_render::renderer(bead_render::RendererKind::Cpu).unwrap();
        let error = renderer.prepare_on_ui(&fixture, 1.).unwrap_err();
        let request = error
            .downcast_ref::<bead_render::tree::CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        let mut cache = bead_render::tree::TreeCache::default()
            .with_image_policy(bead_render::tree::ImagePolicy::DeferredUpload);
        cache.prepare(&fixture, 1.).unwrap();
        let payload = cache.frame.as_ref().unwrap().items[0]
            .image
            .clone()
            .unwrap();
        let (mut source, events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        source.prepare_images(vec![payload]).unwrap();
        assert!(!source.dormant_ready(), "an image job in flight");
        source.prepare_cpu(request).unwrap();
        assert!(!source.dormant_ready(), "a CPU job in flight");
        for _ in 0..2 {
            let prepared = events.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(matches!(prepared, UiEvent::ResourcesPrepared(Ok(()))));
            assert!(source.stage(prepared).unwrap().is_none());
        }
        assert!(
            !source.dormant_ready(),
            "finished, but the last mirror predates their bytes"
        );
        source.stage(UiEvent::Relayout).unwrap();
        settle(source.as_mut(), &events);
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "hydrated".into(), 9, source, usize::MAX);
        assert!(cache.take(false, "hydrated").is_some());
    }
    #[test]
    fn a_settled_close_parks_only_within_a_warm_budget() {
        let (mut source, events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        source.stage(UiEvent::PanelVisibility(false)).unwrap();
        assert!(
            crate::warm::charge(source.as_ref(), 1, usize::MAX).is_none(),
            "not while its close is in flight"
        );
        settle(source.as_mut(), &events);
        // Budget 0: no park, so the 120 s keep-alive releases it as before (panel parks_early).
        assert!(crate::warm::charge(source.as_ref(), 1, 0).is_none());
        let budget = crate::warm::charge(source.as_ref(), 1, usize::MAX).unwrap();
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "A".into(), 1, source, budget);
        assert_eq!(cache.stats(), (1, budget));
    }
    #[test]
    fn a_view_switched_away_mid_close_parks_after_its_close_ack_and_resumes_without_a_build() {
        let factories = Arc::new(AtomicUsize::new(0));
        let mut shown = scene();
        // A raster item: what a resume must not build again.
        shown.primitives.push(bead_render::Primitive::Shadow {
            rect: bead_render::Rect::new(2., 2., 12., 12.),
            radius: 4.,
            blur: 2.,
            spread: 0.,
            dy: 0.,
            alpha: 1.,
        });
        let (mut source, events) = warm_worker_showing(
            shown,
            factories.clone(),
            Default::default(),
            Default::default(),
        );
        let raster = |event: &UiEvent| {
            let UiEvent::Worker(packet) = event else {
                panic!("worker packet expected")
            };
            packet.scene.as_ref().unwrap().prepared[&1_f32.to_bits()]
                .items
                .iter()
                .find_map(|item| item.raster.clone())
                .unwrap()
        };
        // Close A and select B at once: the close transaction is still unacknowledged.
        source.stage(UiEvent::PanelVisibility(false)).unwrap();
        assert!(!source.dormant_ready());
        let mut cache = crate::warm::Cache::default();
        cache.park_closing(false, "A".into(), 1, source, usize::MAX);
        let ready = events.recv_timeout(Duration::from_secs(2)).unwrap();
        let closed = raster(&ready);
        assert!(cache.handle_event(false, 1, &ready));
        assert_eq!(
            cache.stats().0,
            0,
            "not parked before its close is accepted"
        );
        let accepted = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(&accepted, UiEvent::Worker(packet) if packet.is_accepted()));
        assert!(cache.handle_event(false, 1, &accepted));
        assert_eq!(cache.stats().0, 1, "parked once its close is acknowledged");
        let mut source = cache.take(false, "A").expect("parked A").source;
        assert!(source.resume().unwrap().is_none());
        let resumed = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            Arc::ptr_eq(&raster(&resumed), &closed),
            "the resume builds nothing for unchanged content"
        );
        assert!(source.stage(resumed).unwrap().is_some());
        assert!(!source.commit());
        let accepted = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(&accepted, UiEvent::Worker(packet) if packet.resumed()));
        source.stage(accepted).unwrap();
        assert!(source.commit());
        assert_eq!(factories.load(Ordering::SeqCst), 1, "no factory call");
    }
    #[test]
    fn a_prepared_panel_hears_one_close_before_it_parks_and_a_closed_one_none() {
        let stages = Arc::new(AtomicUsize::new(0));
        let (source, events) = warm_worker(Default::default(), stages.clone(), Default::default());
        assert_eq!(
            stages.load(Ordering::SeqCst),
            1,
            "prepared: its Reload only"
        );
        let mut cache = crate::warm::Cache::default();
        assert!(cache.park_closed(false, "A".into(), 1, source, usize::MAX, false));
        assert_eq!(
            cache.stats().0,
            0,
            "not parked before its close is accepted"
        );
        for _ in 0..2 {
            let packet = events.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(cache.handle_event(false, 1, &packet));
        }
        assert_eq!(cache.stats().0, 1, "parked once its close is acknowledged");
        assert_eq!(stages.load(Ordering::SeqCst), 2, "exactly one close staged");
        // A real close was staged already: the release parks it at once, adding none.
        let mut source = cache.take(false, "A").expect("parked A").source;
        assert!(source.resume().unwrap().is_none());
        settle(source.as_mut(), &events);
        source.stage(UiEvent::PanelVisibility(false)).unwrap();
        settle(source.as_mut(), &events);
        assert!(!cache.park_closed(false, "A".into(), 2, source, usize::MAX, true));
        assert_eq!(cache.stats().0, 1);
        assert_eq!(stages.load(Ordering::SeqCst), 3, "no second close");
    }
    #[test]
    fn a_closing_source_waits_through_its_own_close_request_and_any_other_request_retires_it() {
        // B0414: a view hearing its close may ask to be closed (CompanionVisibility(false)).
        let (source, events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        let mut cache = crate::warm::Cache::default();
        assert!(cache.park_closed(false, "A".into(), 1, source, usize::MAX, false));
        assert!(cache.handle_event(false, 1, &UiEvent::CompanionVisibility(false)));
        for _ in 0..2 {
            let packet = events.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(cache.handle_event(false, 1, &packet));
        }
        assert_eq!(cache.stats().0, 1, "parked once its close is acknowledged");
        let (other, _other_events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        assert!(cache.park_closed(false, "B".into(), 2, other, usize::MAX, false));
        assert!(cache.handle_event(false, 2, &UiEvent::CompanionVisibility(true)));
        assert!(
            !cache.handle_event(false, 2, &UiEvent::Model(Default::default())),
            "any other request still retires it"
        );
        assert_eq!(cache.stats().0, 1);
    }
    #[test]
    fn a_parked_view_keeps_its_open_extent_through_both_park_paths_and_never_another_views() {
        let (source, events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        let mut cache = crate::warm::Cache::default();
        // B0412: a prepared panel waits in the closing slot first; its extent moves with it.
        assert!(cache.park_closed(false, "A".into(), 1, source, usize::MAX, false));
        cache.set_extent(false, 1, Some((544, 1084)));
        for _ in 0..2 {
            let packet = events.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(cache.handle_event(false, 1, &packet));
        }
        assert_eq!(cache.stats().0, 1, "parked once its close is acknowledged");
        let (other, _other_events) =
            warm_worker(Default::default(), Default::default(), Default::default());
        cache.park(false, "B".into(), 2, other, usize::MAX);
        cache.set_extent(true, 1, Some((9, 9)));
        let b = cache.take(false, "B").expect("parked B");
        assert_eq!(b.extent, None, "B never takes A's extent");
        let entry = cache.take(false, "A").expect("parked A");
        assert_eq!(
            entry.extent,
            Some((544, 1084)),
            "no overlay epoch retags a panel"
        );
        // A closed source parks at once and carries its newer extent.
        let mut source = entry.source;
        assert!(source.resume().unwrap().is_none());
        settle(source.as_mut(), &events);
        source.stage(UiEvent::PanelVisibility(false)).unwrap();
        settle(source.as_mut(), &events);
        assert!(!cache.park_closed(false, "A".into(), 1, source, usize::MAX, true));
        cache.set_extent(false, 1, Some((1164, 654)));
        let entry = cache.take(false, "A").expect("parked A again");
        assert_eq!(entry.extent, Some((1164, 654)));
    }
    #[test]
    fn a_closing_source_retires_on_a_payload_its_timeout_or_its_own_request() {
        for retire in 0..3 {
            let (mut source, events) =
                warm_worker(Default::default(), Default::default(), Default::default());
            source.stage(UiEvent::PanelVisibility(false)).unwrap();
            let mut cache = crate::warm::Cache::default();
            cache.park_closing(false, "A".into(), 2, source, usize::MAX);
            assert!(cache.handle_event(false, 2, &UiEvent::Model(Default::default())));
            match retire {
                0 => assert!(cache.handle_event(
                    false,
                    2,
                    &UiEvent::Model(BTreeMap::from([(
                        "changed".into(),
                        bead_core::Value::Bool(true)
                    )]))
                )),
                1 => cache.drop_closing(false, 2),
                _ => assert!(cache.take(false, "A").is_none(), "the request goes cold"),
            }
            // Its Ready may be queued already; then the worker ends without an Ack.
            let ended = loop {
                match events.recv_timeout(Duration::from_secs(2)) {
                    Ok(UiEvent::Worker(packet)) if matches!(packet.phase, Phase::Ready) => {}
                    other => break other.err(),
                }
            };
            assert_eq!(ended, Some(mpsc::RecvTimeoutError::Disconnected));
            assert_eq!(cache.stats().0, 0);
        }
    }
    #[test]
    fn six_mid_close_switches_keep_two_factories_and_one_parked_view_without_growth() {
        let factories = Arc::new(AtomicUsize::new(0));
        let (mut active, a_events) =
            warm_worker(factories.clone(), Default::default(), Default::default());
        let (other, b_events) =
            warm_worker(factories.clone(), Default::default(), Default::default());
        let budget = active
            .warm_retained_bytes()
            .unwrap()
            .max(other.warm_retained_bytes().unwrap())
            + 1024;
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "B".into(), 2, other, budget);
        let (mut name, mut epoch, mut parked) = ("A", 1, Vec::new());
        for requested in ["B", "A"].into_iter().cycle().take(12) {
            active.stage(UiEvent::PanelVisibility(false)).unwrap();
            // As select_panel: the target leaves the cache first, then the closing view retires.
            let next = cache
                .take(false, requested)
                .expect("the other view stayed parked");
            cache.park_closing(false, name.into(), epoch, active, budget);
            let closing = if name == "A" { &a_events } else { &b_events };
            for _ in 0..2 {
                let packet = closing.recv_timeout(Duration::from_secs(2)).unwrap();
                assert!(cache.handle_event(false, epoch, &packet));
            }
            parked.push(cache.stats());
            (active, name, epoch) = (next.source, requested, next.epoch);
            assert!(active.resume().unwrap().is_none());
            settle(
                active.as_mut(),
                if name == "A" { &a_events } else { &b_events },
            );
        }
        assert_eq!(factories.load(Ordering::SeqCst), 2);
        assert!(
            parked
                .iter()
                .all(|&(count, bytes)| count == 1 && bytes <= budget)
        );
        assert_eq!(parked[2..4], parked[10..12], "no growth across the cycles");
    }
    #[test]
    fn requested_stack_changes_admission_charge_without_overriding_rust_policy() {
        assert_eq!(stack_charge(None), STACK_BYTES);
        assert_eq!(stack_charge(Some("invalid")), STACK_BYTES);
        assert_eq!(stack_charge(Some("1048576")), STACK_BYTES);
        assert_eq!(stack_charge(Some("8388608")), 8 * bead_core::cache::MIB);
    }
    #[test]
    fn dormant_empty_model_hints_wait_for_resume_but_payloads_and_reload_evict() {
        for overlay in [false, true] {
            let factories = Arc::new(AtomicUsize::new(0));
            let stages = Arc::new(AtomicUsize::new(0));
            let (source, events) =
                warm_worker(factories.clone(), stages.clone(), Default::default());
            let budget = source.warm_retained_bytes().unwrap() + 1024;
            let mut cache = crate::warm::Cache::default();
            cache.park(overlay, "hinted".into(), 4, source, budget);
            assert!(!cache.handle_event(overlay, 3, &UiEvent::Model(Default::default())));
            for _ in 0..100 {
                assert!(cache.handle_event(overlay, 4, &UiEvent::Model(Default::default())));
            }
            let mut source = cache
                .take(overlay, "hinted")
                .expect("empty hints retain source")
                .source;
            assert!(source.resume().unwrap().is_none());
            settle(source.as_mut(), &events);
            assert_eq!(factories.load(Ordering::SeqCst), 1);
            assert_eq!(
                stages.load(Ordering::SeqCst),
                1,
                "no hidden model evaluations"
            );
            cache.park(overlay, "hinted".into(), 4, source, budget);
            let payload = UiEvent::Model(std::collections::BTreeMap::from([(
                "changed".into(),
                bead_core::Value::Bool(true),
            )]));
            assert!(cache.handle_event(overlay, 4, &payload));
            assert!(
                cache.take(overlay, "hinted").is_none(),
                "payload requires cold refresh"
            );
            assert!(
                matches!(
                    events.recv_timeout(Duration::from_secs(2)),
                    Err(mpsc::RecvTimeoutError::Disconnected)
                ),
                "eviction sends Stop and ends the actual worker"
            );
            let (source, _events) =
                warm_worker(Default::default(), Default::default(), Default::default());
            let budget = source.warm_retained_bytes().unwrap() + 1024;
            cache.park(overlay, "reload".into(), 5, source, budget);
            assert!(cache.handle_event(overlay, 5, &UiEvent::Reload));
            assert!(
                cache.take(overlay, "reload").is_none(),
                "explicit reload keeps force-refresh semantics"
            );
        }
    }

    #[test]
    fn repeated_reload_failures_are_reported_once_until_a_clean_frame() {
        let mut source = Source::new(Box::new(|| Err("unused".into())), scene());
        let packet = |phase, error: Option<&str>| Packet {
            resume: false,
            animation_frame: false,
            phase,
            token: 1,
            scene: None,
            mirror: None,
            error: error.map(Into::into),
            reload: true,
            wallpaper_palette: None,
        };
        let broken = Some("main.luau:2:1: syntax error");
        assert!(source.report(&packet(Phase::Ready, broken)));
        assert!(!source.report(&packet(Phase::Accepted, broken)));
        assert!(!source.report(&packet(Phase::Ready, broken)));
        assert!(source.report(&packet(Phase::Ready, Some("main.luau:3:1: other"))));
        assert!(!source.report(&packet(Phase::Ready, None)));
        assert!(!source.report(&packet(Phase::Accepted, None)));
        assert!(source.report(&packet(Phase::Ready, broken)));
        assert!(!source.report(&packet(Phase::Failed, Some("bake failed"))));
    }

    fn palette(red: u8) -> BTreeMap<String, [u8; 4]> {
        BTreeMap::from([("surface".into(), [red, 0, 0, 255])])
    }
    fn command(name: &str) -> UiEvent {
        UiEvent::Command {
            command: name.into(),
            shift: false,
        }
    }
    #[test]
    fn queue_keeps_the_newest_palette_and_one_repeat_and_releases_their_credit() {
        let (pending, mut absorbed) = (AtomicUsize::new(0), Absorbed::default());
        let mut queue = VecDeque::new();
        for job in [
            Job::Stage(UiEvent::WallpaperPalette(palette(1)), vec![1.]),
            Job::Stage(command("tab"), vec![1.]),
            Job::Stage(UiEvent::WallpaperPalette(palette(2)), vec![1.]),
            Job::Repeat(command("left"), vec![1.]),
            Job::Repeat(command("left"), vec![1.]),
            Job::Stage(command("left"), vec![1.]),
            Job::Repeat(command("left"), vec![1.]),
        ] {
            pending.fetch_add(1, Ordering::AcqRel);
            enqueue_pending(&mut queue, job, &pending, &mut absorbed);
        }
        assert!(matches!(
            queue.make_contiguous(),
            [
                Job::Stage(UiEvent::Command { .. }, _),
                Job::Stage(UiEvent::WallpaperPalette(newest), _),
                Job::Repeat(..),
                Job::Stage(UiEvent::Command { .. }, _),
            ] if *newest == palette(2)
        ));
        assert_eq!(pending.load(Ordering::Acquire), queue.len());
        assert_eq!(absorbed.palettes, [palette(1)]);
        assert_eq!((absorbed.replaced, absorbed.repeats), (1, 2));
    }
    /// Logs each staged event and stages `scene`; the first stage (or `presented`) waits for
    /// the gate, so later jobs queue.
    struct Gated {
        log: Arc<std::sync::Mutex<Vec<String>>>,
        gate: Option<mpsc::Receiver<()>>,
        scene: Scene,
    }
    impl SceneSource for Gated {
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            if let Some(gate) = self.gate.take() {
                let _ = gate.recv();
            }
            self.log.lock().unwrap().push(match event {
                UiEvent::WallpaperPalette(values) => format!("palette {}", values["surface"][0]),
                UiEvent::Command { command, .. } => command,
                event => event_kind(&event),
            });
            Ok(Some(self.scene.clone()))
        }
        fn presented(&mut self, _: u64) {
            if let Some(gate) = self.gate.take() {
                let _ = gate.recv();
            }
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    #[test]
    fn stalled_worker_settles_replaced_palettes_with_the_newest_and_runs_one_repeat() {
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (open, gate) = mpsc::channel();
        let staged = log.clone();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Gated {
                    log: staged,
                    gate: Some(gate),
                    scene: scene(),
                }))
            }),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.stage(UiEvent::Reload).unwrap();
        // The view stalls: a fenced palette, a press, a tween step and a held key queue up.
        source.stage(UiEvent::WallpaperPalette(palette(1))).unwrap();
        source.stage(command("tab")).unwrap();
        source.stage(UiEvent::WallpaperPalette(palette(2))).unwrap();
        for _ in 0..5 {
            source.stage_repeat(command("left")).unwrap();
        }
        source.stage(command("right")).unwrap();
        source.stage_repeat(command("left")).unwrap();
        open.send(()).unwrap();
        let mut settled = Vec::new();
        while log.lock().unwrap().len() < 5 || source.pending.load(Ordering::Acquire) > 0 {
            let Ok(UiEvent::Worker(packet)) = receiver.recv_timeout(Duration::from_secs(2)) else {
                panic!("worker packet");
            };
            if packet.is_accepted() && !packet.wallpaper_palettes().is_empty() {
                // The ack comes after the newest palette staged, never at the replaced one.
                assert!(log.lock().unwrap().contains(&"palette 2".into()));
                settled.push(packet.wallpaper_palettes().to_vec());
                assert_eq!(packet.wallpaper_palette(), Some(&palette(2)));
            }
            source.stage(UiEvent::Worker(packet)).unwrap();
            source.commit();
        }
        assert_eq!(settled, [[palette(1), palette(2)]], "both settle, once");
        // One repeat ran after the stall; the press behind it still did.
        assert_eq!(
            *log.lock().unwrap(),
            ["Reload", "tab", "palette 2", "left", "right"]
        );
    }

    fn image_scene(size: f32) -> Scene {
        let mut fixture = scene();
        fixture.primitives[0] = bead_render::Primitive::Image {
            opacity: 1.,
            rect: bead_render::Rect::new(0., 0., size, size),
            path: "proof.svg".into(),
            blur: 0.,
            fit: bead_render::ImageFit::Fill,
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
        };
        fixture.asset_data.insert("proof.svg".into(), Arc::from(&br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#123456"/></svg>"##[..]));
        fixture
    }
    /// B0337: an UploadOnly worker holds in `presented` while a stage, a CPU preparation and
    /// (when `restore_queued`) a policy restore queue behind it, in that order; returns once
    /// the host holds the stage's Ready.
    fn ready_with_a_queued_preparation(
        view: Scene,
        restore_queued: bool,
    ) -> (Source, mpsc::Receiver<UiEvent>) {
        let (open, gate) = mpsc::channel();
        let mut source = Source::new(
            Box::new(move || {
                Ok(Box::new(Gated {
                    log: Default::default(),
                    gate: Some(gate),
                    scene: view,
                }))
            }),
            scene(),
        )
        .with_image_policy(bead_render::tree::ImagePolicy::UploadOnly);
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.presented(1);
        source.stage(UiEvent::Reload).unwrap();
        let request = bead_render::renderer(bead_render::RendererKind::Cpu)
            .unwrap()
            .prepare_on_ui(&image_scene(16.), 1.)
            .unwrap_err()
            .downcast_ref::<bead_render::tree::CpuResourcesPending>()
            .unwrap()
            .request
            .clone();
        source.prepare_cpu(request).unwrap();
        if restore_queued {
            source.restore_image_policy();
        }
        open.send(()).unwrap();
        let ready = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(&ready, UiEvent::Worker(packet) if matches!(packet.phase, Phase::Ready)));
        assert!(source.stage(ready).unwrap().is_some());
        (source, receiver)
    }
    fn motion(open: bool) -> bead_render::Motion {
        bead_render::Motion {
            id: "panel".into(),
            open,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: false,
            progress: 0.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        }
    }
    struct ClosedPanel(Arc<AtomicUsize>, Arc<std::sync::atomic::AtomicBool>);
    impl SceneSource for ClosedPanel {
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let mut view = scene();
            view.motion = Some(motion(self.1.load(Ordering::SeqCst)));
            Ok(Some(view))
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    #[test]
    fn a_palette_stage_without_a_scene_still_settles_the_palette_fence() {
        // B0410: Session::set_runtime_palette returns no scene for the accepted palette; the
        // Settled packet still carries it, so the host's palette fence settles.
        struct Unchanged;
        impl SceneSource for Unchanged {
            fn watch(
                &mut self,
                _: Box<dyn Fn(Result<(), String>) + Send>,
            ) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn stage(&mut self, _: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
                Ok(None)
            }
            fn validate(&self) -> Result<(), Box<dyn Error>> {
                Ok(())
            }
            fn state_summary(&self) -> String {
                String::new()
            }
            fn commit(&mut self) -> bool {
                true
            }
            fn error_scene(&mut self, _: String) -> Scene {
                scene()
            }
        }
        let mut source = Source::new(Box::new(|| Ok(Box::new(Unchanged))), scene());
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let palette = std::collections::BTreeMap::from([("surface".to_string(), [1, 2, 3, 4])]);
        source
            .stage(UiEvent::WallpaperPalette(palette.clone()))
            .unwrap();
        let packet = loop {
            if let UiEvent::Worker(packet) = receiver.recv_timeout(Duration::from_secs(2)).unwrap()
            {
                break packet;
            }
        };
        assert!(matches!(packet.phase, Phase::Settled) && packet.scene.is_none());
        assert_eq!(packet.wallpaper_palette(), Some(&palette));
    }
    #[test]
    fn a_closed_panel_settles_data_and_palette_but_bakes_animation_frames() {
        let stages = Arc::new(AtomicUsize::new(0));
        let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (counter, flag) = (stages.clone(), open.clone());
        let mut source = Source::new(
            Box::new(move || Ok(Box::new(ClosedPanel(counter, flag)))),
            scene(),
        );
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        let model = || UiEvent::Model([("tick".to_string(), bead_core::Value::Bool(true))].into());
        let events: [fn() -> UiEvent; 3] = [
            || UiEvent::Model([("tick".to_string(), bead_core::Value::Bool(true))].into()),
            || UiEvent::Model(Default::default()),
            || UiEvent::WallpaperPalette([("surface".to_string(), [1, 2, 3, 4])].into()),
        ];
        let next = || match receiver.recv_timeout(Duration::from_secs(2)).unwrap() {
            UiEvent::Worker(packet) => packet,
            _ => panic!("a worker packet"),
        };
        // Never told idle: the staged scene alone says closed.
        for n in [0, 2] {
            source.stage(events[n]()).unwrap();
            let packet = next();
            assert!(matches!(packet.phase, Phase::Settled) && packet.scene.is_none());
            assert_eq!(
                packet.wallpaper_palette().is_some(),
                n == 2,
                "palette rides the Settled packet"
            );
        }
        assert_eq!(stages.load(Ordering::SeqCst), 2, "the source still ran");
        // An empty-Model frame drives a closing animation: it bakes although the scene is closed.
        source.stage(events[1]()).unwrap();
        let packet = next();
        assert!(matches!(packet.phase, Phase::Ready));
        source.stage(UiEvent::Worker(packet)).unwrap();
        source.commit();
        let accepted = next();
        source.stage(UiEvent::Worker(accepted)).unwrap();
        assert!(source.commit());
        // Open: every stage bakes and hands the host its candidate.
        open.store(true, Ordering::SeqCst);
        for event in events {
            source.stage(event()).unwrap();
            let packet = next();
            assert!(matches!(packet.phase, Phase::Ready));
            assert!(!packet.scene.as_ref().unwrap().prepared.is_empty());
            assert!(source.stage(UiEvent::Worker(packet)).unwrap().is_some());
            source.commit();
            let accepted = next();
            assert!(accepted.is_accepted());
            source.stage(UiEvent::Worker(accepted)).unwrap();
            assert!(source.commit());
        }
        // B0363: the data update that closes an open panel bakes, so the host runs the close.
        open.store(false, Ordering::SeqCst);
        source.stage(model()).unwrap();
        let packet = next();
        assert!(matches!(packet.phase, Phase::Ready));
        source.stage(UiEvent::Worker(packet)).unwrap();
        source.commit();
        let accepted = next();
        source.stage(UiEvent::Worker(accepted)).unwrap();
        assert!(source.commit());
        // Once the host holds the closed scene it says idle, and later updates settle.
        source.set_idle(true);
        source.stage(model()).unwrap();
        assert!(matches!(next().phase, Phase::Settled));
        // Reopen after closed settles: the first scene is baked.
        open.store(true, Ordering::SeqCst);
        source.stage(UiEvent::Relayout).unwrap();
        assert!(matches!(next().phase, Phase::Ready));
    }
    #[test]
    fn a_preparation_queued_behind_a_stage_runs_before_that_stage_waits_for_its_ack() {
        let (_source, receiver) = ready_with_a_queued_preparation(scene(), false);
        // A host whose upload waits for this preparation would never send the Ack.
        assert!(matches!(
            receiver.recv_timeout(Duration::from_secs(2)),
            Ok(UiEvent::ResourcesPrepared(Ok(())))
        ));
    }
    #[test]
    fn a_policy_restore_after_a_queued_cpu_preparation_leaves_the_worker_upload_only() {
        for restore_queued in [true, false] {
            let (mut source, receiver) =
                ready_with_a_queued_preparation(image_scene(12.), restore_queued);
            if !restore_queued {
                // Sent after the PrepareCpu, it arrives while the worker waits for the Ack.
                source.restore_image_policy();
            }
            assert!(!source.commit(), "acknowledges the Ready");
            let (mut prepared, mut accepted) = (false, false);
            while !(prepared && accepted) {
                match receiver.recv_timeout(Duration::from_secs(2)).unwrap() {
                    UiEvent::ResourcesPrepared(result) => prepared = result.is_ok(),
                    UiEvent::Worker(packet) if packet.is_accepted() => {
                        source.stage(UiEvent::Worker(packet)).unwrap();
                        accepted = source.commit();
                    }
                    _ => {}
                }
            }
            source.stage(command("left")).unwrap();
            let Ok(UiEvent::Worker(ready)) = receiver.recv_timeout(Duration::from_secs(2)) else {
                panic!("the next stage's Ready");
            };
            let frame = &ready.scene.as_ref().unwrap().prepared[&1f32.to_bits()];
            assert!(
                frame.items[0].image.is_some() && frame.items[0].raster.is_none(),
                "the Dense adoption ran first, the restore last (restore_queued={restore_queued})"
            );
        }
    }
    /// B0416: a palette whose primary red becomes `Warm`'s shadow alpha.
    fn tint(red: u8) -> BTreeMap<String, [u8; 4]> {
        BTreeMap::from([("primary".to_string(), [red, 0, 0, 255])])
    }
    fn packet(events: &mpsc::Receiver<UiEvent>) -> Arc<Packet> {
        match events.recv_timeout(Duration::from_secs(2)) {
            Ok(UiEvent::Worker(packet)) => packet,
            other => panic!("a worker packet expected, got {other:?}"),
        }
    }
    /// A baked packet's shadow raster and the alpha its palette gave it.
    fn shadow(packet: &Packet) -> (Arc<bead_render::tree::Raster>, f32) {
        let scene = packet.scene.as_ref().expect("a baked scene");
        let alpha = scene
            .primitives
            .iter()
            .find_map(|primitive| match primitive {
                bead_render::Primitive::Shadow { alpha, .. } => Some(*alpha),
                _ => None,
            });
        let frame = &scene.prepared[&1_f32.to_bits()];
        let raster = frame.items.iter().find_map(|item| item.raster.clone());
        (raster.unwrap(), alpha.unwrap())
    }
    /// A closed view whose shadow raster shows the palette that baked it.
    fn tinted() -> (Box<dyn SceneSource>, mpsc::Receiver<UiEvent>) {
        let mut shown = scene();
        shown.motion = Some(motion(false));
        shown.primitives.push(bead_render::Primitive::Shadow {
            rect: bead_render::Rect::new(2., 2., 12., 12.),
            radius: 4.,
            blur: 2.,
            spread: 0.,
            dy: 0.,
            alpha: 1.,
        });
        warm_worker_showing(
            shown,
            Default::default(),
            Default::default(),
            Default::default(),
        )
    }
    /// A tinted view parked as its host parks it (idle once it holds the closed scene).
    fn parked_tinted() -> (crate::warm::Cache, mpsc::Receiver<UiEvent>) {
        let (mut source, events) = tinted();
        source.set_idle(true);
        let mut cache = crate::warm::Cache::default();
        cache.park(false, "A".into(), 1, source, usize::MAX);
        assert_eq!(cache.stats().0, 1);
        (cache, events)
    }
    #[test]
    fn a_parked_view_bakes_a_palette_in_the_background_and_resumes_without_a_palette_bake() {
        let (mut cache, events) = parked_tinted();
        // No commit was debounced yet: generation 0 is the newest.
        cache.dormant_palette(0, &tint(128));
        let ready = packet(&events);
        assert!(matches!(ready.phase, Phase::Ready), "baked although closed");
        assert!(
            ready.wallpaper_palette().is_none(),
            "no palette fence counts it"
        );
        let (baked, alpha) = shadow(&ready);
        assert_eq!(alpha, 128. / 255.);
        assert!(cache.handle_event(false, 1, &UiEvent::Worker(ready)));
        let accepted = packet(&events);
        assert!(accepted.is_accepted() && accepted.wallpaper_palette().is_none());
        assert!(cache.handle_event(false, 1, &UiEvent::Worker(accepted)));
        let mut source = cache.take(false, "A").expect("still parked").source;
        assert!(source.dormant_ready(), "acknowledged, so dormant again");
        // The open re-stages the same palette as before: it settles, and the resume builds nothing.
        source.stage(UiEvent::WallpaperPalette(tint(128))).unwrap();
        let settled = packet(&events);
        assert!(settled.is_settled());
        source.stage(UiEvent::Worker(settled)).unwrap();
        assert!(source.resume().unwrap().is_none());
        let resumed = packet(&events);
        assert!(resumed.resume && matches!(resumed.phase, Phase::Ready));
        assert!(
            Arc::ptr_eq(&shadow(&resumed).0, &baked),
            "0 palette bakes at the resume"
        );
    }
    /// A host's warm cache and its committed palette, run on a calloop loop.
    struct Host(crate::warm::Cache, BTreeMap<String, [u8; 4]>);
    fn run_until(
        event_loop: &mut calloop::EventLoop<'static, Host>,
        host: &mut Host,
        start: std::time::Instant,
        at: Duration,
    ) {
        while let Some(wait) = at.checked_sub(start.elapsed()) {
            event_loop.dispatch(wait, host).unwrap();
        }
    }
    #[test]
    fn palette_commits_every_half_second_stage_nothing_then_the_newest_once_they_stop() {
        // A trailing debounce, never a periodic timer: palette churn (a video wallpaper) costs nothing.
        let (cache, events) = parked_tinted();
        let mut host = Host(cache, tint(0));
        let mut event_loop = calloop::EventLoop::<Host>::try_new().unwrap();
        let handle = event_loop.handle();
        let start = std::time::Instant::now();
        for commit in 0..10u8 {
            host.1 = tint(10 + commit);
            host.0
                .debounce_palette(&handle, |host: &mut Host, generation| {
                    let Host(cache, palette) = host;
                    cache.dormant_palette(generation, palette);
                });
            let next = Duration::from_millis(500 * (u64::from(commit) + 1));
            run_until(&mut event_loop, &mut host, start, next);
            assert!(
                events.try_recv().is_err(),
                "commit {commit}: nothing staged"
            );
        }
        // The last commit was at 4.5 s: one stage, of the newest palette, 1 s later.
        run_until(
            &mut event_loop,
            &mut host,
            start,
            Duration::from_millis(5800),
        );
        let ready = packet(&events);
        assert_eq!(shadow(&ready).1, 19. / 255., "the newest palette");
        assert!(host.0.handle_event(false, 1, &UiEvent::Worker(ready)));
        let accepted = packet(&events);
        assert!(host.0.handle_event(false, 1, &UiEvent::Worker(accepted)));
        run_until(
            &mut event_loop,
            &mut host,
            start,
            Duration::from_millis(7200),
        );
        assert!(
            events.try_recv().is_err(),
            "exactly one stage, no periodic one"
        );
        assert_eq!(host.0.stats().0, 1, "still parked");
    }
    #[test]
    fn a_view_taken_while_its_background_palette_bakes_shows_the_newest_palette() {
        let (mut cache, events) = parked_tinted();
        cache.dormant_palette(0, &tint(64));
        // Taken before its background packets arrive; the open stages the newest palette as before.
        let mut source = cache.take(false, "A").expect("parked").source;
        source.stage(UiEvent::WallpaperPalette(tint(200))).unwrap();
        assert!(source.resume().unwrap().is_none());
        // As the opening host: acknowledge each packet in turn; the resume's scene is the one shown.
        let mut background = None;
        let shown = loop {
            let packet = packet(&events);
            if matches!(packet.phase, Phase::Ready) {
                if packet.resume {
                    break shadow(&packet).1;
                }
                background = Some(shadow(&packet).1);
            }
            if source.stage(UiEvent::Worker(packet)).unwrap().is_some() {
                source.commit();
            }
        };
        assert_eq!(
            background,
            Some(64. / 255.),
            "its background bake was in flight"
        );
        assert_eq!(shown, 200. / 255., "the newest palette is shown");
    }
    #[test]
    fn late_prewarms_of_two_views_both_park_and_one_never_ready_drops_at_the_backstop() {
        // B0565: three prepares never shown are released at the 2 s window, each one's own
        // transaction still in flight; their packets arrive after the 2 s park grace.
        let mut event_loop = calloop::EventLoop::<Host>::try_new().unwrap();
        let (handle, start) = (event_loop.handle(), std::time::Instant::now());
        let (mut cache, mut late) = (crate::warm::Cache::default(), Vec::new());
        let warm: fn(&mut Host) -> &mut crate::warm::Cache = |host| &mut host.0;
        let grace = Duration::from_secs(2);
        for (epoch, name) in [(1, "A"), (2, "B"), (3, "C")] {
            let (mut source, events) =
                warm_worker(Default::default(), Default::default(), Default::default());
            source.stage(UiEvent::Relayout).unwrap();
            assert!(cache.park_closed(false, name.into(), epoch, source, usize::MAX, false));
            crate::warm::Cache::expire_closing(&handle, epoch, false, grace, warm).unwrap();
            late.push(events);
        }
        let mut host = Host(cache, tint(0));
        run_until(&mut event_loop, &mut host, start, Duration::from_secs(3));
        for (epoch, events) in [1, 2].into_iter().zip(&late) {
            // Its transaction, then its close: a Ready and an Accepted each.
            for _ in 0..4 {
                let event = UiEvent::Worker(packet(events));
                assert!(host.0.handle_event(false, epoch, &event));
            }
        }
        assert_eq!(host.0.stats().0, 2, "both late prewarms parked");
        run_until(&mut event_loop, &mut host, start, Duration::from_secs(16));
        let ready = UiEvent::Worker(packet(&late[2]));
        assert!(!host.0.handle_event(false, 3, &ready), "C retired");
        assert_eq!(host.0.stats().0, 2);
    }
    #[test]
    fn a_late_prewarm_parks_with_the_palette_committed_while_it_waited() {
        // B0565: the palette debounce fires while a prepare waits in its closing slot.
        let (mut source, events) = tinted();
        source.stage(UiEvent::Relayout).unwrap();
        let mut cache = crate::warm::Cache::default();
        assert!(cache.park_closed(false, "A".into(), 1, source, usize::MAX, false));
        cache.dormant_palette(0, &tint(128));
        while cache.stats().0 == 0 {
            assert!(cache.handle_event(false, 1, &UiEvent::Worker(packet(&events))));
        }
        let mut source = cache.take(false, "A").expect("parked").source;
        assert!(source.resume().unwrap().is_none());
        let resumed = packet(&events);
        assert_eq!(shadow(&resumed).1, 128. / 255., "the newest palette");
    }
    /// B0577: a shown source that counts its garbage collections, shows the `text` of a model as a
    /// [`clock`] and stages no scene on Relayout, so that packet carries only a fresh mirror.
    struct Shown {
        scene: Scene,
        deadline: Option<std::time::Instant>,
        collected: Arc<AtomicUsize>,
    }
    impl SceneSource for Shown {
        fn warm_retained_bytes(&self) -> Option<usize> {
            Some(0)
        }
        fn wakeup_at(&self) -> Option<std::time::Instant> {
            self.deadline
        }
        fn collect_garbage(&mut self) {
            self.collected.fetch_add(1, Ordering::SeqCst);
        }
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            if let UiEvent::Model(values) = &event
                && let Some(bead_core::Value::Text(text)) = values.get("text")
            {
                self.scene = clock(text);
            }
            Ok((!matches!(event, UiEvent::Relayout)).then(|| self.scene.clone()))
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            String::new()
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            scene()
        }
    }
    /// A worker that shows `shown` (accepted), and its garbage collection count.
    fn shown_worker(
        shown: Scene,
        deadline: Option<std::time::Instant>,
    ) -> (
        Box<dyn SceneSource>,
        mpsc::Receiver<UiEvent>,
        Arc<AtomicUsize>,
    ) {
        let collected = Arc::new(AtomicUsize::new(0));
        let count = collected.clone();
        let mut source: Box<dyn SceneSource> = Box::new(Source::new(
            Box::new(move || {
                Ok(Box::new(Shown {
                    scene: shown,
                    deadline,
                    collected: count,
                }))
            }),
            scene(),
        ));
        let (sender, receiver) = mpsc::channel();
        source.services(Box::new(move |event| {
            let _ = sender.send(event);
        }));
        source.stage(UiEvent::Reload).unwrap();
        settle(source.as_mut(), &receiver);
        (source, receiver, collected)
    }
    #[test]
    fn idle_and_quiet_shown_sessions_collect_their_luau_garbage() {
        // B0577: Idle(true) collects at once; a shown session once it had no job for QUIET_TRIM,
        // and not while a deadline (an animation, a pose) is live.
        let begun = std::time::Instant::now();
        let far = begun + Duration::from_secs(600);
        let (mut idle, _idle_events, idle_count) = shown_worker(scene(), None);
        let (_quiet, _quiet_events, quiet_count) = shown_worker(scene(), None);
        let (_live, _live_events, live_count) = shown_worker(scene(), Some(far));
        idle.set_idle(true);
        while idle_count.load(Ordering::SeqCst) == 0 {
            assert!(
                begun.elapsed() < Duration::from_secs(4),
                "idle collects at once"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        while quiet_count.load(Ordering::SeqCst) == 0 {
            assert!(
                begun.elapsed() < QUIET_TRIM * 3,
                "a quiet shown session collects"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(begun.elapsed() >= QUIET_TRIM, "only after the quiet period");
        std::thread::sleep(Duration::from_secs(1));
        let count = |n: &AtomicUsize| n.load(Ordering::SeqCst);
        assert_eq!(
            [count(&idle_count), count(&quiet_count), count(&live_count)],
            [1, 1, 0],
            "once per bake; a live deadline holds it"
        );
    }
    /// A scene that shows `text` in the fixture font over the `scene()` fill.
    fn clock(text: &str) -> Scene {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut clock = scene();
        (clock.width, clock.bounds) = (80., bead_render::Rect::new(0., 0., 80., 24.));
        clock.font_files = vec![root.join("../bead-test/fonts/IBMPlexSans.ttf")];
        clock.primitives.push(bead_render::Primitive::Text {
            rect: bead_render::Rect::new(0., 0., 80., 24.),
            text: text.into(),
            family: "IBM Plex Sans".into(),
            size: 17.,
            color: [230, 230, 230, 255],
            weight: 400,
            align: None,
            shadow: None,
            features: Vec::new(),
        });
        clock
    }
    fn show_text(text: &str) -> UiEvent {
        let value = bead_core::Value::Text(text.into());
        UiEvent::Model(BTreeMap::from([("text".into(), value)]))
    }
    /// The retained bytes of a fresh mirror: a Relayout stages no scene, it only reads one.
    fn mirrored(source: &mut dyn SceneSource, events: &mpsc::Receiver<UiEvent>) -> usize {
        source.stage(UiEvent::Relayout).unwrap();
        let settled = events.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(source.stage(settled).unwrap().is_none());
        source.warm_retained_bytes().unwrap()
    }
    /// The pixels of a baked scene's frame at scale 1.
    fn painted(scene: &Scene) -> Vec<u8> {
        let (width, height) = (scene.bounds.w.ceil() as u32, scene.bounds.h.ceil() as u32);
        let mut bytes = vec![0; width as usize * height as usize * 4];
        let target = bead_render::ShmTarget {
            bytes: &mut bytes,
            width,
            height,
            scale: 1.,
            format: bead_render::PixelFormat::Rgba,
        };
        let damage = bead_render::Damage::full(width, height);
        let frame = &scene.prepared[&1_f32.to_bits()];
        bead_render::tree::paint(frame, (0., 0.), target, damage).unwrap();
        bytes
    }
    #[test]
    fn a_quiet_shown_session_drops_its_render_scratch_and_paints_the_same() {
        // B0577: QUIET_TRIM without a job drops the glyph cache, the fonts and the raster variants
        // its frame does not show; the next paint equals one from a cache that kept them. A live
        // deadline (an animation, a pose) keeps them.
        let begun = std::time::Instant::now();
        let ticked = |deadline| {
            let (mut source, events, collected) = shown_worker(clock("12:00"), deadline);
            // The first accepted frame is a new look, whose Ack drops the scratch already.
            source.stage(show_text("12:01")).unwrap();
            settle(source.as_mut(), &events);
            // Not the Accepted mirror: it counts the old frame the host held until its commit.
            let warm = mirrored(source.as_mut(), &events);
            (source, events, collected, warm)
        };
        let (mut quiet, events, collected, warm) = ticked(None);
        let (mut live, live_events, _, live_warm) = ticked(Some(begun + Duration::from_secs(600)));
        // The collection runs just before the drop, in the same quiet turn.
        while collected.load(Ordering::SeqCst) == 0 {
            assert!(
                begun.elapsed() < QUIET_TRIM * 3,
                "a quiet shown session trims"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // The live worker settled after it, so its quiet period has passed too.
        std::thread::sleep(Duration::from_secs(1));
        let dropped = mirrored(quiet.as_mut(), &events);
        assert!(dropped < warm, "dropped: {dropped} of {warm}");
        let kept = mirrored(live.as_mut(), &live_events);
        assert_eq!(kept, live_warm, "a live deadline keeps the scratch");
        // 12:00 again: its raster was the slot's previous variant (B0424), dropped too.
        quiet.stage(show_text("12:00")).unwrap();
        let ready = events.recv_timeout(Duration::from_secs(2)).unwrap();
        let repainted = quiet.stage(ready).unwrap().expect("the Ready scene");
        let mut cache = bead_render::tree::TreeCache::default();
        let [mut a, mut b, mut reference] = [clock("12:00"), clock("12:01"), clock("12:00")];
        for shown in [&mut a, &mut b, &mut reference] {
            bake(&mut cache, shown, &[1.], true).unwrap();
        }
        assert!(painted(&b) != painted(&reference), "the text draws");
        assert!(
            painted(&repainted) == painted(&reference),
            "the same pixels after the drop"
        );
    }
}
