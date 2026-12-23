// SPDX-License-Identifier: MIT
//! B0048: detach any panel session into a floating surface (a pearl) and dock it back.
//!
//! The resident panel is one group of state (worker, scene, renderer, surfaces).
//! Detaching moves that group, unchanged, into a slot; a slot is processed by
//! swapping it with the resident group around the existing panel code, the way
//! output sessions already are. Policy (which views, which edge, insets, look) is
//! supplied by the application through [`PearlOptions`]; nothing here names a view.
use super::*;
use bead_core::pearl::{self, Drag, Insets, Monitor, Outcome, Point, Source, Tuning};
#[path = "desk.rs"]
pub(crate) mod desk;
#[path = "groups.rs"]
pub(crate) mod groups;
use groups::{FormMove, Restore};

/// Reserved edge space of an output (bar, frame) by output name and logical size.
pub type FrameInsets = std::sync::Arc<dyn Fn(&str, (i32, i32)) -> Insets + Send + Sync>;

/// A mapped or moved native pearl. `first` is true after its initial xdg configure.
#[derive(Clone, Debug)]
pub struct NativePearlPlacement {
    pub id: u32,
    pub view: String,
    pub title: String,
    pub rect: pearl::Rect,
    pub first: bool,
}

/// A compositor-owned move of a native pearl, reported at move begin and end.
#[derive(Clone, Debug)]
pub struct NativePearlMotion {
    pub id: u32,
    pub moving: bool,
    pub rect: Option<pearl::Rect>,
    pub output: Option<String>,
}

pub type NativePearlWatch = std::sync::Arc<
    dyn Fn(Box<dyn Fn(NativePearlMotion) + Send + Sync>) -> Option<Box<dyn Send>> + Send + Sync,
>;
pub type NativePearlTitle = std::sync::Arc<dyn Fn(u32, &str) -> String + Send + Sync>;
pub type NativePearlComplete = Box<dyn FnOnce(bool) + Send>;
pub type NativePearlPrewarmComplete = Box<dyn FnOnce(Option<pearl::Rect>) + Send>;
pub type NativePearlPrewarm =
    std::sync::Arc<dyn Fn(NativePearlPlacement, NativePearlPrewarmComplete) + Send + Sync>;

/// Product supplied identity and asynchronous placement for native pearl windows.
#[derive(Clone)]
pub struct NativePearlOptions {
    pub title: NativePearlTitle,
    /// Complete only once the compositor has applied and settled the requested geometry.
    pub place: std::sync::Arc<dyn Fn(NativePearlPlacement, NativePearlComplete) + Send + Sync>,
    pub watch: Option<NativePearlWatch>,
    /// Query the hidden window's initial global body pose. Opt in only if the
    /// host supports commit-time `wl_surface.offset` placement from that pose.
    pub prewarm: Option<NativePearlPrewarm>,
}

/// Pins the old layer's last frame, including fractional viewport and renderer
/// resources, until a placed native content frame replaces it in one flush.
pub(crate) struct Handoff {
    pub(super) gate: policy::Handoff,
    fractional: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    pool: SlotPool,
    buffers: Vec<Reusable>,
    pub(super) first_frame: Option<Buffer>,
    #[cfg(feature = "native-gl")]
    pub(super) first_gl_frame: bool,
    #[cfg(feature = "wgpu")]
    gpu: Option<bead_render::gpu::Surface>,
    #[cfg(feature = "native-gl")]
    gl: Option<bead_render::gl::Surface>,
    decorations: Option<decorations::Tiles>,
    background: Option<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>,
    background_size: Option<(i32, i32)>,
    size: (u32, u32),
    scale120: u32,
}
impl Drop for Handoff {
    fn drop(&mut self) {
        if let Some(effect) = self.background.take() {
            effect.destroy();
        }
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
    }
}
impl Handoff {
    pub(super) fn has_prepared_frame(&self) -> bool {
        let ready = self.first_frame.is_some();
        #[cfg(feature = "native-gl")]
        let ready = ready || self.first_gl_frame;
        ready
    }
}

/// A configured native target prepared while its source layer keeps rendering
/// and following the drag. CPU snapshots stay client-side until release.
pub(crate) struct PreparedNative {
    // Destroy surface-attached protocol objects before SCTK's owned wl_surface.
    pub(super) fractional: Option<WpFractionalScaleV1>,
    pub(super) viewport: Option<WpViewport>,
    pub(super) window: Option<smithay_client_toolkit::shell::xdg::window::Window>,
    pub(super) pool: Option<SlotPool>,
    pub(super) buffers: Vec<Reusable>,
    pub(super) snapshot: Option<Buffer>,
    #[cfg(feature = "native-gl")]
    pub(super) gl: Option<bead_render::gl::Surface>,
    #[cfg(feature = "native-gl")]
    pub(super) gl_ready: bool,
    /// Physical dimensions of the natural-content EGL backbuffer. This can be
    /// taller than the clipped source layer while the panel is docked.
    #[cfg(feature = "native-gl")]
    pub(super) gl_size: Option<(u32, u32)>,
    pub(super) anchor: pearl::Rect,
    pub(super) request: pearl::Rect,
    pub(super) id: u32,
    pub(super) epoch: u64,
    pub(super) size_generation: u64,
    pub(super) source_size: (u32, u32),
    pub(super) scale120: u32,
    pub(super) configured: bool,
    pub(super) placed: bool,
    pub(super) snapshot_size_generation: u64,
    pub(super) snapshot_ui_serial: u64,
    pub(super) snapshot_size: (u32, u32),
    pub(super) snapshot_scale120: u32,
    pub(super) ready_logged_generation: Option<u64>,
}
impl Drop for PreparedNative {
    fn drop(&mut self) {
        #[cfg(feature = "native-gl")]
        drop(self.gl.take());
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
    }
}

impl PreparedNative {
    pub(super) fn snapshot_key(&self) -> Option<policy::PreparedFrameKey> {
        let ready = self.snapshot.is_some();
        #[cfg(feature = "native-gl")]
        let ready = ready || self.gl_ready;
        ready.then_some(policy::PreparedFrameKey {
            generation: self.snapshot_size_generation,
            ui_serial: self.snapshot_ui_serial,
            size: self.snapshot_size,
            scale120: self.snapshot_scale120,
        })
    }
}

/// What the application decides about pearls.
#[derive(Clone)]
pub struct PearlOptions {
    /// Application IDs used while a detached window is prepared and after it is admitted.
    pub pending_app_id: String,
    pub visible_app_id: String,
    pub tuning: Tuning,
    /// Reserved edge space of an output (bar, frame) by output name and logical size.
    pub frame: FrameInsets,
    /// The configured view that draws drag guides (see [`Guide`]); none: no guides.
    pub guide_view: Option<String>,
    /// Where the layout is kept between runs; none: pearls are not remembered.
    pub store: Option<std::path::PathBuf>,
    /// At most this many pearls at once.
    pub max: usize,
    /// Private-compositor proofs only: any left press starts the pull-out gesture,
    /// because a virtual pointer cannot hold Super.
    pub test_any_press: bool,
    /// Use xdg toplevels for detached pearls and report their placement to the product.
    pub native: Option<NativePearlOptions>,
}

/// One frame of drag guidance for one output, in that output's logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Guide {
    pub edge: bead_core::Edge,
    pub output: (i32, i32),
    /// Insets of the output along its edges.
    pub frame: [f64; 4],
    pub landing: Option<(f64, f64)>,
    pub film: Option<Film>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Film {
    pub origin: (f64, f64),
    pub tip: (f64, f64),
    pub armed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Pearl,
    Guide,
    /// B0518: an app's docked group (see `groups`).
    Docked,
    /// B0521: an app's group in its window form, an xdg toplevel.
    Window,
    /// B0521: a docked group a Super-drag lifted: it follows the pointer until the release.
    Lifted,
    /// B0521: the layer a detach left behind, until it has gone. Not the app's group any more.
    Retiring,
}
impl Kind {
    /// Placed at its `Info::rect` instead of at the edge.
    pub(crate) fn floats(self) -> bool {
        matches!(self, Kind::Pearl | Kind::Lifted)
    }
    /// B0553: kept in the store with its view's own state (a tab, a query), so its worker's
    /// packets schedule the store's debounced save; a window's state waited for another save.
    pub(crate) fn stored(self) -> bool {
        matches!(self, Kind::Pearl | Kind::Window)
    }
}
#[derive(Clone, Copy, Debug)]
pub(crate) struct Info {
    pub id: u32,
    pub kind: Kind,
    /// The visible body in global logical coordinates (pearls).
    pub rect: pearl::Rect,
}

/// Select the host's identity for a prepared target or an admitted pearl.
fn pearl_app_id(options: &PearlOptions, pending: bool) -> &str {
    if pending {
        &options.pending_app_id
    } else {
        &options.visible_app_id
    }
}

fn placement_monitor<'a>(
    rect: pearl::Rect,
    origin: Option<&str>,
    monitors: &'a [Monitor],
) -> Option<&'a Monitor> {
    monitors
        .iter()
        .find(|monitor| monitor.rect.contains(rect.centre()))
        .or_else(|| {
            monitors
                .iter()
                .find(|monitor| Some(monitor.name.as_str()) == origin)
        })
        .or_else(|| monitors.first())
}

/// B0200: a prepared native target can only move by `wl_surface.offset` within
/// the output it was mapped on. A target on another output (the compositor
/// opens new windows on its active output) would show the pearl there.
fn same_output(anchor: pearl::Rect, rect: pearl::Rect, monitors: &[Monitor]) -> bool {
    let of = |r: pearl::Rect| {
        monitors
            .iter()
            .find(|monitor| monitor.rect.contains(r.centre()))
            .map(|monitor| monitor.name.as_str())
    };
    of(anchor).is_some() && of(anchor) == of(rect)
}

/// B0539: a held Super-drag ends on a left-button release wherever it lands, or once its surface
/// is gone (an output unplug, a hide, a dead worker), as no release reaches a dead surface.
fn gesture_ends(alive: bool, left_release: bool) -> bool {
    !alive || left_release
}

/// B0547: an xdg toplevel (a window form, B0534; a native pearl) keeps drawing and taking input
/// under a hidden shell, like any app window.
pub(crate) fn toplevel(kind: Option<Kind>, native: bool) -> bool {
    kind == Some(Kind::Window) || native
}
/// B0547: what a shell hide takes: a pearl in a layer (a promoted one too, still a layer role)
/// until the show, and a layer on its way out. Docked and lifted groups close (`hides_with_shell`),
/// a guide ends with its drag.
pub(crate) fn goes_at_hide(kind: Option<Kind>, native: bool) -> bool {
    matches!(kind, Some(Kind::Pearl | Kind::Retiring)) && !toplevel(kind, native)
}

/// B0547: a hide's slots. Of those `goes_at_hide` picks, a layer on its way out goes; a layer pearl
/// keeps its slot, worker and scene, and only its surface goes (shelved with its output) until the
/// show.
fn shelve(slots: &mut Vec<Group>) {
    let native = |g: &Group| g.surfaces.iter().any(|s| s.native.is_some());
    let goes = |g: &Group| goes_at_hide(g.panel.pearl.map(|i| i.kind), native(g));
    slots.retain(|g| !goes(g) || g.is_pearl());
    for g in slots.iter_mut().filter(|g| goes(g)) {
        let s = g.surfaces.first();
        g.shelved = s.map(|s| (s.output.clone(), s.output_name.clone()));
        g.surfaces.clear();
    }
}

/// A floating pearl as the store, an unplug and a hide remember it: its view on `origin`, the state
/// it saved and its exact place.
/// B0553: the store's save waits for 300 ms without a request (one write per burst of typing, not
/// one every 300 ms), but never more than 2 s after the burst's first request.
fn pearl_save_due(first: Instant, last: Instant) -> Instant {
    (last + Duration::from_millis(300)).min(first + Duration::from_secs(2))
}
fn pearl_entry(panel: &PanelState, origin: String) -> Option<pearl::Entry> {
    let info = panel.pearl.filter(|i| i.kind == Kind::Pearl)?;
    let initial = panel.runtime.as_ref().map(|source| source.saved_state());
    Some(pearl::Entry {
        kind: panel.name.clone()?,
        origin,
        initial: initial.unwrap_or_default(),
        placement: Some(pearl::Placement::exact(info.rect)),
    })
}

/// A pearl slot: its panel's whole state and its companion surfaces.
pub(crate) struct Group {
    panel: PanelState,
    surfaces: Vec<Surface>,
    /// B0547: a layer pearl a hide took the surface of: the output (and its name) to put it back on.
    shelved: Option<(wl_output::WlOutput, String)>,
}
impl Group {
    fn empty(epoch: u64, name: Option<String>, spec: Option<PanelSpec>) -> Self {
        Self {
            panel: PanelState::empty(epoch, name, spec),
            surfaces: Vec::new(),
            shelved: None,
        }
    }
    pub(crate) fn id(&self) -> Option<u32> {
        self.panel.pearl.map(|i| i.id)
    }
    pub(crate) fn owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.surfaces.iter().any(|s| s.owns_surface(surface))
    }
    pub(crate) fn key_repeat(&self) -> Option<bead_render::KeyRepeat> {
        self.panel.companion.as_ref()?.0.key_repeat
    }
    pub(crate) fn source(&self) -> Option<&dyn SceneSource> {
        self.panel.runtime.as_deref()
    }
    pub(crate) fn alive(&self) -> bool {
        // B0518: a docked group lives as long as its source, so a prepared one waits unmapped.
        // B0521: the layer a detach left behind has no source and lives until its surfaces go.
        // B0547: a pearl a hide shelved lives on without a surface until the show.
        let retiring = (self.panel.pearl).is_some_and(|i| i.kind == Kind::Retiring);
        (self.panel.runtime.is_some() || retiring)
            && (!self.surfaces.is_empty() || self.panel.grouped() || self.shelved.is_some())
    }
}

/// One reverse handoff. The animation clock starts only after the first
/// accepted destination content commit, so a slow first raster cannot consume it.
#[derive(Clone)]
pub(crate) struct DockTransition {
    pub from: pearl::Rect,
    pub animation_id: String,
    pub started: bool,
}

pub(super) fn interpolate_dock_rect(
    from: pearl::Rect,
    to: pearl::Rect,
    progress: f32,
) -> pearl::Rect {
    let t = f64::from(progress.clamp(0., 1.));
    pearl::Rect::new(
        from.x + (to.x - from.x) * t,
        from.y + (to.y - from.y) * t,
        from.w + (to.w - from.w) * t,
        from.h + (to.h - from.h) * t,
    )
}

/// Exchange the resident panel with a slot's: the whole `PanelState` in one swap, and the companion
/// surfaces (the resident's `surfaces` also hold the bar's, which stay).
fn swap_panel(panel: &mut PanelState, surfaces: &mut Vec<Surface>, g: &mut Group) {
    std::mem::swap(panel, &mut g.panel);
    let (mine, kept) = surfaces.drain(..).partition(|s| s.companion);
    *surfaces = kept;
    surfaces.append(&mut g.surfaces);
    g.surfaces = mine;
}

/// A press that may become a drag, and the drag it became.
pub(crate) struct Gesture {
    surface: wl_surface::WlSurface,
    drag: Drag,
    /// The pearl the docked panel turned into, once it left the threshold.
    lifted: Option<u32>,
    button_serial: u32,
    native_move_started: bool,
}

impl App {
    pub(super) fn pearl_output_mode_changed(
        &mut self,
        output: &wl_output::WlOutput,
        interval: std::time::Duration,
    ) {
        for group in self
            .slots
            .iter_mut()
            .filter(|group| group.panel.output.as_ref() == Some(output))
        {
            if let Some(source) = &mut group.panel.runtime {
                source.frame_interval(interval);
            }
        }
    }
    /// Renderer retirement must include parked panels and both sides of a handoff.
    #[cfg(any(feature = "native-gl", feature = "wgpu"))]
    fn retained_surfaces(&self) -> impl Iterator<Item = &Surface> {
        self.surfaces
            .iter()
            .chain(self.panel.cover.iter().flat_map(|(_, surfaces)| surfaces))
            .chain(self.slots.iter().flat_map(|group| {
                group
                    .surfaces
                    .iter()
                    .chain(group.panel.cover.iter().flat_map(|(_, surfaces)| surfaces))
            }))
    }
    #[cfg(feature = "native-gl")]
    pub(super) fn has_gl_surfaces(&self) -> bool {
        // B0317: a wallpaper fade run (also a resident one) owns an EGL surface and textures on
        // the shared transport, so no other owner may shut it down.
        crate::wallpaper_fade::gl_surfaces_present(
            // B0518/B0520: from inside a slot the resident is out of sight; the top level decides.
            groups::hides_other_panels(&self.panel) || self.retained_surfaces().any(|s| {
                s.gl.is_some()
                    || s.handoff.as_ref().is_some_and(|h| h.gl.is_some())
                    || s.prepared_native.as_ref().is_some_and(|p| p.gl.is_some())
            })
                // B0334: a closed retained panel keeps its GL renderer, without a surface.
                || std::iter::once(&self.panel).chain(self.slots.iter().map(|g| &g.panel)).any(|p| {
                    rendering::keeps_gl_closed(p.companion.as_ref().map(|(_, _, kind)| *kind))
                }),
            self.wallpaper_surfaces.iter().any(|s| s.fade.is_some()),
        )
    }
    #[cfg(feature = "wgpu")]
    pub(super) fn has_gpu_surfaces(&self) -> bool {
        groups::hides_other_panels(&self.panel)
            || self
                .retained_surfaces()
                .any(|s| s.gpu.is_some() || s.handoff.as_ref().is_some_and(|h| h.gpu.is_some()))
    }
    pub(super) fn next_epoch(&mut self) -> u64 {
        self.epoch_seq += 1;
        self.epoch_seq
    }
    fn swap_group(&mut self, g: &mut Group) {
        swap_panel(&mut self.panel, &mut self.surfaces, g);
    }

    pub(super) fn dock_transition_progress(&self, now: f64) -> Option<f32> {
        let transition = self.panel.dock_transition.as_ref()?;
        if !transition.started {
            return Some(0.);
        }
        Some(
            self.animations
                .value(&transition.animation_id, now)
                .or_else(|| self.panel.animations.value(&transition.animation_id, now))
                .map_or(1., |(progress, _)| progress),
        )
    }

    /// Start the shell-selected easing after the destination's first content frame.
    pub(super) fn start_dock_transition_after_commit(&mut self) {
        let Some(transition) = self.panel.dock_transition.as_mut() else {
            return;
        };
        if transition.started {
            return;
        }
        let now = self.started.elapsed().as_secs_f64();
        if let Some(motion) = self
            .panel
            .companion
            .as_ref()
            .and_then(|(scene, _, _)| scene.motion.as_ref())
        {
            let curve = motion
                .return_curve
                .or(motion.curve)
                .unwrap_or(if motion.spring {
                    bead_core::animation::Curve::Spring
                } else {
                    bead_core::animation::Curve::EaseOut
                });
            let duration = motion.return_duration.unwrap_or(motion.duration);
            self.animations
                .target(&transition.animation_id, 0., now, duration, curve);
            self.animations
                .target(&transition.animation_id, 1., now, duration, curve);
        }
        transition.started = true;
    }
    fn blank_group(&self) -> Group {
        let (name, spec) = match self
            .options
            .panels
            .as_ref()
            .and_then(|p| p.resolve(None).ok())
        {
            Some((name, spec)) => (Some(name.to_owned()), Some(spec.clone())),
            None => (self.panel.name.clone(), self.panel.spec.clone()),
        };
        let mut spec = spec;
        if let Some(spec) = &mut spec {
            spec.initial_open = false;
        }
        Group::empty(self.epoch_seq, name, spec)
    }
    /// Run `f` with a slot's panel in place of the resident one. A slot whose panel
    /// was released, or whose surfaces are gone, is dropped afterwards.
    pub(super) fn in_slot<R>(&mut self, id: u32, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if self.panel.pearl.is_some_and(|i| i.id == id) {
            return Some(f(self));
        }
        let at = self.slots.iter().position(|g| g.id() == Some(id))?;
        let mut g = self.slots.remove(at);
        let previous_output = g.panel.output.clone();
        let lifetime_was_deferred = self.app_lifetime_deferred;
        self.app_lifetime_deferred = true;
        let docked = g.panel.docked() || g.panel.grouped();
        let kind = g.panel.pearl.map(|i| i.kind);
        let shown = (g.panel.grouped()).then(|| (g.panel.target, g.panel.name.clone()));
        self.swap_group(&mut g);
        let result = f(self);
        // B0521: a window whose source restarted in place (another view of its app, a rejected
        // resume) got a layer surface from that start: it becomes its toplevel again.
        let rewindowed = self.panel.windowed()
            && self.panel.runtime.is_some()
            && (self.surfaces.iter()).any(|s| s.companion && s.native.is_none());
        if rewindowed && let Err(error) = self.become_window() {
            eprintln!("PANEL_WINDOW_ERROR {error}");
            self.park_here();
        }
        let shown = shown.is_some_and(|shown| self.group_shown(shown, kind == Some(Kind::Window)));
        // B0554: restarted on its own view (a rejected resume), the new toplevel is a created
        // window; one that switched views told its host the switch.
        if rewindowed && !shown && self.panel.windowed() {
            self.form_changed(true);
        }
        // A form switch frees or takes the lip and the frame join, like an open or a close.
        let changed = shown || kind != self.panel.pearl.map(|i| i.kind);
        self.swap_group(&mut g);
        if g.alive() {
            self.slots.insert(at.min(self.slots.len()), g);
        } else {
            let was_pearl = g.panel.pearl.is_some_and(|i| i.kind == Kind::Pearl);
            let output = g.panel.output.clone().or(previous_output);
            drop(g);
            if (was_pearl || docked)
                && self.panel.runtime.is_none()
                && !self
                    .slots
                    .iter()
                    .any(|slot| slot.is_pearl() || slot.panel.docked())
                && let Some(output) = output
            {
                self.primary_idle(&output, true);
            }
            if was_pearl || kind == Some(Kind::Window) {
                self.save_pearls(); // B0533: a closed window is forgotten
                self.release_pearl_watch_if_idle();
            }
            // B0520: here every panel is in sight again (a slot never decides this itself).
            self.release_unused_gpu();
        }
        if changed {
            self.groups_changed();
        }
        debug_assert!(groups::forms_exclusive(&self.slots), "one group per app");
        self.app_lifetime_deferred = lifetime_was_deferred;
        if !lifetime_was_deferred {
            self.stop_app_if_idle();
        }
        Some(result)
    }
    pub(super) fn slot_of_surface(&self, surface: &wl_surface::WlSurface) -> Option<u32> {
        if self.slots.is_empty() || self.surfaces.iter().any(|s| s.wl_surface() == surface) {
            return None;
        }
        self.slots
            .iter()
            .find(|g| g.owns(surface))
            .and_then(|g| g.id())
    }
    /// Run `f` against the panel a worker epoch belongs to.
    pub(super) fn with_epoch<R>(&mut self, epoch: u64, f: impl FnOnce(&mut App) -> R) -> Option<R> {
        if self.panel.epoch == epoch && self.panel.runtime.is_some() {
            Some(f(self))
        } else {
            let id = self
                .slots
                .iter()
                .find(|g| g.panel.epoch == epoch)
                .and_then(|g| g.id())?;
            self.in_slot(id, f)
        }
    }
    pub(super) fn pearls_on(&self) -> bool {
        self.options.pearls.is_some()
            && self
                .options
                .control
                .as_ref()
                .is_none_or(|c| c.pearls_enabled())
    }
    fn tuning(&self) -> Tuning {
        self.options
            .pearls
            .as_ref()
            .map_or_else(Tuning::default, |p| p.tuning)
    }
    fn output_named(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.output
            .outputs()
            .find(|o| self.output.info(o).and_then(|i| i.name).as_deref() == Some(name))
    }
    fn monitors(&self) -> Vec<Monitor> {
        let Some(options) = &self.options.pearls else {
            return Vec::new();
        };
        self.output
            .outputs()
            .filter_map(|o| {
                let info = self.output.info(&o)?;
                let (x, y) = info.logical_position?;
                let (w, h) = info.logical_size?;
                let name = info.name?;
                let frame = (options.frame)(&name, (w, h));
                Some(Monitor {
                    name,
                    rect: pearl::Rect::new(x as f64, y as f64, w as f64, h as f64),
                    frame,
                })
            })
            .collect()
    }
    pub(super) fn output_origin(&self, output: &wl_output::WlOutput) -> (f64, f64) {
        self.output
            .info(output)
            .and_then(|i| i.logical_position)
            .map_or((0., 0.), |(x, y)| (x as f64, y as f64))
    }

    /// Margins that put a pearl's visible body at its rectangle. A compositor shrinks a
    /// surface that reaches past its output (and the view would re-lay itself out), so
    /// the whole surface, shadow inset included, is kept on the output.
    pub(super) fn pearl_margins(
        &self,
        output: &wl_output::WlOutput,
        scene: &Scene,
        rect: pearl::Rect,
    ) -> (i32, i32) {
        let (ox, oy) = self.output_origin(output);
        let body = rendering::content_input_rect(scene).unwrap_or([0; 4]);
        let size = self
            .output
            .info(output)
            .and_then(|i| i.logical_size)
            .unwrap_or((i32::MAX / 2, i32::MAX / 2));
        let width = scene.bounds.w.ceil() as i32;
        let height = (scene.bounds.y + scene.bounds.h + scene.offset.1).ceil() as i32;
        (
            ((rect.x - ox).round() as i32 - body[0]).clamp(0, (size.0 - width).max(0)),
            ((rect.y - oy).round() as i32 - body[1]).clamp(0, (size.1 - height).max(0)),
        )
    }
    fn surface_origin_global(&self, surface: &Surface) -> (f64, f64) {
        let (ox, oy) = self.output_origin(&surface.output);
        let (x, y) = self
            .panel
            .companion
            .as_ref()
            .map(|(scene, _, _)| {
                if let Some(info) = self.panel.pearl.filter(|i| i.kind.floats()) {
                    self.pearl_margins(&surface.output, scene, info.rect)
                } else {
                    self.panel
                        .spec
                        .as_ref()
                        .and_then(|s| s.position.as_ref())
                        .zip(
                            self.output
                                .info(&surface.output)
                                .and_then(|i| i.logical_size),
                        )
                        .map_or((0, 0), |(position, size)| {
                            position(scene, self.panel.center, size)
                        })
                }
            })
            .unwrap_or((0, 0));
        (ox + x as f64, oy + y as f64)
    }
    /// The visible body of the resident (docked) panel in global coordinates.
    fn resident_body(&self) -> Option<(pearl::Rect, String)> {
        let surface = self.surfaces.iter().find(|s| s.companion)?;
        let (scene, _, _) = self.panel.companion.as_ref()?;
        let body = rendering::content_input_rect(scene)?;
        let (gx, gy) = self.surface_origin_global(surface);
        Some((
            pearl::Rect::new(
                gx + body[0] as f64,
                gy + body[1] as f64,
                body[2] as f64,
                body[3] as f64,
            ),
            surface.output_name.clone(),
        ))
    }
    fn resident_edge(&self) -> bead_core::Edge {
        self.panel
            .companion
            .as_ref()
            .and_then(|(s, _, _)| s.motion.as_ref().map(|m| m.edge))
            .unwrap_or(self.options.edge)
    }

    // ---- detach, dock, close ------------------------------------------------

    /// Move the open resident panel out into a pearl whose body is at `rect`.
    pub(super) fn detach_resident(&mut self, rect: pearl::Rect) -> Result<u32, String> {
        self.detach_resident_with_role(rect, true)
    }
    fn detach_resident_with_role(
        &mut self,
        rect: pearl::Rect,
        native: bool,
    ) -> Result<u32, String> {
        if !self.pearls_on() {
            return Err("pearls are disabled".into());
        }
        if policy::native_detach_path(
            self.layer_promotion_manager.is_some(),
            self.promotion_body_rect().is_some(),
        ) == policy::NativeDetachPath::NotReady
        {
            return Err(
                "compositor promotion requires a configured, rendered layer surface".into(),
            );
        }
        if self
            .options
            .pearls
            .as_ref()
            .is_some_and(|p| p.native.is_some())
            && !self.compositor_promotion_enabled()
            && self.xdg.is_none()
        {
            return Err("native pearls require xdg-shell".into());
        }
        let name = self.panel.name.clone().unwrap_or_default();
        if self.panel.runtime.is_none() || !self.panel.target || self.panel.pearl.is_some() {
            return Err("no open docked panel".into());
        }
        if self
            .options
            .control
            .as_ref()
            .is_some_and(|c| !c.pearl_allowed(&name))
        {
            return Err(format!("panel {name} cannot be detached"));
        }
        let max = self.options.pearls.as_ref().map_or(0, |p| p.max);
        if self.slots.iter().filter(|g| g.is_pearl()).count() >= max {
            return Err("too many pearls".into());
        }
        let reserved_id = self.panel.reserved_pearl_id.take();
        let id = reserved_id.unwrap_or_else(|| {
            self.pearl_seq += 1;
            self.pearl_seq
        });
        let mut g = self.blank_group();
        self.swap_group(&mut g);
        // `g` now holds the panel; keep the admission identity through the lift.
        g.panel.reserved_pearl_id = Some(id);
        g.panel.pearl = Some(Info {
            id,
            kind: Kind::Pearl,
            rect,
        });
        self.slots.push(g);
        self.in_slot(id, |app| app.become_pearl(native));
        // The resident no longer has the panel: its lips must redraw their free pill.
        self.edges_panel_changed(true);
        if let Err(error) = self.sync_all_decorations() {
            eprintln!("DECORATION_ERROR {error}");
        }
        self.save_pearls();
        println!("PEARL_DETACHED id={id} view={name}");
        Ok(id)
    }
    /// With the slot swapped in: reposition, hand focus to click, tell the view.
    fn become_pearl(&mut self, native: bool) {
        // B0200: a pearl has no outside-dismiss catcher; destroy (unmap) its
        // full-output layer rather than leaving it mapped. Docking recreates it.
        drop(self.panel.dismiss.take());
        // B0513: the hover exit is the resident's; the detached panel's own state must not dock back with it.
        self.panel.hover_opened = None;
        self.panel.exit = Default::default();
        self.panel.body_hovered = false;
        self.panel_ui(UiEvent::PanelDetached(true));
        if native {
            match policy::command_promotion(
                self.compositor_promotion_enabled(),
                !self.panel.promotion_pending && self.promotion_body_rect().is_some(),
            ) {
                policy::CommandPromotion::Immediate => {
                    self.promote_layer_pearl(0, None);
                }
                policy::CommandPromotion::FirstConfiguredBuffer => {
                    // Restored pearls have no mapped/ready source yet. Place
                    // the existing layer role without a buffer and promote it
                    // with its first content commit; never create an xdg target.
                    self.panel.promotion_pending = true;
                    self.reposition_companions(true);
                }
                policy::CommandPromotion::LegacyXdg if self.native_pearls_enabled() => {
                    self.cancel_prepared_native();
                    if let Err(error) = self.promote_native_pearl() {
                        eprintln!("PEARL_NATIVE_ERROR {error}");
                    }
                }
                policy::CommandPromotion::LegacyXdg => {}
            }
        } else if self.native_pearls_enabled()
            && !self.compositor_promotion_enabled()
            && !self
                .surfaces
                .iter()
                .any(|surface| surface.prepared_native.is_some())
            && !self.panel.prewarm_attempted
            && let Err(error) = self.prepare_native_pearl()
        {
            eprintln!("PEARL_NATIVE_ERROR {error}");
        }
        if !self.compositor_promotion_enabled() {
            self.place_pearl_surfaces();
        }
    }
    fn native_pearls_enabled(&self) -> bool {
        self.panel
            .pearl
            .is_some_and(|info| info.kind == Kind::Pearl)
            && self
                .options
                .pearls
                .as_ref()
                .is_some_and(|options| options.native.is_some())
    }
    /// B0552: a pearl opens as an xdg toplevel of its own (native, and not a promoted layer).
    pub(super) fn xdg_pearls(&self) -> bool {
        let native = self
            .options
            .pearls
            .as_ref()
            .is_some_and(|p| p.native.is_some());
        native && !self.compositor_promotion_enabled()
    }
    pub(super) fn compositor_promotion_enabled(&self) -> bool {
        self.layer_promotion_manager.is_some()
    }
    fn promotion_body_rect(&self) -> Option<[i32; 4]> {
        let surface = self
            .surfaces
            .iter()
            .find(|surface| surface.companion && surface.layer_promotion.is_some())?;
        if !surface.configured || !surface.ready || surface.frames == 0 {
            return None;
        }
        self.panel
            .companion
            .as_ref()
            .and_then(|(scene, _, _)| rendering::content_input_rect(scene))
            .and_then(|body| {
                rendering::clip_body_rect_to_surface(body, (surface.width, surface.height))
            })
    }
    pub(super) fn clear_promotion_pending(&mut self) {
        self.panel.promotion_pending = false;
    }
    fn promote_layer_pearl(&mut self, button_serial: u32, seat: Option<&wl_seat::WlSeat>) {
        let Some(index) = self
            .surfaces
            .iter()
            .position(|surface| surface.companion && surface.layer_promotion.is_some())
        else {
            return;
        };
        let size = (self.surfaces[index].width, self.surfaces[index].height);
        let Some(body) = self
            .panel
            .companion
            .as_ref()
            .and_then(|(scene, _, _)| rendering::content_input_rect(scene))
            .and_then(|body| rendering::clip_body_rect_to_surface(body, size))
        else {
            return;
        };
        let surface = &mut self.surfaces[index];
        surface.promotion_serial = surface.promotion_serial.wrapping_add(1).max(1);
        let serial = surface.promotion_serial;
        surface.promotion_state.stage_promote(serial);
        surface.layer_promoted = true;
        surface.promoted_body_origin = Some((body[0], body[1]));
        surface.promoted_body_size = Some((body[2] as u32, body[3] as u32));
        surface.layer_promotion.as_ref().unwrap().promote(
            serial,
            seat,
            button_serial,
            [
                body[0] as f64,
                body[1] as f64,
                body[2] as f64,
                body[3] as f64,
            ],
        );
        // The request and current content share this root commit, making the
        // compositor's role transition an atomic handoff of the existing buffer.
        surface.commit();
    }

    /// Prepare a hidden native target after a valid drag press on this docked
    /// panel. The active layer remains the renderer and input surface.
    fn prewarm_drag_target(&mut self) {
        if self.panel.pearl.is_some()
            || !self.pearls_on()
            || !self.panel.target
            || !self.panel.ready
            || self
                .panel
                .animations
                .active(self.started.elapsed().as_secs_f64())
            || self.panel.runtime.is_none()
            || self.panel.prewarm_attempted
            || !self
                .surfaces
                .iter()
                .any(|surface| surface.companion && surface.configured && surface.frames > 0)
        {
            return;
        }
        let Some((name, native)) = self.panel.name.as_deref().zip(
            self.options
                .pearls
                .as_ref()
                .and_then(|options| options.native.as_ref()),
        ) else {
            return;
        };
        if native.prewarm.is_none()
            || self
                .options
                .control
                .as_ref()
                .is_some_and(|control| !control.pearl_allowed(name))
            || self.slots.iter().filter(|group| group.is_pearl()).count()
                >= self
                    .options
                    .pearls
                    .as_ref()
                    .map_or(0, |options| options.max)
        {
            return;
        }
        self.panel.prewarm_attempted = true;
        if self.panel.reserved_pearl_id.is_none() {
            self.pearl_seq = self.pearl_seq.wrapping_add(1).max(1);
            self.panel.reserved_pearl_id = Some(self.pearl_seq);
        }
        if let Err(error) = self.prepare_native_pearl() {
            eprintln!("PEARL_PREWARM_ERROR {error}");
        }
    }

    /// Create the native target while the current layer remains the active
    /// renderer and input surface. The target stays transparent until release.
    fn prepare_native_pearl(&mut self) -> Result<(), String> {
        let (Some(id), Some(name), Some(native)) = (
            self.panel
                .pearl
                .map(|info| info.id)
                .or(self.panel.reserved_pearl_id),
            self.panel.name.clone(),
            self.options
                .pearls
                .as_ref()
                .and_then(|options| options.native.clone()),
        ) else {
            return Ok(());
        };
        if native.prewarm.is_none() {
            return Ok(());
        }
        let Some(anchor) = self
            .panel
            .pearl
            .map(|info| info.rect)
            .or_else(|| self.resident_body().map(|(rect, _)| rect))
        else {
            return Ok(());
        };
        let xdg = self.xdg.as_ref().ok_or("compositor has no xdg-shell")?;
        let qh = self.qh.clone();
        for i in 0..self.surfaces.len() {
            if !self.surfaces[i].companion || self.surfaces[i].native.is_some() {
                continue;
            }
            if self.surfaces[i].prepared_native.is_some() {
                continue;
            }
            let surface = self.compositor.create_surface(&qh);
            if surface.version() < 5 {
                continue;
            }
            let fractional = if self.viewporter.is_some() {
                self.fractional
                    .as_ref()
                    .map(|manager| manager.get_fractional_scale(&surface, &qh, surface.clone()))
            } else {
                None
            };
            let cpu_target = self
                .panel
                .companion
                .as_ref()
                .is_some_and(|(_, _, kind)| *kind == RendererKind::Cpu);
            let viewport = if fractional.is_some() || cpu_target {
                self.viewporter
                    .as_ref()
                    .map(|manager| manager.get_viewport(&surface, &qh, ()))
            } else {
                None
            };
            let window = xdg.create_window(
                surface,
                smithay_client_toolkit::shell::xdg::window::WindowDecorations::RequestClient,
                &qh,
            );
            window.set_title((native.title)(id, &name));
            window.set_app_id(pearl_app_id(
                self.options.pearls.as_ref().expect("pearl options checked"),
                true,
            ));
            let body = self
                .panel
                .companion
                .as_ref()
                .and_then(|(scene, _, _)| rendering::content_window_rect(scene));
            let (min_width, min_height) = body
                .map(|[_, _, w, h]| (w.max(1) as u32, h.max(1) as u32))
                .unwrap_or((
                    self.surfaces[i].width.max(1),
                    self.surfaces[i].height.max(1),
                ));
            window.set_min_size(Some((min_width, min_height)));
            window.set_max_size(Some((min_width, min_height)));
            if let Some([x, y, w, h]) = body {
                smithay_client_toolkit::shell::xdg::XdgSurface::set_window_geometry(
                    &window,
                    x.max(0) as u32,
                    y.max(0) as u32,
                    w.max(1) as u32,
                    h.max(1) as u32,
                );
            }
            window.commit();
            self.surfaces[i].prepared_native = Some(PreparedNative {
                fractional,
                viewport,
                window: Some(window),
                pool: Some(SlotPool::new(4096, &self.shm).map_err(|e| e.to_string())?),
                buffers: Vec::new(),
                snapshot: None,
                #[cfg(feature = "native-gl")]
                gl: None,
                #[cfg(feature = "native-gl")]
                gl_ready: false,
                #[cfg(feature = "native-gl")]
                gl_size: None,
                anchor,
                request: anchor,
                id,
                epoch: self.panel.epoch,
                size_generation: 1,
                source_size: (self.surfaces[i].width, self.surfaces[i].height),
                scale120: self.surfaces[i].scale120,
                configured: false,
                placed: false,
                snapshot_size_generation: 0,
                snapshot_ui_serial: 0,
                snapshot_size: (0, 0),
                snapshot_scale120: 0,
                ready_logged_generation: None,
            });
        }
        if self.pearl_watch.is_none()
            && let Some(watch) = native.watch
        {
            let sender = self
                .event_sender
                .clone()
                .ok_or("UI event channel unavailable")?;
            let notify: Box<dyn Fn(NativePearlMotion) + Send + Sync> = Box::new(move |motion| {
                let _ = sender.send(UiEvent::NativePearlMotion(motion));
            });
            self.pearl_watch = watch(notify);
        }
        Ok(())
    }
    fn promote_native_pearl(&mut self) -> Result<(), String> {
        let id = self.panel.pearl.ok_or("no pearl to promote")?.id;
        let name = self.panel.name.clone().ok_or("pearl has no view")?;
        let native = self
            .options
            .pearls
            .as_ref()
            .and_then(|p| p.native.clone())
            .ok_or("native pearl options unavailable")?;
        if let Some([_, _, w, h]) = self
            .panel
            .companion
            .as_ref()
            .and_then(|(scene, _, _)| rendering::content_window_rect(scene))
        {
            self.bound_native_pearl_body(w, h);
        }
        let xdg = self.xdg.as_ref().ok_or("compositor has no xdg-shell")?;
        let qh = self.qh.clone();
        let indices: Vec<_> = self
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.companion && s.native.is_none())
            .map(|(i, _)| i)
            .collect();
        for i in indices {
            let surface = self.compositor.create_surface(&qh);
            let fractional = if self.viewporter.is_some() {
                self.fractional
                    .as_ref()
                    .map(|m| m.get_fractional_scale(&surface, &qh, surface.clone()))
            } else {
                None
            };
            let viewport = if fractional.is_some() {
                self.viewporter
                    .as_ref()
                    .map(|m| m.get_viewport(&surface, &qh, ()))
            } else {
                None
            };
            let window = xdg.create_window(
                surface,
                smithay_client_toolkit::shell::xdg::window::WindowDecorations::RequestClient,
                &qh,
            );
            let title = (native.title)(id, &name);
            window.set_title(title);
            window.set_app_id(pearl_app_id(
                self.options.pearls.as_ref().expect("pearl options checked"),
                true,
            ));
            window.set_min_size(Some((1, 1)));
            if let Some((scene, _, _)) = &self.panel.companion
                && let Some([x, y, w, h]) = rendering::content_window_rect(scene)
            {
                smithay_client_toolkit::shell::xdg::XdgSurface::set_window_geometry(
                    &window,
                    x.max(0) as u32,
                    y.max(0) as u32,
                    w.max(1) as u32,
                    h.max(1) as u32,
                );
                window.set_min_size(Some((w.max(1) as u32, h.max(1) as u32)));
                window.set_max_size(Some((w.max(1) as u32, h.max(1) as u32)));
            }
            window.commit();
            let s = &mut self.surfaces[i];
            s.handoff = Some(Handoff {
                gate: Default::default(),
                fractional: s.fractional.take(),
                viewport: s.viewport.take(),
                pool: std::mem::replace(
                    &mut s.pool,
                    SlotPool::new(4096, &self.shm).map_err(|e| e.to_string())?,
                ),
                buffers: std::mem::take(&mut s.buffers),
                first_frame: None,
                #[cfg(feature = "native-gl")]
                first_gl_frame: false,
                #[cfg(feature = "wgpu")]
                gpu: s.gpu.take(),
                #[cfg(feature = "native-gl")]
                gl: s.gl.take(),
                decorations: s.decorations.take(),
                background: s.background.take(),
                background_size: s.background_size.take(),
                size: (s.width, s.height),
                scale120: s.scale120,
            });
            s.fractional = fractional;
            s.viewport = viewport;
            s.native = Some(window);
            s.native_configure_size = None;
            s.configured = false;
            s.redraw = true;
            s.callbacks.invalidate();
            // Idle-pool timers belong to the old wl_surface identity. They cannot
            // compact this replacement surface or clear its pending flag.
            s.shm_trim_pending = false;
            s.heap_trimmed_ui_serial = u64::MAX;
            s.previous = None;
            s.visual_damage = Default::default();
            s.presented_generation = None;
            // The old layer stays mapped. The destination first maps with a
            // transparent buffer so compositor placement cannot show a wrong pose.
        }
        if self.pearl_watch.is_none()
            && let Some(watch) = native.watch
        {
            let sender = self
                .event_sender
                .clone()
                .ok_or("UI event channel unavailable")?;
            let notify: Box<dyn Fn(NativePearlMotion) + Send + Sync> = Box::new(move |motion| {
                let _ = sender.send(UiEvent::NativePearlMotion(motion));
            });
            self.pearl_watch = watch(notify);
        }
        Ok(())
    }

    fn bound_native_pearl_body(&mut self, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let Some(info) = self.panel.pearl.filter(|info| info.kind == Kind::Pearl) else {
            return;
        };
        let monitors = self.monitors();
        let origin = self
            .surfaces
            .iter()
            .find(|s| s.companion)
            .map(|s| s.output_name.as_str());
        let Some(monitor) = placement_monitor(info.rect, origin, &monitors) else {
            return;
        };
        let rect = pearl::Rect::new(info.rect.x, info.rect.y, w as f64, h as f64);
        let rect = pearl::recover(
            Some(rect),
            (w as f64, h as f64),
            &monitor.rect,
            &self.tuning(),
        );
        self.panel.pearl = Some(Info { rect, ..info });
        if let Some(output) = self.output_named(&monitor.name) {
            self.panel.output = Some(output.clone());
            for surface in self.surfaces.iter_mut().filter(|s| s.companion) {
                surface.output = output.clone();
                surface.output_name = monitor.name.clone();
            }
            if let Some(source) = &mut self.panel.runtime
                && source.viewport(monitor.rect.w as u32, monitor.rect.h as u32)
                && let Some(sender) = &self.event_sender
            {
                let _ = sender.send(UiEvent::Panel(
                    self.panel.epoch,
                    Box::new(UiEvent::Relayout),
                ));
            }
        }
    }

    /// A restored pearl can map before its worker replaces the placeholder scene.
    /// Keep native buffer size and window geometry in step with accepted content.
    pub(super) fn sync_native_pearl_scene(&mut self) -> bool {
        if self.panel.windowed() {
            // B0521: a window lays out at its configured size, not its content's, and has no
            // reveal. B0534: its gate (`window_configure`) opens with the scene of the
            // transaction that carried its size, not with one that was already on its way.
            if let Some((scene, _, _)) = self.panel.companion.as_mut() {
                groups::at_window_origin(scene);
            }
            self.settle_motion();
            let answered = (self.panel.runtime.as_ref()).and_then(|s| Some(s.transactions()?.0));
            if let (Some(target), Some(answered)) = (self.panel.window_gate, answered)
                && groups::gate_open(target, answered)
                && !self.behind_layer()
            {
                self.panel.window_gate = None;
                self.panel.cover = None;
            }
            return false;
        }
        if !self.surfaces.iter().any(|surface| {
            surface.companion && (surface.native.is_some() || surface.prepared_native.is_some())
        }) {
            return false;
        }
        let Some((scene, _, _)) = &self.panel.companion else {
            return false;
        };
        let width = scene.bounds.w.ceil().max(1.) as u32;
        let height =
            (scene.bounds.y + scene.bounds.h + scene.slide.map_or(scene.offset.1, |s| s.open_y))
                .ceil()
                .max(1.) as u32;
        let body = rendering::content_window_rect(scene);
        let previous = self.panel.pearl.map(|info| info.rect);
        if let Some([_, _, w, h]) = body {
            self.bound_native_pearl_body(w, h);
        }
        let mut changed = previous != self.panel.pearl.map(|info| info.rect);
        for surface in self.surfaces.iter_mut().filter(|surface| {
            surface.companion && (surface.native.is_some() || surface.prepared_native.is_some())
        }) {
            let size_changed = surface.width != width || surface.height != height;
            if size_changed {
                surface.callbacks.invalidate();
                surface.width = width;
                surface.height = height;
                surface.redraw = true;
                changed = true;
            }
            if let Some(viewport) = &surface.viewport {
                viewport.set_destination(width as i32, height as i32);
            }
            if let Some(window) = surface.native.as_ref()
                && let Some([x, y, w, h]) = body
            {
                smithay_client_toolkit::shell::xdg::XdgSurface::set_window_geometry(
                    window,
                    x.max(0) as u32,
                    y.max(0) as u32,
                    w.max(1) as u32,
                    h.max(1) as u32,
                );
                window.set_min_size(Some((w.max(1) as u32, h.max(1) as u32)));
                window.set_max_size(Some((w.max(1) as u32, h.max(1) as u32)));
            }
            if let Some(prepared) = surface.prepared_native.as_mut()
                && (size_changed
                    || prepared.source_size != (width, height)
                    || self.panel.pearl.is_some_and(|info| {
                        prepared.anchor.w != info.rect.w || prepared.anchor.h != info.rect.h
                    }))
            {
                if let Some(window) = prepared.window.as_ref()
                    && let Some([x, y, w, h]) = body
                {
                    smithay_client_toolkit::shell::xdg::XdgSurface::set_window_geometry(
                        window,
                        x.max(0) as u32,
                        y.max(0) as u32,
                        w.max(1) as u32,
                        h.max(1) as u32,
                    );
                    window.set_min_size(Some((w.max(1) as u32, h.max(1) as u32)));
                    window.set_max_size(Some((w.max(1) as u32, h.max(1) as u32)));
                    window.commit();
                }
                prepared.size_generation = prepared.size_generation.wrapping_add(1);
                prepared.source_size = (width, height);
                prepared.configured = false;
                prepared.placed = false;
                prepared.snapshot = None;
                #[cfg(feature = "native-gl")]
                {
                    prepared.gl_ready = false;
                }
                prepared.snapshot_size_generation = 0;
                prepared.ready_logged_generation = None;
                if let Some(info) = self.panel.pearl {
                    prepared.anchor = pearl::Rect::new(
                        prepared.anchor.x,
                        prepared.anchor.y,
                        info.rect.w,
                        info.rect.h,
                    );
                    prepared.request = prepared.anchor;
                }
            }
        }
        changed
    }

    /// Use an accepted idle panel frame to absorb a prepared native target's
    /// natural-size update before the next user input arrives.
    pub(super) fn prewarm_native_pearl_on_idle_frame(
        &mut self,
        index: usize,
        animation_active: bool,
    ) -> bool {
        if animation_active
            || self.scrolls.is_animating()
            || self.options.animate
            || self.options.debug_continuous
            || self.panel.pearl.is_some()
            || !self.panel.target
            || !self.panel.ready
            || self.panel.runtime.is_none()
            || !self
                .surfaces
                .get(index)
                .is_some_and(|surface| surface.companion && surface.ready)
            || !self
                .surfaces
                .iter()
                .any(|surface| surface.companion && surface.prepared_native.is_some())
            || self.surfaces.iter().any(|surface| {
                surface.companion && (surface.callbacks.pending || surface.pointer_visual.is_some())
            })
        {
            return false;
        }
        self.sync_native_pearl_scene()
    }

    pub(super) fn place_native_pearl(&mut self, first: bool) {
        let (Some(info), Some(name), Some(native)) = (
            self.panel.pearl,
            self.panel.name.clone(),
            self.options.pearls.as_ref().and_then(|p| p.native.clone()),
        ) else {
            return;
        };
        if info.kind != Kind::Pearl {
            return;
        }
        if !self
            .surfaces
            .iter()
            .any(|surface| surface.companion && surface.native.is_some() && surface.configured)
        {
            return;
        }
        let initial = self.surfaces.iter().any(|s| s.handoff.is_some());
        let mut requested = false;
        for h in self.surfaces.iter_mut().filter_map(|s| s.handoff.as_mut()) {
            requested |= h.gate.request(info.rect);
        }
        if initial && !requested {
            return;
        }
        if initial {
            // A cold worker can replace its provisional size while covered.
            // Commit that complete transparent geometry before asking the
            // compositor to place it, otherwise old min/max constraints clamp it.
            let pending: Vec<_> = self
                .surfaces
                .iter()
                .enumerate()
                .filter(|(_, surface)| surface.handoff.is_some())
                .map(|(index, _)| index)
                .collect();
            for index in pending {
                if let Err(error) = self.map_native_pearl_transparent(index) {
                    eprintln!("PEARL_NATIVE_ERROR {error}");
                    self.native_pearl_placed(self.panel.epoch, info.rect, false);
                    return;
                }
            }
        }
        let title = (native.title)(info.id, &name);
        let sender = self.event_sender.clone();
        let epoch = self.panel.epoch;
        (native.place)(
            NativePearlPlacement {
                id: info.id,
                view: name,
                title,
                rect: info.rect,
                first: first || initial,
            },
            Box::new(move |success| {
                if initial && let Some(sender) = sender {
                    let _ = sender.send(UiEvent::NativePearlPlaced {
                        id: info.id,
                        epoch,
                        rect: info.rect,
                        success,
                    });
                }
            }),
        );
    }
    /// Re-anchor every surface of the swapped-in pearl and redraw it.
    fn place_pearl_surfaces(&mut self) {
        self.reposition_companions(true);
        let qh = self.qh.clone();
        let indices: Vec<_> = (0..self.surfaces.len())
            .filter(|i| self.surfaces[*i].companion)
            .collect();
        for i in indices {
            self.draw(i, &qh);
        }
    }
    /// Apply the swapped-in panel's placement; `reset` forgets cached input and
    /// keyboard state so the next frame recomputes it (a pearl focuses on click).
    fn reposition_companions(&mut self, reset: bool) {
        if let Some((scene, _, _)) = &self.panel.companion {
            for s in self
                .surfaces
                .iter()
                .filter(|s| s.companion && s.native.is_none())
            {
                self.position_panel_surface(&s.layer, &s.output, scene);
            }
        }
        for s in self.surfaces.iter_mut().filter(|s| s.companion) {
            if reset {
                s.keyboard_visible = None;
                s.input_visible = None;
                s.callbacks.invalidate();
            }
            s.commit();
        }
    }
    pub(super) fn move_pearl(&mut self, id: u32, rect: pearl::Rect) {
        self.in_slot(id, |app| {
            if let Some(info) = &mut app.panel.pearl {
                info.rect = rect;
            }
            // B0521: a lifted group is never promoted: its layer follows the drag itself.
            if app.compositor_promotion_enabled() && !app.panel.grouped() {
                return;
            }
            app.reposition_companions(false);
            if !app
                .surfaces
                .iter()
                .any(|surface| surface.prepared_native.is_some())
            {
                app.place_native_pearl(false);
            }
        });
    }
    pub(super) fn prepared_native_scale_changed(&mut self, i: usize, scale120: u32) {
        let Some(prepared) = self
            .surfaces
            .get_mut(i)
            .and_then(|surface| surface.prepared_native.as_mut())
        else {
            return;
        };
        if prepared.scale120 == scale120 {
            return;
        }
        prepared.size_generation = prepared.size_generation.wrapping_add(1);
        prepared.scale120 = scale120;
        prepared.configured = false;
        prepared.placed = false;
        prepared.snapshot = None;
        #[cfg(feature = "native-gl")]
        {
            prepared.gl_ready = false;
        }
        prepared.snapshot_size_generation = 0;
        prepared.ready_logged_generation = None;
        self.prepared_window_configure(i);
    }

    pub(super) fn native_window_configure(
        &mut self,
        window: &smithay_client_toolkit::shell::xdg::window::Window,
        configure: smithay_client_toolkit::shell::xdg::window::WindowConfigure,
    ) {
        if let Some(i) = self.surfaces.iter().position(|surface| {
            surface
                .prepared_native
                .as_ref()
                .is_some_and(|prepared| prepared.window.as_ref() == Some(window))
        }) {
            self.prepared_window_configure(i);
            return;
        }
        let Some(i) = self
            .surfaces
            .iter()
            .position(|s| s.native.as_ref() == Some(window))
        else {
            return;
        };
        if self.panel.windowed() {
            return self.window_configure(i, configure);
        }
        let first = !self.surfaces[i].configured;
        let configured_width = configure
            .new_size
            .0
            .map_or(self.surfaces[i].width.max(1), |v| v.get());
        let configured_height = configure
            .new_size
            .1
            .map_or(self.surfaces[i].height.max(1), |v| v.get());
        let resized =
            self.surfaces[i].native_configure_size != Some((configured_width, configured_height));
        let surface = &mut self.surfaces[i];
        surface.configured = true;
        surface.native_configure_size = Some((configured_width, configured_height));
        surface.redraw = true;
        let content_changed = self.sync_native_pearl_scene();
        if first || (content_changed && self.surfaces[i].handoff.is_some()) {
            self.place_native_pearl(true);
        } else if resized {
            self.save_pearls();
        }
        let qh = self.qh.clone();
        self.draw(i, &qh);
    }

    fn prepared_window_configure(&mut self, i: usize) {
        let s = &mut self.surfaces[i];
        let Some(prepared) = s.prepared_native.as_mut() else {
            return;
        };
        if prepared.configured
            && prepared.source_size == (s.width, s.height)
            && prepared.scale120 == s.scale120
        {
            return;
        }
        let snapshot_current = prepared.snapshot_key().is_some()
            && prepared.snapshot_size_generation == prepared.size_generation
            && prepared.snapshot_size == (s.width, s.height)
            && prepared.snapshot_scale120 == s.scale120
            && prepared.snapshot_ui_serial == s.ui_serial;
        let Some(window) = prepared.window.as_ref() else {
            return;
        };
        let surface = window.wl_surface().clone();
        let (buffer_width, buffer_height) = if prepared.viewport.is_some() {
            (1, 1)
        } else {
            (s.width as i32, s.height as i32)
        };
        let scale120 = if prepared.viewport.is_some() {
            120
        } else {
            prepared.scale120
        };
        let (w, h, stride, _) =
            match buffer_dimensions(buffer_width as u32, buffer_height as u32, scale120) {
                Ok(dimensions) => dimensions,
                Err(error) => {
                    eprintln!("PEARL_PREWARM_ERROR {error}");
                    return;
                }
            };
        let Some(pool) = prepared.pool.as_mut() else {
            eprintln!("PEARL_PREWARM_ERROR bootstrap pool is unavailable");
            return;
        };
        let Ok((buffer, canvas)) = pool.create_buffer(w, h, stride, wl_shm::Format::Argb8888)
        else {
            eprintln!("PEARL_PREWARM_ERROR transparent bootstrap allocation failed");
            return;
        };
        canvas.fill(0);
        let Ok(empty) = Region::new(&self.compositor) else {
            eprintln!("PEARL_PREWARM_ERROR input region allocation failed");
            return;
        };
        surface.set_input_region(Some(empty.wl_region()));
        surface.set_opaque_region(None);
        if let Some(viewport) = &prepared.viewport {
            surface.set_buffer_scale(1);
            viewport.set_source(-1.0, -1.0, -1.0, -1.0);
            viewport.set_destination(s.width as i32, s.height as i32);
        } else {
            surface.set_buffer_scale((prepared.scale120 / 120) as i32);
        }
        if let Err(error) = buffer.attach_to(&surface) {
            eprintln!("PEARL_PREWARM_ERROR {error}");
            return;
        }
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        prepared.buffers.push(Reusable {
            buffer,
            pending: Vec::new(),
            painted: false,
        });
        prepared.source_size = (s.width, s.height);
        prepared.configured = true;
        prepared.placed = false;
        if !snapshot_current {
            prepared.snapshot = None;
            #[cfg(feature = "native-gl")]
            {
                prepared.gl_ready = false;
            }
        }
        if let Some(info) = self.panel.pearl {
            prepared.anchor = pearl::Rect::new(
                prepared.anchor.x,
                prepared.anchor.y,
                info.rect.w,
                info.rect.h,
            );
            prepared.request = prepared.anchor;
        }
        self.place_prepared_native(i);
        #[cfg(feature = "native-gl")]
        if self.surfaces[i].gl.is_some() {
            self.surfaces[i].redraw = true;
            self.draw(i, &self.qh.clone());
        }
    }

    fn place_prepared_native(&mut self, i: usize) {
        let (Some(name), Some(native), Some(prepared)) = (
            self.panel.name.clone(),
            self.options
                .pearls
                .as_ref()
                .and_then(|options| options.native.clone()),
            self.surfaces
                .get(i)
                .and_then(|surface| surface.prepared_native.as_ref()),
        ) else {
            return;
        };
        if !prepared.configured {
            return;
        }
        let id = prepared.id;
        let rect = prepared.request;
        let epoch = prepared.epoch;
        let generation = prepared.size_generation;
        let sender = self.event_sender.clone();
        let Some(prewarm) = native.prewarm else {
            return;
        };
        prewarm(
            NativePearlPlacement {
                id,
                view: name.clone(),
                title: (native.title)(id, &name),
                rect,
                first: true,
            },
            Box::new(move |anchor| {
                if let Some(sender) = sender {
                    let _ = sender.send(UiEvent::NativePearlPrewarmed {
                        id,
                        epoch,
                        generation,
                        rect,
                        anchor,
                    });
                }
            }),
        );
    }

    pub(super) fn native_pearl_prewarmed(
        &mut self,
        id: u32,
        epoch: u64,
        generation: u64,
        rect: pearl::Rect,
        anchor: Option<pearl::Rect>,
    ) {
        if self.panel.epoch != epoch {
            return;
        }
        let index = self.surfaces.iter_mut().position(|surface| {
            let Some(prepared) = surface.prepared_native.as_mut() else {
                return false;
            };
            if prepared.id != id
                || prepared.epoch != epoch
                || prepared.size_generation != generation
                || prepared.request != rect
                || !prepared.configured
            {
                return false;
            }
            if let Some(anchor) = anchor {
                prepared.anchor = anchor;
                prepared.placed = true;
            }
            true
        });
        let Some(index) = index else {
            return;
        };
        if anchor.is_none() {
            for surface in &mut self.surfaces {
                if surface.prepared_native.as_ref().is_some_and(|prepared| {
                    prepared.epoch == epoch && prepared.size_generation == generation
                }) {
                    surface.prepared_native = None;
                }
            }
            self.release_pearl_watch_if_idle();
            eprintln!("PEARL_PREWARM_FAILED; release will use covered fallback");
        } else {
            self.log_prepared_native_ready(index);
        }
    }

    pub(super) fn log_prepared_native_ready(&mut self, i: usize) {
        let id = self.panel.pearl.map_or(0, |info| info.id);
        let Some(surface) = self.surfaces.get_mut(i) else {
            return;
        };
        let Some(prepared) = surface.prepared_native.as_mut() else {
            return;
        };
        let snapshot = prepared.snapshot_key();
        let current = policy::PreparedFrameKey {
            generation: prepared.size_generation,
            ui_serial: surface.ui_serial,
            size: (surface.width, surface.height),
            scale120: surface.scale120,
        };
        if prepared.placed
            && policy::prepared_frame_ready(prepared.configured, prepared.placed, snapshot, current)
            && prepared.ready_logged_generation != Some(prepared.size_generation)
        {
            prepared.ready_logged_generation = Some(prepared.size_generation);
            bead_core::vprintln!(
                "PEARL_PREWARM_READY id={} epoch={} generation={} ui_serial={} monotonic_ns={}",
                id,
                prepared.epoch,
                prepared.size_generation,
                surface.ui_serial,
                bead_core::profile::monotonic_ns()
            );
        }
    }

    pub(super) fn cancel_prepared_native(&mut self) {
        for surface in &mut self.surfaces {
            surface.prepared_native = None;
        }
        self.release_pearl_watch_if_idle();
    }

    pub(super) fn cancel_prepared_window(
        &mut self,
        window: &smithay_client_toolkit::shell::xdg::window::Window,
    ) -> bool {
        let id = self.surfaces.iter().find_map(|surface| {
            surface
                .prepared_native
                .as_ref()
                .filter(|prepared| prepared.window.as_ref() == Some(window))
                .map(|prepared| prepared.id)
        });
        let Some(id) = id else {
            return false;
        };
        for surface in &mut self.surfaces {
            if surface
                .prepared_native
                .as_ref()
                .is_some_and(|prepared| prepared.id == id)
            {
                surface.prepared_native = None;
            }
        }
        if self.panel.pearl.is_none() && self.panel.reserved_pearl_id == Some(id) {
            self.panel.reserved_pearl_id = None;
            self.panel.prewarm_attempted = true;
        }
        self.release_pearl_watch_if_idle();
        true
    }

    fn activate_prepared_native(&mut self, rect: pearl::Rect) -> bool {
        let Some(native) = self.options.pearls.as_ref().and_then(|p| p.native.as_ref()) else {
            return false;
        };
        if native.prewarm.is_none() {
            return false;
        }
        let expected_id = self
            .panel
            .pearl
            .map(|info| info.id)
            .or(self.panel.reserved_pearl_id);
        let indices: Vec<_> = self
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, surface)| surface.companion)
            .map(|(index, _)| index)
            .collect();
        let monitors = self.monitors();
        if expected_id.is_none()
            || indices.is_empty()
            || indices.iter().any(|&i| {
                let surface = &self.surfaces[i];
                let Some(prepared) = surface.prepared_native.as_ref() else {
                    return true;
                };
                if Some(prepared.id) != expected_id
                    || !same_output(prepared.anchor, rect, &monitors)
                {
                    return true;
                }
                #[cfg(feature = "native-gl")]
                let gl_extent_matches = !prepared.gl_ready
                    || buffer_dimensions(surface.width, surface.height, surface.scale120)
                        .is_ok_and(|(width, height, _, _)| {
                            prepared.gl_size == Some((width as u32, height as u32))
                        });
                #[cfg(not(feature = "native-gl"))]
                let gl_extent_matches = true;
                prepared
                    .window
                    .as_ref()
                    .is_none_or(|window| window.wl_surface().version() < 5)
                    || !gl_extent_matches
                    || !policy::prepared_frame_ready(
                        prepared.configured,
                        prepared.placed,
                        prepared.snapshot_key(),
                        policy::PreparedFrameKey {
                            generation: prepared.size_generation,
                            ui_serial: surface.ui_serial,
                            size: (surface.width, surface.height),
                            scale120: surface.scale120,
                        },
                    )
                    || prepared.source_size != (surface.width, surface.height)
            })
        {
            return false;
        }
        if let Some(info) = &mut self.panel.pearl {
            info.rect = rect;
        }
        for i in indices {
            let s = &mut self.surfaces[i];
            let mut prepared = s.prepared_native.take().unwrap();
            let window = prepared.window.as_ref().unwrap();
            window.set_app_id(pearl_app_id(
                self.options.pearls.as_ref().expect("pearl options checked"),
                false,
            ));
            let surface = window.wl_surface().clone();
            surface.set_opaque_region(None);
            let dx = (rect.x - prepared.anchor.x).round() as i32;
            let dy = (rect.y - prepared.anchor.y).round() as i32;
            surface.offset(dx, dy);
            if let Some([x, y, w, h]) = s.input_rect.filter(|_| s.input_visible == Some(true)) {
                if let Ok(region) = Region::new(&self.compositor) {
                    if w > 0 && h > 0 {
                        region.add(x, y, w, h);
                    }
                    surface.set_input_region(Some(region.wl_region()));
                }
            } else if let Ok(empty) = Region::new(&self.compositor) {
                surface.set_input_region(Some(empty.wl_region()));
            }
            if let Some(viewport) = &prepared.viewport {
                viewport.set_source(-1.0, -1.0, -1.0, -1.0);
                viewport.set_destination(s.width as i32, s.height as i32);
            }
            let snapshot = prepared.snapshot.take();
            let bootstrap_pool = prepared.pool.take().unwrap();
            let bootstrap_buffers = std::mem::take(&mut prepared.buffers);
            #[cfg(feature = "native-gl")]
            let use_gl = prepared.gl_ready;
            #[cfg(not(feature = "native-gl"))]
            let use_gl = false;
            let (cover_pool, cover_buffers) = if use_gl {
                // A prepared EGL backbuffer needs no source SHM residency.
                // Preserve that pool only for the CPU alias handoff.
                s.geometry = (0, 0);
                (
                    std::mem::replace(&mut s.pool, bootstrap_pool),
                    std::mem::replace(&mut s.buffers, bootstrap_buffers),
                )
            } else {
                (bootstrap_pool, bootstrap_buffers)
            };
            let mut handoff = Handoff {
                gate: Default::default(),
                fractional: s.fractional.take(),
                viewport: s.viewport.take(),
                pool: cover_pool,
                buffers: cover_buffers,
                first_frame: snapshot,
                #[cfg(feature = "native-gl")]
                first_gl_frame: prepared.gl_ready,
                #[cfg(feature = "wgpu")]
                gpu: s.gpu.take(),
                #[cfg(feature = "native-gl")]
                gl: s.gl.take(),
                decorations: s.decorations.take(),
                background: s.background.take(),
                background_size: s.background_size.take(),
                size: (s.width, s.height),
                scale120: s.scale120,
            };
            let _ = handoff.gate.request(rect);
            handoff.gate.placed(rect);
            s.fractional = prepared.fractional.take();
            s.viewport = prepared.viewport.take();
            s.native = prepared.window.take();
            #[cfg(feature = "native-gl")]
            {
                s.gl = prepared.gl.take();
            }
            s.native_configure_size = Some((s.width, s.height));
            s.configured = true;
            s.callbacks.invalidate();
            s.callbacks.pending = false;
            // The native target received the source's current input region above.
            // Keep the cache so the first-frame fast path does not expose a full window.
            s.redraw = true;
            s.handoff = Some(handoff);
            drop(prepared);
        }
        let qh = self.qh.clone();
        for i in 0..self.surfaces.len() {
            if self.surfaces[i].companion && self.surfaces[i].handoff.is_some() {
                self.draw(i, &qh);
            }
        }
        true
    }

    fn map_native_pearl_transparent(&mut self, i: usize) -> Result<(), Box<dyn Error>> {
        let s = &mut self.surfaces[i];
        let surface = s.wl_surface().clone();
        let (w, h, stride, _) = buffer_dimensions(s.width, s.height, s.scale120)?;
        let (buffer, canvas) = s
            .pool
            .create_buffer(w, h, stride, wl_shm::Format::Argb8888)?;
        canvas.fill(0);
        let empty = Region::new(&self.compositor)?;
        surface.set_input_region(Some(empty.wl_region()));
        s.layer
            .wl_surface()
            .set_input_region(Some(empty.wl_region()));
        s.layer.commit();
        if let Some(viewport) = &s.viewport {
            surface.set_buffer_scale(1);
            viewport.set_destination(s.width as i32, s.height as i32);
        } else {
            surface.set_buffer_scale((s.scale120 / 120) as i32);
        }
        buffer.attach_to(&surface)?;
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        s.buffers.push(Reusable {
            buffer,
            pending: vec![],
            painted: false,
        });
        // Its current transparent slot is compositor-owned until replaced. The
        // first content draw needs a fresh reusable pool, even at the same size.
        s.geometry = (0, 0);
        Ok(())
    }

    pub(super) fn native_pearl_placed(&mut self, epoch: u64, rect: pearl::Rect, success: bool) {
        if self.panel.epoch != epoch {
            return;
        }
        let Some(i) = self
            .surfaces
            .iter()
            .position(|s| s.handoff.as_ref().is_some_and(|h| h.gate.accepts(rect)))
        else {
            return;
        };
        if !success {
            // The cover never went away. Restore its resources and keep the
            // dropped layer usable when the adapter cannot place a native window.
            let s = &mut self.surfaces[i];
            let mut h = s.handoff.take().unwrap();
            #[cfg(feature = "wgpu")]
            {
                std::mem::swap(&mut s.gpu, &mut h.gpu);
                drop(h.gpu.take());
            }
            #[cfg(feature = "native-gl")]
            {
                std::mem::swap(&mut s.gl, &mut h.gl);
                drop(h.gl.take());
            }
            s.native = None;
            if let Some(f) = s.fractional.take() {
                f.destroy();
            }
            if let Some(v) = s.viewport.take() {
                v.destroy();
            }
            s.fractional = h.fractional.take();
            s.viewport = h.viewport.take();
            std::mem::swap(&mut s.pool, &mut h.pool);
            std::mem::swap(&mut s.buffers, &mut h.buffers);
            s.decorations = h.decorations.take();
            s.background = h.background.take();
            s.background_size = h.background_size;
            (s.width, s.height) = h.size;
            s.scale120 = h.scale120;
            s.native_configure_size = None;
            s.callbacks.invalidate();
            s.previous = None;
            s.visual_damage = Default::default();
            s.input_visible = None;
            s.keyboard_visible = None;
            s.redraw = true;
            eprintln!("PEARL_HANDOFF_FAILED source retained");
        } else {
            if self.panel.pearl.is_some_and(|info| info.rect != rect) {
                self.place_native_pearl(true);
                return;
            }
            self.surfaces[i].handoff.as_mut().unwrap().gate.placed(rect);
            // Placed: the next draw commits the first content with the visible app id.
            if let Some(window) = &self.surfaces[i].native {
                window.set_app_id(pearl_app_id(
                    self.options.pearls.as_ref().expect("pearl options checked"),
                    false,
                ));
            }
            self.surfaces[i].input_visible = None;
            self.surfaces[i].redraw = true;
        }
        let qh = self.qh.clone();
        self.draw(i, &qh);
    }

    pub(super) fn retire_native_cover(&mut self, i: usize, committed: bool) {
        let s = &mut self.surfaces[i];
        let retire = s
            .handoff
            .as_mut()
            .is_some_and(|handoff| handoff.gate.finish_frame(committed));
        if retire {
            s.unmap_layer();
            // Submit the covered swap before allocator/driver retirement work.
            let _ = self.conn.flush();
            let mut handoff = s.handoff.take().unwrap();
            let backend = if handoff.first_frame.is_some() {
                "shm"
            } else {
                "rendered"
            };
            #[cfg(feature = "native-gl")]
            let backend = if handoff.first_gl_frame {
                "gl"
            } else {
                backend
            };
            if let Some(buffer) = handoff.first_frame.take() {
                // The first native frame aliases the active source SlotPool. Keep
                // its distinct wl_buffer in the active vector until compositor release.
                s.buffers.push(Reusable {
                    buffer,
                    pending: Vec::new(),
                    painted: true,
                });
            }
            bead_core::vprintln!(
                "PEARL_HANDOFF_COMMITTED id={} rect={:?} monotonic_ns={} backend={}",
                self.panel.pearl.map_or(0, |info| info.id),
                self.panel.pearl.map(|info| info.rect),
                bead_core::profile::monotonic_ns(),
                backend
            );
            drop(handoff);
        }
    }
    pub(super) fn native_pearl_motion(&mut self, motion: NativePearlMotion) {
        if self.slot_of_id(motion.id).is_none() {
            return;
        }
        let outcome = self.in_slot(motion.id, |app| app.native_pearl_motion_in_slot(&motion));
        if let Some(Some(Outcome::Dock { screen })) = outcome {
            if let Err(error) = self.dock_pearl(motion.id, Some(&screen)) {
                eprintln!("PEARL_DOCK_ERROR id={} {error}", motion.id);
            }
        } else if !motion.moving {
            self.save_pearls();
            self.release_pearl_watch_if_idle();
        }
    }
    fn native_pearl_motion_in_slot(&mut self, motion: &NativePearlMotion) -> Option<Outcome> {
        let mut info = self.panel.pearl?;
        if info.kind != Kind::Pearl {
            return None;
        }
        if let Some(rect) = motion.rect {
            info.rect = rect;
            self.panel.pearl = Some(info);
        }
        let monitors = self.monitors();
        if motion.moving {
            if let Some(monitor) = motion
                .output
                .as_deref()
                .and_then(|name| monitors.iter().find(|m| m.name == name))
                .or_else(|| {
                    monitors
                        .iter()
                        .find(|m| m.rect.contains(info.rect.centre()))
                })
            {
                let center = info.rect.centre();
                let point = Point {
                    x: center
                        .x
                        .clamp(monitor.rect.x, monitor.rect.x + monitor.rect.w - 1. / 256.),
                    y: center
                        .y
                        .clamp(monitor.rect.y, monitor.rect.y + monitor.rect.h - 1. / 256.),
                };
                let mut drag = Drag::begin(
                    Source::Pearl,
                    self.resident_edge(),
                    &monitor.name,
                    info.rect,
                    point,
                    &monitors,
                    &self.tuning(),
                );
                drag.ready = true;
                drag.magnet = None;
                self.update_guides(&drag, &monitors);
            }
            return None;
        }
        self.end_guides();
        motion.rect?;
        let center = info.rect.centre();
        let monitor = motion
            .output
            .as_deref()
            .and_then(|name| monitors.iter().find(|m| m.name == name))
            .or_else(|| monitors.iter().find(|m| m.rect.contains(center)))
            .or_else(|| monitors.first());
        let Some(monitor) = monitor else {
            return Some(Outcome::Moved { rect: info.rect });
        };
        if let Some(output) = self.output_named(&monitor.name) {
            self.panel.output = Some(output.clone());
            for surface in self.surfaces.iter_mut().filter(|s| s.companion) {
                surface.output = output.clone();
                surface.output_name = monitor.name.clone();
            }
        }
        let point = Point {
            x: center
                .x
                .clamp(monitor.rect.x, monitor.rect.x + monitor.rect.w - 1. / 256.),
            y: center
                .y
                .clamp(monitor.rect.y, monitor.rect.y + monitor.rect.h - 1. / 256.),
        };
        let mut drag = Drag::begin(
            Source::Pearl,
            self.resident_edge(),
            &monitor.name,
            info.rect,
            point,
            &monitors,
            &self.tuning(),
        );
        drag.ready = true;
        Some(drag.release())
    }
    fn slot_of_id(&self, id: u32) -> Option<usize> {
        self.slots.iter().position(|group| group.id() == Some(id))
    }
    fn release_pearl_watch_if_idle(&mut self) {
        if !self
            .surfaces
            .iter()
            .any(|s| s.native.is_some() || s.prepared_native.is_some())
            && !self.slots.iter().any(|g| {
                g.surfaces
                    .iter()
                    .any(|s| s.native.is_some() || s.prepared_native.is_some())
            })
        {
            self.pearl_watch = None;
        }
    }
    /// Dock a pearl to the edge of `output` (its own when none).
    pub(super) fn dock_pearl(&mut self, id: u32, output: Option<&str>) -> Result<(), String> {
        if self.pending_promotion_dock.is_some() {
            return Err("a compositor dock request is already pending".into());
        }
        let stage = self
            .in_slot(id, |app| {
                let Some(surface) = app.surfaces.iter_mut().find(|surface| {
                    surface.companion && surface.layer_promoted && surface.layer_promotion.is_some()
                }) else {
                    return layer_promote::DockStage::Rejected;
                };
                surface.promotion_serial = surface.promotion_serial.wrapping_add(1).max(1);
                let stage = surface.promotion_state.stage_dock(surface.promotion_serial);
                if stage == layer_promote::DockStage::SendNow {
                    surface
                        .layer_promotion
                        .as_ref()
                        .unwrap()
                        .dock(surface.promotion_serial);
                    surface.commit();
                }
                stage
            })
            .unwrap_or(layer_promote::DockStage::Rejected);
        if stage != layer_promote::DockStage::Rejected {
            self.pending_promotion_dock = Some((id, output.map(str::to_owned)));
            return Ok(());
        }
        self.dock_pearl_local(id, output, false)
    }

    pub(super) fn dock_pearl_local(
        &mut self,
        id: u32,
        output: Option<&str>,
        preserve_surface: bool,
    ) -> Result<(), String> {
        self.in_slot(id, |app| app.clear_promotion_pending());
        if self
            .pending_promotion_dock
            .as_ref()
            .is_some_and(|(pending, _)| *pending == id)
        {
            self.pending_promotion_dock = None;
        }
        let at = self
            .slots
            .iter()
            .position(|g| g.id() == Some(id) && g.is_pearl())
            .ok_or("no such pearl")?;
        let dropped = self.slots[at]
            .panel
            .pearl
            .filter(|info| info.kind == Kind::Pearl)
            .map(|info| info.rect);
        let promoted_output = self.slots[at]
            .surfaces
            .iter()
            .find(|surface| surface.companion && surface.layer_promoted)
            .map(|surface| surface.output_name.clone());
        let target = output
            .and_then(|n| self.output_named(n))
            .or_else(|| {
                promoted_output
                    .as_deref()
                    .and_then(|name| self.output_named(name))
            })
            .or_else(|| self.slots[at].surfaces.first().map(|s| s.output.clone()))
            .or_else(|| Some(self.slots[at].shelved.as_ref()?.0.clone())) // B0547: hidden
            .ok_or("no output to dock to")?;
        let mut g = self.slots.remove(at);
        // One docked panel at a time: whatever is open yields at once.
        if self.panel.runtime.is_some() {
            self.release_panel_for_handoff();
        }
        self.swap_group(&mut g);
        self.cancel_prepared_native();
        self.panel.reserved_pearl_id = None;
        self.panel.prewarm_attempted = false;
        drop(g);
        self.panel.pearl = None;
        let spec = self.panel.spec.clone().ok_or("pearl lost its view")?;
        self.panel.target = true;
        self.panel.center = None;
        self.panel.dock_transition = (!preserve_surface)
            .then_some(dropped)
            .flatten()
            .map(|from| DockTransition {
                from,
                animation_id: format!("bead.pearl.dock.{id}"),
                started: false,
            });
        let moved = self.panel.output.as_ref() != Some(&target);
        // Native EGL/wgpu resources must retire before their xdg role. A fresh
        // layer surface also receives fresh idle timers and fractional state.
        let native = self
            .surfaces
            .iter()
            .any(|s| s.companion && s.native.is_some());
        if (moved || native || (spec.keyboard_focus && self.panel.dismiss.is_none()))
            && !preserve_surface
        {
            drop(self.panel.dismiss.take());
            let (cover, primary) = self.surfaces.drain(..).partition(|s| s.companion);
            self.surfaces = primary;
            self.panel.cover = Some((self.panel.ui_serial.wrapping_add(1), cover));
            self.panel.output = Some(target.clone());
            if spec.keyboard_focus {
                self.create_dismiss(&target);
            }
            let qh = self.qh.clone();
            self.add_output(&qh, target.clone());
        }
        if preserve_surface && spec.keyboard_focus && self.panel.dismiss.is_none() {
            self.create_dismiss(&target);
        }
        if preserve_surface {
            self.panel.output = Some(target.clone());
            let output_name = self
                .output
                .info(&target)
                .and_then(|info| info.name)
                .unwrap_or_default();
            for surface in self.surfaces.iter_mut().filter(|surface| surface.companion) {
                surface.output = target.clone();
                surface.output_name = output_name.clone();
            }
        }
        self.panel_ui(UiEvent::PanelDetached(false));
        self.panel_ui(UiEvent::PanelVisibility(true));
        if preserve_surface
            && let Some((width, height)) = self
                .surfaces
                .iter()
                .find(|surface| surface.companion)
                .map(|surface| {
                    policy::panel_viewport_from_output(
                        self.output
                            .info(&surface.output)
                            .and_then(|info| info.logical_size),
                        (surface.width, surface.height),
                    )
                })
            && self
                .panel
                .runtime
                .as_mut()
                .is_some_and(|source| source.viewport(width, height))
        {
            self.panel_ui(UiEvent::Relayout);
        }
        self.reposition_companions(true);
        self.sync_all_decorations()?;
        self.save_pearls();
        self.release_pearl_watch_if_idle();
        self.stop_app_if_idle();
        println!("PEARL_DOCKED id={id}");
        Ok(())
    }
    pub(super) fn close_pearl(&mut self, id: u32) -> Result<(), String> {
        self.in_slot(id, |app| app.clear_promotion_pending());
        if self
            .pending_promotion_dock
            .as_ref()
            .is_some_and(|(pending, _)| *pending == id)
        {
            self.pending_promotion_dock = None;
        }
        if self.gesture.as_ref().is_some_and(|g| g.lifted == Some(id)) {
            self.gesture = None;
            self.end_guides();
        }
        // B0521: a window's close request parks its group; a pearl simply goes.
        let close = |app: &mut App| match app.panel.windowed() {
            true => app.park_here(),
            false => app.release_panel(),
        };
        self.in_slot(id, close).ok_or("no such pearl")?;
        // Opening a panel wakes the primary view; `release_panel` leaves that to the
        // last panel out, which for a pearl can only be known here.
        self.save_pearls();
        self.release_pearl_watch_if_idle();
        Ok(())
    }
    /// Close every open pearl and forget entries for absent outputs as well.
    pub(super) fn reset_pearls(&mut self) {
        if let Some(gesture) = self.gesture.take() {
            // B0521: a lifted app group is no pearl: it goes home.
            if let Some(id) = gesture.lifted.filter(|id| self.lifted(*id)) {
                let _ = self.in_slot(id, |app| app.drop_lifted(false));
            }
            self.on_surface(&gesture.surface, |app| {
                app.cancel_prepared_native();
                app.panel.reserved_pearl_id = None;
                app.panel.prewarm_attempted = false;
            });
        }
        self.end_guides();
        self.pending_pearls.clear();
        let ids: Vec<_> = self
            .slots
            .iter()
            .filter(|g| g.is_pearl())
            .filter_map(Group::id)
            .collect();
        for id in ids {
            let _ = self.close_pearl(id);
        }
        self.save_pearls();
    }
    pub(super) fn pearl_listing(&self) -> serde_json::Value {
        serde_json::json!(
            self.slots
                .iter()
                .filter(|g| g.is_pearl())
                .filter_map(|g| {
                    let i = g.panel.pearl?;
                    Some(serde_json::json!({
                        "id": i.id,
                        "view": g.panel.name,
                        "output": g.output_name(),
                        "rect": [i.rect.x, i.rect.y, i.rect.w, i.rect.h],
                    }))
                })
                .collect::<Vec<_>>()
        )
    }

    // ---- persistence ---------------------------------------------------------

    pub(super) fn schedule_pearl_save(&mut self) {
        if (self.options.pearls.as_ref()).is_none_or(|p| p.store.is_none()) {
            return;
        }
        let now = Instant::now();
        if let Some((_, last)) = &mut self.pearl_save_pending {
            *last = now;
            return;
        }
        self.pearl_save_pending = Some((now, now));
        if let Err(error) = self.loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(300)),
            |_, _, app| {
                let due = (app.pearl_save_pending).map(|(first, last)| pearl_save_due(first, last));
                if let Some(wait) = due.map(|due| due.saturating_duration_since(Instant::now()))
                    && !wait.is_zero()
                {
                    return TimeoutAction::ToDuration(wait);
                }
                app.pearl_save_pending = None;
                app.save_pearls();
                TimeoutAction::Drop
            },
        ) {
            self.pearl_save_pending = None;
            eprintln!("PEARL_SAVE_ERROR {error}");
        }
    }

    pub(super) fn save_pearls(&mut self) {
        let Some(path) = self.options.pearls.as_ref().and_then(|p| p.store.clone()) else {
            return;
        };
        let mut layout = pearl::Layout::default();
        // Pearls whose output has not appeared yet are kept, not forgotten.
        layout.windows.extend(self.pending_pearls.iter().cloned());
        let pearls = (self.slots.iter())
            .filter_map(|g| pearl_entry(&g.panel, g.output_name().unwrap_or_default()));
        layout.windows.extend(pearls);
        // Configure callbacks can save while their slot is swapped in. Include
        // that live group as well, otherwise resizing forgets the current pearl.
        if let (Some(info), Some(name), Some(source)) = (
            self.panel.pearl.filter(|info| info.kind == Kind::Pearl),
            self.panel.name.as_ref(),
            self.panel.runtime.as_ref(),
        ) {
            layout.windows.push(pearl::Entry {
                kind: name.clone(),
                origin: self
                    .surfaces
                    .iter()
                    .find(|s| s.companion)
                    .map(|s| s.output_name.clone())
                    .unwrap_or_default(),
                initial: source.saved_state(),
                placement: Some(pearl::Placement::exact(info.rect)),
            });
        }
        let groups = self.slots.iter().map(|g| &g.panel);
        let windows = groups
            .chain([&self.panel])
            .filter_map(|p| self.window_entry(p));
        layout.windows.extend(windows.collect::<Vec<_>>());
        if self.pearl_saved.as_ref() == Some(&layout) {
            return;
        }
        // Deliver the covered frame transaction before synchronous persistence.
        // In particular, fsync must not keep a released native frame client-side.
        let _ = self.conn.flush();
        let _store_profile = bead_core::profile::Span::new("pearl_store");
        if let Err(error) = layout.save(&path) {
            eprintln!("PEARL_SAVE_ERROR {error}");
        } else {
            self.pearl_saved = Some(layout);
        }
    }
    pub(super) fn load_pearls(&mut self) {
        if let Some(path) = self.options.pearls.as_ref().and_then(|p| p.store.clone()) {
            self.pending_pearls = pearl::Layout::load(&path).windows;
        }
        if self.pending_pearls.is_empty() {
            return;
        }
        // B0533: a window whose output never came back takes another once the start settled,
        // counted from here (the loop is about to hear the outputs), not from the host's start.
        let timer = Timer::from_duration(groups::RESTORE_SETTLE);
        let armed = self.loop_handle.insert_source(timer, |_, _, app| {
            app.restore_settled = true;
            app.restore_pearls();
            TimeoutAction::Drop
        });
        if let Err(error) = armed {
            eprintln!("PEARL_RESTORE_ERROR {error}");
        }
    }
    /// Open the remembered pearls of every output that is now ready.
    pub(super) fn restore_pearls(&mut self) {
        if self.pending_pearls.is_empty() {
            return;
        }
        let ready: Vec<String> = self.monitors().into_iter().map(|m| m.name).collect();
        let pearls = self.pearls_on();
        let (settled, hidden, xdg) = (self.restore_settled, self.hidden, self.xdg_pearls());
        let restore = |app: &App, view: &str| {
            let panels = app.options.panels.as_ref();
            groups::restore_as(panels.and_then(|p| Some(p.resolve(Some(view)).ok()?.1)))
        };
        // B0533: a window waits for its own output until the start has settled (the compositor
        // places it, but it docks back there); a pearl waits for its own, and for pearls on.
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_pearls)
            .into_iter()
            .partition(|e| {
                let own = ready.contains(&e.origin);
                let restore = restore(self, &e.kind);
                (pearls || restore != Restore::Pearl)
                    && (!hidden || groups::restores_hidden(restore, xdg))
                    && groups::restores_now(restore, own, !ready.is_empty(), settled)
            });
        self.pending_pearls = later;
        for entry in now {
            match restore(self, &entry.kind) {
                Restore::Window => {
                    self.restore_window(&entry, &ready);
                    continue;
                }
                Restore::Skip => {
                    eprintln!("PEARL_RESTORE_ERROR view={} not restorable", entry.kind);
                    continue;
                }
                Restore::Pearl => {}
            }
            let rect = entry.placement.map(|p| p.rect());
            let origin = Some(entry.origin.as_str());
            if let Err(error) = self.open_pearl(&entry.kind, origin, rect, Some(entry.initial)) {
                eprintln!("PEARL_RESTORE_ERROR view={} {error}", entry.kind);
            }
        }
    }
    /// B0533: a remembered window form opens as a fresh `window <view>` does, on its output or,
    /// when that is gone, the one a fresh open takes; then the view gets its state back.
    fn restore_window(&mut self, entry: &pearl::Entry, ready: &[String]) {
        let preferred = self.invocation_output(None);
        let output = groups::dock_output(Some(&entry.origin), preferred.as_ref(), ready);
        let (view, style) = (Some(entry.kind.as_str()), self.options.form_style);
        let opened = self.in_view(view, true, |app| {
            app.move_form("window", view, output.as_deref(), style)?;
            drop(app.hold_closed(view)); // B0552: the window decides for a group a hide closed
            app.panel_ui(UiEvent::Restore(entry.initial.clone()));
            if output.as_ref() != Some(&entry.origin) {
                app.panel.home = Some(entry.origin.clone()); // its own output, not the fallback
            }
            // B0547: the form's save ran before the Restore; this one has its state.
            app.save_pearls();
            Ok::<_, String>(())
        });
        if let Some(Err(error)) = opened {
            eprintln!("PEARL_RESTORE_ERROR view={} {error}", entry.kind);
        }
    }
    /// Open `view` straight into a pearl (no docked flash of the panel itself).
    pub(super) fn open_pearl(
        &mut self,
        view: &str,
        output: Option<&str>,
        rect: Option<pearl::Rect>,
        initial: Option<serde_json::Value>,
    ) -> Result<u32, String> {
        if !self.pearls_on() {
            return Err("pearls are disabled".into());
        }
        if self
            .options
            .pearls
            .as_ref()
            .is_some_and(|p| p.native.is_some())
            && !self.compositor_promotion_enabled()
            && self.xdg.is_none()
        {
            return Err("native pearls require xdg-shell".into());
        }
        let control = self.options.control.clone();
        if control
            .as_ref()
            .is_some_and(|c| !c.pearl_allowed(view) || !c.panel_allowed(view))
        {
            return Err(format!("panel {view} cannot be a pearl"));
        }
        let max = self.options.pearls.as_ref().map_or(0, |p| p.max);
        if self.slots.iter().filter(|g| g.is_pearl()).count() >= max {
            return Err("too many pearls".into());
        }
        let monitor = self
            .monitors()
            .into_iter()
            .find(|m| output.is_none_or(|n| n == m.name))
            .ok_or("panel output not available")?;
        let (name, spec) = {
            let panels = self
                .options
                .panels
                .as_ref()
                .ok_or("named panels are not configured")?;
            let (name, spec) = panels.resolve(Some(view))?;
            (name.to_owned(), spec.clone())
        };
        if self.panel.runtime.is_some() && self.panel.pearl.is_none() {
            self.cancel_prepared_native();
            self.panel.reserved_pearl_id = None;
            self.panel.prewarm_attempted = false;
        }
        self.pearl_seq += 1;
        let id = self.pearl_seq;
        let fallback_size = rendering::content_window_rect(&spec.fallback)
            .map(|body| (body[2].max(1) as f64, body[3].max(1) as f64))
            .unwrap_or((spec.fallback.bounds.w as f64, spec.fallback.bounds.h as f64));
        let rect = pearl::recover(rect, fallback_size, &monitor.rect, &self.tuning());
        let mut g = Group::empty(self.epoch_seq, Some(name), Some(spec));
        g.panel.pearl = Some(Info {
            id,
            kind: Kind::Pearl,
            rect,
        });
        // Swap an empty group in, start it as an ordinary opening panel, swap back.
        self.swap_group(&mut g);
        let started = self.start_panel(Some(&monitor.name), true);
        if started.is_ok() {
            if self.compositor_promotion_enabled() {
                self.panel.promotion_pending = true;
            }
            self.become_pearl(true);
            if let Some(initial) = initial {
                self.panel_ui(UiEvent::Restore(initial)); // B0547: before the save below
            }
        }
        self.swap_group(&mut g);
        started?;
        self.slots.push(g);
        self.save_pearls();
        Ok(id)
    }

    // ---- pointer gestures ----------------------------------------------------

    /// Run `f` with the group that owns `surface` in place (the resident one, or a slot).
    pub(super) fn on_surface<R>(
        &mut self,
        surface: &wl_surface::WlSurface,
        f: impl FnOnce(&mut App) -> R,
    ) -> Option<R> {
        match self.slot_of_surface(surface) {
            Some(id) => self.in_slot(id, f),
            None => self
                .surfaces
                .iter()
                .any(|s| s.wl_surface() == surface)
                .then(|| f(self)),
        }
    }
    /// With the surface's group in place: its body, source, edge, output and the pointer.
    #[allow(clippy::type_complexity)]
    fn gesture_subject(
        &self,
        surface: &wl_surface::WlSurface,
        local: (f64, f64),
    ) -> Option<(
        pearl::Rect,
        Source,
        bead_core::Edge,
        String,
        Point,
        Option<u32>,
    )> {
        let s = self
            .surfaces
            .iter()
            .find(|s| s.wl_surface() == surface && s.companion)?;
        // B0521: an open docked group with a window form lifts. A window (the compositor moves
        // it), a guide and a layer on its way out do not.
        if let Some(info) = self.panel.pearl.filter(|i| i.kind != Kind::Pearl) {
            let has_form = (self.panel.spec.as_ref()).is_some_and(|s| s.window.is_some());
            if info.kind != Kind::Docked || !self.panel.target || !has_form {
                return None;
            }
            let (gx, gy) = self.layer_origin(s)?;
            let point = Point {
                x: gx + local.0,
                y: gy + local.1,
            };
            let screen = s.output_name.clone();
            let edge = self.resident_edge();
            return Some((
                self.docked_body()?,
                Source::Docked,
                edge,
                screen,
                point,
                None,
            ));
        }
        let (gx, gy) = self.surface_origin_global(s);
        let point = Point {
            x: gx + local.0,
            y: gy + local.1,
        };
        if let Some(info) = self.panel.pearl {
            return Some((
                info.rect,
                Source::Pearl,
                self.resident_edge(),
                s.output_name.clone(),
                point,
                Some(info.id),
            ));
        }
        let name = self.panel.name.clone().unwrap_or_default();
        if self
            .options
            .control
            .as_ref()
            .is_some_and(|c| !c.pearl_allowed(&name))
        {
            return None;
        }
        let (body, screen) = self.resident_body()?;
        Some((
            body,
            Source::Docked,
            self.resident_edge(),
            screen,
            point,
            None,
        ))
    }
    /// A Super+press on a panel starts a gesture; returns true when the event is consumed.
    pub(super) fn gesture_press(
        &mut self,
        surface: &wl_surface::WlSurface,
        local: (f64, f64),
        button_serial: u32,
    ) -> bool {
        if !self.pearls_on()
            || self.gesture.is_some()
            || self.relative_pointer.is_none()
            || !(self.modifiers.logo
                || self
                    .options
                    .pearls
                    .as_ref()
                    .is_some_and(|p| p.test_any_press))
            || self
                .options
                .control
                .as_ref()
                .is_some_and(|c| !c.pearl_drag())
        {
            return false;
        }
        let Some(Some((body, source, edge, screen, point, lifted))) =
            self.on_surface(surface, |app| {
                let subject = app.gesture_subject(surface, local)?;
                let docked_source = subject.1 == Source::Docked;
                let _ = policy::prepare_legacy_native_for_drag_press(
                    app.compositor_promotion_enabled(),
                    true,
                    docked_source,
                    || app.prewarm_drag_target(),
                );
                Some(subject)
            })
        else {
            return false;
        };
        let monitors = self.monitors();
        let drag = Drag::begin(
            source,
            edge,
            &screen,
            body,
            point,
            &monitors,
            &self.tuning(),
        );
        self.gesture = Some(Gesture {
            surface: surface.clone(),
            drag,
            lifted,
            button_serial,
            native_move_started: false,
        });
        true
    }
    pub(super) fn gesture_owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.gesture.as_ref().is_some_and(|g| &g.surface == surface)
    }
    /// Ends a held Super-drag on a left-button release or once its surface is gone (B0539).
    pub(super) fn end_gesture_if(&mut self, left_release: bool) {
        if (self.gesture.as_ref()).is_some_and(|g| gesture_ends(g.surface.is_alive(), left_release))
        {
            self.gesture_release();
        }
    }
    pub(super) fn gesture_relative_motion(&mut self, dx: f64, dy: f64) {
        self.end_gesture_if(false);
        let monitors = self.monitors();
        let Some(gesture) = self.gesture.as_ref() else {
            return;
        };
        // Accelerated deltas are logical surface coordinates. Buffer scale and
        // our own margin commits must never feed back into pointer travel.
        let point = gesture.drag.relative_point(dx, dy, &monitors);
        self.gesture_point(point);
    }
    fn gesture_point(&mut self, point: Point) {
        let Some(mut gesture) = self.gesture.take() else {
            return;
        };
        let monitors = self.monitors();
        let tuning = self.tuning();
        gesture.drag.update(point, &monitors, &tuning);
        if gesture.drag.ready && gesture.lifted.is_none() && gesture.drag.source == Source::Docked {
            // Pulled past the threshold: the panel itself comes along as a pearl.
            let body = gesture.drag.body;
            let promoted = self.compositor_promotion_enabled();
            // B0521: an app's docked group lifts as it is; only the resident turns into a pearl.
            let group = self.slot_of_surface(&gesture.surface);
            let lifted = match group {
                Some(id) => {
                    self.in_slot(id, |app| app.lift_here(body));
                    Ok(id)
                }
                None => self.detach_resident_with_role(body, false),
            };
            match lifted {
                Ok(id) if group.is_some() => gesture.lifted = Some(id),
                Ok(id) => {
                    gesture.lifted = Some(id);
                    if promoted {
                        let seat = self.seat.seats().next();
                        self.in_slot(id, |app| {
                            app.promote_layer_pearl(gesture.button_serial, seat.as_ref())
                        });
                        gesture.native_move_started = true;
                    }
                }
                Err(error) => {
                    eprintln!("PEARL_LIFT_ERROR {error}");
                    self.end_guides();
                    return;
                }
            }
        }
        if gesture.drag.ready
            && let Some(id) = gesture.lifted
            && !gesture.native_move_started
        {
            let button_serial = gesture.button_serial;
            let seat = self.seat.seats().next();
            let moved = self
                .in_slot(id, |app| {
                    let Some(surface) = app
                        .surfaces
                        .iter_mut()
                        .find(|surface| surface.companion && surface.layer_promoted)
                    else {
                        return false;
                    };
                    if let Some(seat) = seat.as_ref() {
                        surface
                            .layer_promotion
                            .as_ref()
                            .unwrap()
                            .move_with_grab(seat, button_serial);
                    }
                    true
                })
                .unwrap_or(false);
            gesture.native_move_started = moved;
        }
        if let Some(id) = gesture.lifted
            && gesture.drag.ready
        {
            let r = gesture.drag.current();
            let rect = pearl::Rect::new(r.x.round(), r.y.round(), r.w, r.h);
            self.move_pearl(id, rect);
        }
        if gesture.drag.ready {
            self.update_guides(&gesture.drag, &monitors);
        }
        self.gesture = Some(gesture);
    }
    pub(super) fn gesture_release(&mut self) {
        let Some(gesture) = self.gesture.take() else {
            return;
        };
        // Hide guides in the same transaction, but retire their workers and
        // allocator pages only after the released panel has been submitted.
        let guide_ids: Vec<_> = self.guide_ids.values().copied().collect();
        for id in guide_ids {
            self.in_slot(id, |app| {
                for surface in app.surfaces.iter_mut().filter(|surface| surface.companion) {
                    surface.unmap_layer();
                }
            });
        }
        let outcome = gesture.drag.release();
        // B0521: a lifted app group docks back or becomes its window; it never floats.
        if let Some(id) = gesture.lifted.filter(|id| self.lifted(*id)) {
            let detach = groups::drag_detaches(&outcome);
            if let Some(Err(error)) = self.in_slot(id, |app| app.drop_lifted(detach)) {
                eprintln!("PANEL_WINDOW_ERROR {error}");
            }
            self.end_guides();
            return;
        }
        match (outcome, gesture.lifted) {
            (Outcome::Return, Some(id)) => {
                if let Err(error) = self.dock_pearl(id, Some(&gesture.drag.screen)) {
                    eprintln!("PEARL_DOCK_ERROR {error}");
                }
            }
            (
                Outcome::Detach {
                    dock: Some(screen), ..
                },
                Some(id),
            )
            | (Outcome::Dock { screen }, Some(id)) => {
                if let Err(error) = self.dock_pearl(id, Some(&screen)) {
                    eprintln!("PEARL_DOCK_ERROR {error}");
                }
            }
            (Outcome::Detach { rect, .. } | Outcome::Moved { rect }, Some(id)) => {
                let compositor_promoted = self
                    .in_slot(id, |app| app.compositor_promotion_enabled())
                    .unwrap_or(false);
                let activated = !compositor_promoted
                    && self
                        .in_slot(id, |app| app.activate_prepared_native(rect))
                        .unwrap_or(false);
                if !activated && !compositor_promoted {
                    self.in_slot(id, |app| app.cancel_prepared_native());
                    self.move_pearl(id, rect);
                    self.in_slot(id, |app| {
                        if app.native_pearls_enabled()
                            && let Err(error) = app.promote_native_pearl()
                        {
                            eprintln!("PEARL_NATIVE_ERROR {error}");
                        }
                    });
                }
                self.save_pearls();
            }
            // Never pulled: retire the target created for this drag press.
            (_, None) => {
                self.on_surface(&gesture.surface, |app| {
                    app.cancel_prepared_native();
                    app.panel.reserved_pearl_id = None;
                    app.panel.prewarm_attempted = false;
                });
            }
        }
        self.end_guides();
    }

    // ---- guides --------------------------------------------------------------

    fn update_guides(&mut self, drag: &Drag, monitors: &[Monitor]) {
        let Some(view) = self
            .options
            .pearls
            .as_ref()
            .and_then(|p| p.guide_view.clone())
        else {
            return;
        };
        for m in monitors {
            let landing = pearl::landing(drag.edge, m);
            let film = drag.magnet.as_ref().filter(|g| g.screen == m.name);
            let guide = Guide {
                edge: drag.edge,
                output: (m.rect.w as i32, m.rect.h as i32),
                frame: [m.frame.top, m.frame.right, m.frame.bottom, m.frame.left],
                landing: Some((landing.origin.x - m.rect.x, landing.origin.y - m.rect.y)),
                film: film.map(|g| Film {
                    origin: (g.origin.x - m.rect.x, g.origin.y - m.rect.y),
                    tip: (g.tip.x - m.rect.x, g.tip.y - m.rect.y),
                    armed: g.armed,
                }),
            };
            let id = match self.guide_ids.get(&m.name) {
                Some(id) => *id,
                None => match self.start_guide(&view, &m.name) {
                    Ok(id) => {
                        self.guide_ids.insert(m.name.clone(), id);
                        id
                    }
                    Err(error) => {
                        eprintln!("PEARL_GUIDE_ERROR {error}");
                        continue;
                    }
                },
            };
            // Only changes cost the worker anything.
            if self
                .guide_last
                .get(&m.name)
                .is_some_and(|last| **last == guide)
            {
                continue;
            }
            let guide = std::sync::Arc::new(guide);
            self.guide_last.insert(m.name.clone(), guide.clone());
            self.in_slot(id, |app| app.panel_ui(UiEvent::PearlGuide(guide)));
        }
    }
    fn start_guide(&mut self, view: &str, output: &str) -> Result<u32, String> {
        let (name, spec) = {
            let panels = self.options.panels.as_ref().ok_or("no panels")?;
            let (name, spec) = panels.resolve(Some(view))?;
            (name.to_owned(), spec.clone())
        };
        self.pearl_seq += 1;
        let id = self.pearl_seq;
        let mut g = Group::empty(self.epoch_seq, Some(name), Some(spec));
        g.panel.pearl = Some(Info {
            id,
            kind: Kind::Guide,
            rect: Default::default(),
        });
        self.swap_group(&mut g);
        let started = self.start_panel(Some(output), true);
        self.swap_group(&mut g);
        started?;
        self.slots.push(g);
        Ok(id)
    }
    pub(super) fn end_guides(&mut self) {
        self.guide_last.clear();
        for (_, id) in std::mem::take(&mut self.guide_ids) {
            self.in_slot(id, |app| app.release_panel());
        }
    }
}

// ---- B0521: the window form ------------------------------------------------------

/// A window whose gate never opened (a view that ignores its size and form) draws after this.
const WINDOW_GATE: Duration = Duration::from_millis(400);

impl App {
    fn set_kind(&mut self, kind: Kind) {
        if let Some(info) = &mut self.panel.pearl {
            info.kind = kind;
        }
    }
    fn companions(&self) -> Vec<usize> {
        let companions = self
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.companion);
        companions.map(|(i, _)| i).collect()
    }
    fn draw_companions(&mut self) {
        let qh = self.qh.clone();
        for i in self.companions() {
            self.draw(i, &qh);
        }
    }
    /// The global origin of a layer surface, from the placement it asked for.
    fn layer_origin(&self, s: &Surface) -> Option<(f64, f64)> {
        let state = s.layer.state();
        let output = self.output.info(&s.output)?.logical_size?;
        let size = (s.width, s.height);
        let (x, y) = crate::edges::surface_origin(state.anchor, state.margin, size, output);
        let (ox, oy) = self.output_origin(&s.output);
        Some((ox + f64::from(x), oy + f64::from(y)))
    }
    /// The visible body of the swapped-in panel's layer in global coordinates.
    fn docked_body(&self) -> Option<pearl::Rect> {
        let s = (self.surfaces.iter()).find(|s| s.companion && s.native.is_none())?;
        let (scene, _, _) = self.panel.companion.as_ref()?;
        let body = rendering::content_input_rect(scene)?;
        let (gx, gy) = self.layer_origin(s)?;
        Some(pearl::Rect::new(
            gx + f64::from(body[0]),
            gy + f64::from(body[1]),
            f64::from(body[2]),
            f64::from(body[3]),
        ))
    }
    /// The swapped-in panel's reveal sits at its open pose: a window has no reveal, and a Lift
    /// dock-back maps open.
    fn settle_motion(&mut self) {
        let now = self.started.elapsed().as_secs_f64();
        let fallback = self.panel.spec.as_ref().map(|spec| &spec.fallback);
        let shown = self.panel.companion.as_ref().map(|(scene, _, _)| scene);
        let motions = fallback.into_iter().chain(shown);
        let ids: Vec<_> = motions
            .filter_map(|scene| Some(scene.motion.as_ref()?.id.clone()))
            .collect();
        for id in ids {
            let curve = bead_core::animation::Curve::Linear;
            self.panel.animations.target(&id, 1., now, 0., curve);
        }
    }
    /// The host hears the form; `PANEL_FORM` is the trace line.
    fn form_changed(&mut self, window: bool) {
        let view = self.panel.name.clone().unwrap_or_default();
        println!(
            "PANEL_FORM view={view} form={}",
            groups::form_name(&self.panel)
        );
        self.notify_panel_owner(groups::moved_form(view, window));
        self.save_pearls(); // B0533: the windows to bring back at the next start
    }
    /// B0533: the store entry of an open window form: its view and output, and the view's own
    /// state. No size or position: the compositor places it.
    fn window_entry(&self, panel: &PanelState) -> Option<pearl::Entry> {
        let source = panel
            .runtime
            .as_ref()
            .filter(|_| groups::remembered(panel))?;
        Some(pearl::Entry {
            kind: panel.name.clone()?,
            origin: (panel.home.clone())
                .or_else(|| panel.output.as_ref().map(|o| self.output_id(o)))
                .unwrap_or_default(),
            initial: source.saved_state(),
            placement: None,
        })
    }
    /// `bead.panel window|dock|form-toggle <view>`, with the view's group in place.
    pub(super) fn move_form(
        &mut self,
        method: &str,
        view: Option<&str>,
        output: Option<&str>,
        style: FormStyle,
    ) -> Result<(), String> {
        let same = !self.requested_panel_differs(view)?;
        match groups::form_move(method, groups::form_of(&self.panel, same))? {
            FormMove::Stay => Ok(()),
            FormMove::Detach => self.detach_here(style),
            FormMove::Dock => self.dock_here(style),
            FormMove::Open => {
                let panels = self.options.panels.as_ref();
                let (name, spec) = panels
                    .ok_or("named panels are not configured")?
                    .resolve(view)?;
                let (name, mut spec) = (name.to_owned(), spec.clone());
                if spec.window.is_none() {
                    return Err(NO_WINDOW_FORM.into());
                }
                // Before anything retires: a missing output leaves what is open as it is.
                self.validate_panel_output(output)?;
                let switch = groups::switches_window(&self.panel, same);
                if self.panel.runtime.is_some() && same {
                    // Closed but still alive: its closing layer goes, and the request below
                    // reopens the source as any open does (visibility, resume).
                    self.lip_tab_detach();
                    self.surfaces.retain(|s| !s.companion);
                } else if self.panel.runtime.is_some() {
                    // Another view of the app is live here: it parks as a closed panel does.
                    self.park_here();
                }
                // Selected here, so the request below starts it without the resident's
                // `PanelSelected`; it still takes the view's parked source.
                spec.initial_open = false;
                (self.panel.name, self.panel.spec) = (Some(name), Some(spec));
                self.set_kind(Kind::Window);
                let opened = self
                    .request_panel_at(view, output, true, None)
                    .and_then(|()| self.become_window());
                match opened {
                    Ok(()) if !switch => self.form_changed(true),
                    Ok(()) => {}
                    Err(_) => self.park_here(),
                }
                opened
            }
        }
    }
    /// Docked to window. The live source moves to a new state that opens as a toplevel; the old
    /// state, with its layer, scene and renderer, leaves in a slot of its own (`retire_layer`).
    fn detach_here(&mut self, style: FormStyle) -> Result<(), String> {
        let spec = self.panel.spec.clone().filter(|spec| spec.window.is_some());
        let spec = spec.ok_or(NO_WINDOW_FORM)?;
        if self.xdg.is_none() {
            return Err("the window form requires xdg-shell".into());
        }
        let renderer = bead_render::renderer(RendererKind::Cpu).map_err(|e| e.to_string())?;
        let rect = self.docked_body().unwrap_or_default();
        let window = self.panel.pearl.map_or(0, |info| info.id);
        let close = self.retire_layer(style);
        let mut next = groups::successor(&mut self.panel, Kind::Window, rect);
        // As a cold start has it: the fallback on the CPU until the first scene, GL when ready.
        next.option_companion = Some((spec.fallback.clone(), spec.renderer));
        next.lazy_gl = true;
        next.companion = Some((spec.fallback.clone(), renderer, RendererKind::Cpu));
        let (mine, kept) = self.surfaces.drain(..).partition(|s| s.companion);
        self.surfaces = kept;
        let mut retiring = Group {
            panel: std::mem::replace(&mut self.panel, next),
            surfaces: mine,
            shelved: None,
        };
        self.pearl_seq += 1;
        let id = self.pearl_seq;
        retiring.panel.epoch = self.next_epoch();
        retiring.panel.pearl = Some(Info {
            id,
            kind: Kind::Retiring,
            rect,
        });
        self.slots.push(retiring);
        self.arm_retire(id, window, style, close);
        let opened = self.attach_here().and_then(|()| self.become_window());
        // Its first configure finds the dock layout (`become_window` cleared any older gate).
        self.panel.window_gate = Some(groups::DOCK_LAYOUT);
        match opened {
            Ok(()) => self.form_changed(true),
            Err(_) => self.park_here(),
        }
        opened
    }
    /// With a docked group in place: its layer starts leaving, and gives up the keyboard and the
    /// pointer at once. Slide: the close motion of the scene it shows, without its source.
    /// Lift: it stays as it is, never drawn again. Returns how long the close motion runs.
    fn retire_layer(&mut self, style: FormStyle) -> Duration {
        drop(self.panel.dismiss.take());
        self.panel.hover_opened = None;
        self.panel.exit = Default::default();
        self.panel.body_hovered = false;
        self.panel.open = None;
        for surface in self.surfaces.iter_mut().filter(|s| s.companion) {
            let none = KeyboardInteractivity::None;
            surface.layer.set_keyboard_interactivity(none);
            surface.keyboard_visible = Some(none);
            if let Ok(empty) = Region::new(&self.compositor) {
                let input = Some(empty.wl_region());
                surface.wl_surface().set_input_region(input);
                surface.input_visible = Some(false);
            }
            surface.input_rect = None;
            surface.commit();
        }
        let motion =
            (self.panel.companion.as_mut()).and_then(|(scene, _, _)| scene.motion.as_mut());
        let close = motion.as_ref().map_or(0., |m| m.transition(false).0);
        let close = Duration::from_secs_f64(close.max(0.)) + Duration::from_millis(500);
        if !self.panel.target {
            return close; // already closing: it finishes that
        }
        if matches!(style, FormStyle::Lift { .. }) {
            // Pinned: no draw passes this fence, so the layer shows its last frame, unchanged.
            self.panel.cover = Some((u64::MAX, Vec::new()));
            return close;
        }
        if let Some(motion) = motion {
            motion.open = false;
        }
        self.panel.target = false;
        self.panel.next_close(&mut self.epoch_seq);
        self.draw_companions();
        close
    }
    /// The layer `retiring` goes when `groups::retire_after` says so; a Slide's window shows then.
    fn arm_retire(&mut self, retiring: u32, window: u32, style: FormStyle, close: Duration) {
        let started = Instant::now();
        let mut first_presented = None;
        let timer = Timer::from_duration(Duration::ZERO);
        let armed = self.loop_handle.insert_source(timer, move |_, _, app| {
            let toplevel = |g: &&Group| g.id() == Some(window) && g.panel.windowed();
            let feedback = app.presentation.is_some();
            let presented = app.slots.iter().find(toplevel).map(|g| {
                let shown = |s: &Surface| match feedback {
                    true => s.last_presented.is_some(),
                    false => s.ready,
                };
                (g.surfaces.iter()).any(|s| s.native.is_some() && shown(s))
            });
            if presented == Some(true) {
                first_presented.get_or_insert_with(Instant::now);
            }
            let presented = presented.map(|_| first_presented.map(|at: Instant| at.elapsed()));
            let mapped = |g: &Group| {
                g.id() == Some(retiring) && g.surfaces.iter().any(|s| !s.panel_unmapped)
            };
            let closed = !app.slots.iter().any(mapped);
            match groups::retire_after(style, close, presented, closed, started.elapsed()) {
                Some(wait) => TimeoutAction::ToDuration(wait),
                None => {
                    app.in_slot(retiring, |app| app.release_panel());
                    app.groups_changed();
                    if style == FormStyle::Slide {
                        // B0589: the window it held back (`behind_layer`) draws now.
                        app.in_slot(window, |app| {
                            app.sync_native_pearl_scene();
                            app.draw_companions();
                        });
                    }
                    TimeoutAction::Drop
                }
            }
        });
        if let Err(error) = armed {
            self.fail(error);
        }
    }
    /// With a window group's fresh layer surface in place: an xdg toplevel takes it over. The
    /// compositor places and sizes it; the layer role stays unmapped.
    fn become_window(&mut self) -> Result<(), String> {
        let form = self
            .panel
            .spec
            .as_ref()
            .and_then(|spec| spec.window.clone());
        let form = form.ok_or(NO_WINDOW_FORM)?;
        self.panel.window_gate = None; // nothing of an earlier window (a park or a view switch)
        let xdg = self
            .xdg
            .as_ref()
            .ok_or("the window form requires xdg-shell")?;
        let qh = self.qh.clone();
        let pending: Vec<_> = self.companions();
        let pending: Vec<_> = pending
            .into_iter()
            .filter(|i| self.surfaces[*i].native.is_none())
            .collect();
        if pending.is_empty() {
            return Err("the window form has no surface".into());
        }
        for i in pending {
            let surface = self.compositor.create_surface(&qh);
            let fractional = self.viewporter.as_ref().and(self.fractional.as_ref());
            let fractional =
                fractional.map(|m| m.get_fractional_scale(&surface, &qh, surface.clone()));
            let viewport = self.viewporter.as_ref().filter(|_| fractional.is_some());
            let viewport = viewport.map(|m| m.get_viewport(&surface, &qh, ()));
            let server =
                smithay_client_toolkit::shell::xdg::window::WindowDecorations::RequestServer;
            let window = xdg.create_window(surface, server, &qh);
            window.set_title(form.title.clone());
            window.set_app_id(form.app_id.clone());
            // Before the first commit, so a compositor that honours it sizes the first configure.
            window.set_min_size(Some(form.min));
            window.set_max_size(form.max);
            window.commit();
            let s = &mut self.surfaces[i];
            if let Some(f) = std::mem::replace(&mut s.fractional, fractional) {
                f.destroy();
            }
            if let Some(v) = std::mem::replace(&mut s.viewport, viewport) {
                v.destroy();
            }
            s.native = Some(window);
            s.native_configure_size = None;
            s.configured = false;
            s.redraw = true;
            s.callbacks.invalidate();
        }
        drop(self.panel.dismiss.take());
        self.panel.hover_opened = None;
        self.panel.exit = Default::default();
        self.panel.body_hovered = false;
        self.settle_motion();
        // B0519: the window takes the keyboard, so no docked panel on its output keeps it
        // `Exclusive` (until the next open or press there).
        if let Some(output) = self.panel.output.clone() {
            self.desk.focus.demote_all_docked(output);
        }
        Ok(())
    }
    /// The window in place draws nothing until its `gate` opens (`sync_native_pearl_scene`), or,
    /// without one, until its next scene. After `WINDOW_GATE` it draws what it has, unless
    /// another hold has replaced this one by then, or a Slide's layer still closes over it.
    fn hold_window(&mut self, gate: Option<u64>) {
        let serial = match gate {
            Some(_) => u64::MAX,
            None => self.panel.ui_serial.wrapping_add(1),
        };
        self.panel.cover = Some((serial, Vec::new()));
        let epoch = self.panel.epoch;
        let timer = Timer::from_duration(WINDOW_GATE);
        let armed = self.loop_handle.insert_source(timer, move |_, _, app| {
            app.with_epoch(epoch, |app| {
                let own = |(held, kept): &(u64, Vec<Surface>)| *held == serial && kept.is_empty();
                let own =
                    app.panel.cover.as_ref().is_some_and(own) && app.panel.window_gate == gate;
                if app.panel.windowed() && own && !app.behind_layer() {
                    (app.panel.cover, app.panel.window_gate) = (None, None);
                    app.sync_native_pearl_scene(); // what it has, at the body's origin (B0589)
                    app.draw_companions();
                }
            });
            TimeoutAction::Drop
        });
        if let Err(error) = armed {
            self.fail(error);
        }
    }
    /// B0589: a Slide's window draws nothing while the layer it left closes over it.
    fn behind_layer(&self) -> bool {
        let app = self
            .panel
            .spec
            .as_ref()
            .and_then(|spec| spec.app.as_deref());
        self.slots
            .iter()
            .any(|g| groups::closes_over(&g.panel, app))
    }
    /// A configure of a window form: the view lays out at the configured size, also below the
    /// form's minimum (a hint only), so no buffer is ever larger than a tiled configure.
    fn window_configure(
        &mut self,
        i: usize,
        configure: smithay_client_toolkit::shell::xdg::window::WindowConfigure,
    ) {
        let Some(form) = self
            .panel
            .spec
            .as_ref()
            .and_then(|spec| spec.window.clone())
        else {
            return;
        };
        let preferred = groups::window_size(&self.panel).unwrap_or(form.min);
        let (size, bounds) = (configure.new_size, configure.suggested_bounds);
        let size = window::configured_size(size, bounds, preferred, form.min);
        let s = &mut self.surfaces[i];
        let first = s.native_configure_size.is_none();
        if s.native_configure_size == Some(size) {
            return;
        }
        s.native_configure_size = Some(size);
        (s.width, s.height) = size;
        s.configured = true;
        s.redraw = true;
        s.callbacks.invalidate();
        if let Some(viewport) = &s.viewport {
            viewport.set_destination(size.0 as i32, size.1 as i32);
        }
        let source = self.panel.runtime.as_mut();
        let relayout = source.is_some_and(|source| source.viewport(size.0, size.1));
        // A detached source still shows its dock layout (`detach_here` marks it); one opened as
        // a window was told its form and size before its first transaction (B0534).
        let dock_layout = self.panel.window_gate == Some(groups::DOCK_LAYOUT);
        if dock_layout {
            self.panel.window_gate = None;
        }
        if first && !dock_layout {
            self.panel_ui(UiEvent::PanelDetached(true)); // for a source that only listens here
        }
        if !relayout && !dock_layout {
            // Its size and form are what it was opened with. Until its first scene is there, the
            // fallback (a docked panel's) is not drawn in its place.
            if groups::awaits_first_scene(&self.panel) {
                self.hold_window(None);
            }
            return self.draw_companions();
        }
        // No frame of the old layout at the new size. A source that works off-thread may have a
        // scene of the old layout on its way: the window draws again with the answer to what is
        // sent now. A gate still waiting from an earlier configure stays (a resize whose answers
        // lag still repaints with each of them). Any other source answers at once.
        let waiting = self.panel.window_gate;
        let now = (self.panel.runtime.as_ref()).and_then(|s| s.transactions());
        self.panel.window_gate = now.map(|now| groups::next_gate(waiting, now));
        if waiting.is_none() {
            self.hold_window(self.panel.window_gate);
        }
        if dock_layout {
            // The view learns its form together with its size.
            self.panel_ui(UiEvent::PanelDetached(true));
        }
        self.panel_ui(UiEvent::Relayout);
    }
    /// With a live source in place and no surface: a panel surface on its output, as an open
    /// makes one. The source hears nothing: it is open already, and a visibility or a resume
    /// would show what a fresh open shows instead of what it shows now.
    fn attach_here(&mut self) -> Result<(), String> {
        let output = self.panel.output.clone();
        let output = output.ok_or("panel output not available")?;
        self.panel.next_close(&mut self.epoch_seq);
        self.panel.target = true;
        self.panel.frame_until = None;
        self.panel.slide_reported = None;
        if !self.panel.detached() {
            self.restore_dismiss();
        }
        let qh = self.qh.clone();
        self.add_output(&qh, output.clone());
        self.edges_panel_changed(false);
        self.primary_idle(&output, false);
        self.sync_all_decorations()?;
        Ok(())
    }
    /// The docked panel in place is in the focus stack and under the shared catcher again.
    fn restore_dismiss(&mut self) {
        let focus = (self.panel.spec.as_ref()).is_some_and(|spec| spec.keyboard_focus);
        if let Some(output) = self.panel.output.clone().filter(|_| focus) {
            self.create_dismiss(&output);
        }
    }
    /// Window to docked. The same state docks: its toplevel stays until the layer's first frame
    /// is committed (the pearl dock's cover), then goes in that flush.
    fn dock_here(&mut self, style: FormStyle) -> Result<(), String> {
        // Its dock output may be gone (a monitor that came back is a new output).
        let live: Vec<_> = self.output.outputs().collect();
        let preferred = self.invocation_output(None);
        let preferred = live.iter().find(|o| Some(self.output_id(o)) == preferred);
        let output = groups::dock_output(self.panel.output.as_ref(), preferred, &live);
        self.panel.output = Some(output.ok_or("panel output not available")?);
        self.set_kind(Kind::Docked);
        let (cover, kept) = self.surfaces.drain(..).partition(|s| s.companion);
        self.surfaces = kept;
        self.panel.cover = Some((self.panel.ui_serial.wrapping_add(1), cover));
        // The window's reveal was held open and its extent was the window's: a Slide dock
        // reveals from closed, at the docked content's size.
        self.panel.animations = Default::default();
        self.panel.open_extent = None;
        if let Err(error) = self.attach_here() {
            self.park_here();
            return Err(error);
        }
        // Its size, then its form: the next scene, the first one drawn, is the docked one.
        let size = self
            .panel
            .output
            .as_ref()
            .and_then(|o| self.output.info(o)?.logical_size);
        if let Some((w, h)) = size
            && let Some(source) = self.panel.runtime.as_mut()
        {
            source.viewport(w.max(1) as u32, h.max(1) as u32);
        }
        self.panel_ui(UiEvent::PanelDetached(false));
        self.panel_ui(UiEvent::Relayout);
        if matches!(style, FormStyle::Lift { .. }) {
            // At its open pose at once, drawn here: no compositor timeline either.
            self.settle_motion();
            for surface in self.surfaces.iter_mut().filter(|s| s.companion) {
                drop(surface.layer_motion.take());
            }
        }
        self.form_changed(false);
        Ok(())
    }
    /// B0519: a window form gained the keyboard, so the docked panels on its output give it up.
    pub(super) fn window_focused(&mut self, surface: &wl_surface::WlSurface) {
        let window = |g: &&Group| g.panel.windowed() && g.owns(surface);
        if let Some(output) = (self.slots.iter().find(window)).and_then(|g| g.panel.output.clone())
        {
            self.desk.focus.demote_all_docked(output);
        }
    }
    /// A window's close request, Ctrl+W or `bead.panel close`: the group parks warm, as a closed
    /// docked panel does. It never ends the process.
    pub(super) fn park_here(&mut self) {
        // A lifted group closed mid-drag: the drag ends with it, as a closed pearl's does.
        let id = self.panel.pearl.map(|info| info.id);
        if (self.gesture.as_ref()).is_some_and(|g| g.lifted.is_some() && g.lifted == id) {
            self.gesture = None;
            self.end_guides();
        }
        // Before it parks: a source parked in its window look would reopen docked in it.
        if self.panel.windowed() {
            self.panel_ui(UiEvent::PanelDetached(false));
        }
        groups::park(&mut self.panel);
        self.release_panel();
    }
    /// With a docked group in place, pulled past the drag threshold: it leaves its edge as a
    /// card that follows the pointer. It keeps its look; its source hears nothing yet.
    fn lift_here(&mut self, body: pearl::Rect) {
        if let Some(info) = &mut self.panel.pearl {
            (info.kind, info.rect) = (Kind::Lifted, body);
        }
        drop(self.panel.dismiss.take());
        self.panel.hover_opened = None;
        self.panel.exit = Default::default();
        self.panel.body_hovered = false;
        self.reposition_companions(true);
    }
    /// The lifted group in place was released: away from an edge it becomes its window, else it
    /// glides home as a docked pearl does.
    fn drop_lifted(&mut self, detach: bool) -> Result<(), String> {
        let Some(info) = self.panel.pearl else {
            return Ok(());
        };
        self.set_kind(Kind::Docked);
        let mut failed = Ok(());
        if detach {
            // The card is not where the window opens: it stays until the window shows.
            let settle = Duration::ZERO;
            failed = self.detach_here(FormStyle::Lift { settle });
            // A detach refused before it began leaves the docked group: it goes home below.
            if failed.is_ok() || self.panel.runtime.is_none() {
                return failed;
            }
        }
        self.panel.dock_transition = Some(DockTransition {
            from: info.rect,
            animation_id: format!("bead.panel.return.{}", info.id),
            started: false,
        });
        self.restore_dismiss();
        self.reposition_companions(true);
        self.draw_companions();
        failed
    }
    fn lifted(&self, id: u32) -> bool {
        let kind = |g: &Group| g.panel.pearl.map(|i| i.kind);
        (self.slots.iter()).any(|g| g.id() == Some(id) && kind(g) == Some(Kind::Lifted))
    }
}
pub(crate) const NO_WINDOW_FORM: &str = "view has no window form";

impl Group {
    pub(crate) fn is_pearl(&self) -> bool {
        self.panel.pearl.is_some_and(|i| i.kind == Kind::Pearl)
    }
    /// The output its surface is on, or was on before a hide took it (B0547).
    fn output_name(&self) -> Option<String> {
        let shelved = self.shelved.as_ref().map(|(_, name)| name.clone());
        self.surfaces
            .first()
            .map(|s| s.output_name.clone())
            .or(shelved)
    }
    /// A pearl an unplug takes, on the output it was on.
    fn remembered(&self) -> Option<pearl::Entry> {
        pearl_entry(&self.panel, self.output_name()?)
    }
}
impl App {
    pub(super) fn resident_body_rect(&self) -> Option<pearl::Rect> {
        self.resident_body().map(|(rect, _)| rect)
    }
    pub(super) fn last_pearl(&self) -> Option<u32> {
        self.slots
            .iter()
            .rev()
            .find(|g| g.is_pearl())
            .and_then(|g| g.id())
    }
}
impl App {
    pub(super) fn slot_of_layer(&self, layer: &LayerSurface) -> Option<u32> {
        if self.slots.is_empty() || self.surfaces.iter().any(|s| s.layer == *layer) {
            return None;
        }
        self.slots
            .iter()
            .find(|g| g.surfaces.iter().any(|s| s.layer == *layer))
            .and_then(|g| g.id())
    }
}
impl App {
    /// An output went away: its pearls and guides go with it, but the pearls are
    /// remembered and come back when an output of that name does.
    pub(super) fn drop_slots_on(&mut self, output: &wl_output::WlOutput) {
        // B0520: an app group docked there closes as the resident there does.
        let docked = |g: &&Group| {
            let on_output = g.panel.output.as_ref() == Some(output)
                || g.surfaces.iter().any(|s| s.output == *output);
            groups::closes_with_output(&g.panel, on_output)
        };
        let docked: Vec<_> = (self.slots.iter().filter(docked))
            .filter_map(Group::id)
            .collect();
        for id in docked {
            self.in_slot(id, |app| app.release_panel());
        }
        let (gone, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.slots).into_iter().partition(|g| {
                let shelved = g.shelved.as_ref().is_some_and(|(o, _)| o == output);
                let on_output = shelved || g.surfaces.iter().any(|s| s.output == *output);
                groups::goes_with_output(&g.panel, on_output)
            });
        self.slots = kept;
        // B0521: a window that was docked on this output docks back on one that is left.
        let home = self.output.outputs().find(|o| o != output);
        let name = home.as_ref().map(|o| self.output_id(o));
        for g in (self.slots.iter_mut()).filter(|g| g.panel.output.as_ref() == Some(output)) {
            if let (Some(home), Some(name)) = (&home, &name) {
                g.panel.output = Some(home.clone());
                for s in &mut g.surfaces {
                    (s.output, s.output_name) = (home.clone(), name.clone());
                }
            }
        }
        self.pending_pearls
            .extend(gone.iter().filter_map(Group::remembered));
        // B0539: the guides on the other outputs live on; a forgotten one would never end.
        (self.guide_ids).retain(|_, id| self.slots.iter().any(|g| g.id() == Some(*id)));
        self.guide_last.clear();
        drop(gone);
        self.release_pearl_watch_if_idle();
    }
    /// B0547: a shell hide. A drag ends first, as its release would (and a compositor dock it
    /// asked for lands now); then the slots are `shelve`d.
    pub(super) fn hide_pearls(&mut self) {
        self.gesture_release();
        if let Some((id, output)) = self.pending_promotion_dock.take()
            && let Err(error) = self.dock_pearl_local(id, output.as_deref(), false)
        {
            eprintln!("PEARL_DOCK_ERROR {error}");
        }
        shelve(&mut self.slots);
        self.release_pearl_watch_if_idle();
    }
    /// B0547: the show puts each shelved pearl's layer back on its output, in slot (stacking)
    /// order, placed as an open places it; its worker never stopped, so it shows what it showed.
    pub(super) fn show_pearls(&mut self) {
        let shelved = (self.slots.iter_mut()).filter_map(|g| Some((g.id()?, g.shelved.take()?.0)));
        for (id, output) in shelved.collect::<Vec<_>>() {
            self.in_slot(id, |app| {
                let qh = app.qh.clone();
                app.add_output(&qh, output);
                if app.compositor_promotion_enabled() {
                    app.panel.promotion_pending = true; // as `become_pearl`: with its first frame
                    app.reposition_companions(true);
                } else {
                    app.place_pearl_surfaces();
                }
            });
        }
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    /// B0553: a burst of save requests (a window's typing) writes the store once, after 300 ms
    /// without one, and a long burst still writes 2 s after its first.
    #[test]
    fn a_burst_of_store_saves_writes_once_and_within_2_s() {
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        assert_eq!(pearl_save_due(t0, t0), ms(300), "a lone request");
        assert_eq!(pearl_save_due(t0, ms(250)), ms(550), "pushed on");
        assert_eq!(pearl_save_due(t0, ms(1900)), ms(2000), "capped");
    }

    /// B0553: a window's packets save the store as a pearl's do; the other kinds are not in it.
    #[test]
    fn a_window_and_a_pearl_save_the_store_on_their_packets() {
        use Kind::*;
        let kinds = [Pearl, Guide, Docked, Window, Lifted, Retiring];
        let stored: Vec<_> = kinds.into_iter().filter(|k| k.stored()).collect();
        assert_eq!(stored, [Pearl, Window]);
    }

    #[test]
    fn a_super_drag_ends_on_any_release_or_with_its_surface() {
        // A release on its own surface, or on another one after its surface went away.
        assert!(gesture_ends(true, true) && gesture_ends(false, true));
        // Its surface gone (an unplug, a hide, a dead worker): the next pointer event ends it.
        assert!(gesture_ends(false, false));
        // A live drag carries on through motion.
        assert!(!gesture_ends(true, false));
    }

    /// B0547: under a hidden shell an xdg toplevel draws and takes input, like any app window; a
    /// pearl in a layer (a promoted one too) and a layer on its way out go until the show. Docked
    /// and lifted groups close instead (`hides_with_shell`, B0540); a guide ends with its drag.
    #[test]
    fn under_a_hidden_shell_toplevels_draw_and_layer_pearls_go() {
        // (kind, an xdg toplevel surface, draws while hidden, goes at the hide)
        for (kind, native, draws, goes) in [
            (Kind::Window, true, true, false),
            (Kind::Window, false, true, false), // its toplevel not made yet (B0534)
            (Kind::Pearl, true, true, false),   // a native pearl
            (Kind::Pearl, false, false, true),  // a layer pearl, or one the compositor promoted
            (Kind::Retiring, false, false, true),
            (Kind::Docked, false, false, false),
            (Kind::Lifted, false, false, false),
            (Kind::Guide, false, false, false),
        ] {
            let top = toplevel(Some(kind), native);
            assert_eq!(!groups::hidden_skips(true, top), draws, "{kind:?}");
            assert!(!groups::hidden_skips(false, top), "a shown shell draws it");
            assert_eq!(goes_at_hide(Some(kind), native), goes, "{kind:?}");
        }
        assert!(
            !goes_at_hide(None, false),
            "the resident: its surfaces are rebuilt"
        );
    }

    /// A view whose saved state is the last one a `Restore` gave it.
    struct Saved(serde_json::Value);
    impl SceneSource for Saved {
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            if let UiEvent::Restore(state) = event {
                self.0 = state;
            }
            Ok(None)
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
            Scene::empty(1., 1.)
        }
    }

    /// B0547, a model test (`App::hide_pearls`' slots, sharing `shelve` and `Group::alive`): a hide
    /// takes a layer pearl's surface only. Its slot, worker and scene live on, shelved with its
    /// output, so the show draws what it showed; a layer a detach left behind goes; a window stays.
    /// An unplug while hidden still remembers the pearl on that output. The output comes from the
    /// pearl's surface, which a unit test cannot build, so the test sets it as `shelve` would.
    #[test]
    fn a_shelved_pearl_keeps_its_slot_and_worker() {
        let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection = wayland_client::Connection::from_socket(client).unwrap();
        let output = wl_output::WlOutput::inert(connection.backend().downgrade());
        let rect = pearl::Rect::new(1400., 80., 320., 200.);
        let slot = |id: u32, kind: Kind| {
            let mut g = Group::empty(0, Some(format!("view{id}")), None);
            g.panel.pearl = Some(Info { id, kind, rect });
            g.panel.runtime = Some(Box::new(Saved(serde_json::json!({"zone": "UTC"}))));
            g
        };
        let mut slots = vec![
            slot(1, Kind::Pearl),
            slot(2, Kind::Retiring),
            slot(3, Kind::Window),
        ];
        shelve(&mut slots);
        let kinds: Vec<_> = slots
            .iter()
            .map(|g| g.panel.pearl.map(|i| i.kind))
            .collect();
        assert_eq!(
            kinds,
            [Some(Kind::Pearl), Some(Kind::Window)],
            "the pearl keeps its slot"
        );
        let g = &mut slots[0];
        assert!(
            !g.alive(),
            "a pearl with no surface and nothing shelved is gone"
        );
        g.shelved = Some((output, "A".into()));
        assert!(g.alive(), "shelved, it lives on");
        let entry = g.remembered().unwrap();
        assert_eq!((entry.origin.as_str(), entry.kind.as_str()), ("A", "view1"));
        assert_eq!(entry.initial, serde_json::json!({"zone": "UTC"}));
        assert_eq!(entry.placement.map(|p| p.rect()), Some(rect));
    }

    #[test]
    fn pearl_window_ids_come_from_the_application_configuration() {
        let options = PearlOptions {
            pending_app_id: "example.pearl.preparing".into(),
            visible_app_id: "example.pearl".into(),
            tuning: Default::default(),
            frame: std::sync::Arc::new(|_, _| Insets::default()),
            guide_view: None,
            store: None,
            max: 1,
            test_any_press: false,
            native: None,
        };

        assert_eq!(pearl_app_id(&options, true), "example.pearl.preparing");
        assert_eq!(pearl_app_id(&options, false), "example.pearl");
    }

    #[test]
    fn a_released_rect_selects_its_new_output_before_the_origin_fallback() {
        let monitors = [
            Monitor {
                name: "A".into(),
                rect: pearl::Rect::new(0., 0., 1920., 1200.),
                frame: Default::default(),
            },
            Monitor {
                name: "B".into(),
                rect: pearl::Rect::new(1920., 0., 1920., 1200.),
                frame: Default::default(),
            },
        ];
        let moved = pearl::Rect::new(2200., 300., 600., 400.);
        assert_eq!(
            placement_monitor(moved, Some("A"), &monitors).unwrap().name,
            "B"
        );
        let stale = pearl::Rect::new(100000., 100000., 100., 100.);
        assert_eq!(
            placement_monitor(stale, Some("B"), &monitors).unwrap().name,
            "B"
        );
        assert!(placement_monitor(stale, Some("B"), &[]).is_none());
    }

    #[test]
    fn a_prepared_target_on_another_output_is_not_admitted() {
        let monitors = [
            Monitor {
                name: "eDP-1".into(),
                rect: pearl::Rect::new(0., 0., 1920., 1200.),
                frame: Default::default(),
            },
            Monitor {
                name: "DP-1".into(),
                rect: pearl::Rect::new(1920., 0., 3440., 1440.),
                frame: Default::default(),
            },
        ];
        // The compositor's bootstrap pose on the active (left) output.
        let left = pearl::Rect::new(10., 50., 1100., 590.);
        let on_right = pearl::Rect::new(3000., 300., 1100., 590.);
        assert!(!same_output(left, on_right, &monitors));
        // Placed on the panel's own output first: a release there is admitted.
        let placed = pearl::Rect::new(3090., 40., 1100., 590.);
        assert!(same_output(placed, on_right, &monitors));
        // An unknown pose is never trusted.
        let lost = pearl::Rect::new(-9000., -9000., 10., 10.);
        assert!(!same_output(lost, on_right, &monitors));
        assert!(!same_output(placed, on_right, &[]));
    }

    #[test]
    fn dock_transition_interpolates_monotonically_and_reaches_the_policy_endpoint() {
        let from = pearl::Rect::new(1400., 500., 600., 400.);
        let to = pearl::Rect::new(0., 70., 600., 400.);
        let mut previous = from;
        for progress in [0.25, 0.5, 0.75, 1.0] {
            let current = interpolate_dock_rect(from, to, progress);
            assert!(current.x <= previous.x);
            assert!(current.y <= previous.y);
            previous = current;
        }
        assert_eq!(previous, to);
        assert_eq!(interpolate_dock_rect(from, to, 0.), from);
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Every field a test can build, set from `n` and distinct for odd and even `n`.
    fn marked(n: u64) -> PanelState {
        let odd = n % 2 == 1;
        let kind = if odd {
            RendererKind::Cpu
        } else {
            RendererKind::FemtovgGl
        };
        let spec = PanelSpec {
            engages_decorations: odd,
            overlay: false,
            retain_when_closed: false,
            passive: false,
            keyboard_focus: false,
            text_focus_only: false,
            initial_open: false,
            factory: std::sync::Arc::new(|_| Err("unused".into())),
            fallback: Scene::empty(1., 1.),
            fallback_factory: None,
            renderer: RendererKind::Cpu,
            position: None,
            app: None,
            window: None,
        };
        let at = Rect::new(n as f32, 0., 1., 1.);
        let mut p = PanelState::empty(n, Some(n.to_string()), Some(spec));
        p.center = Some(n as f32);
        p.origin = Some((at, n as f32));
        p.anchor = Some(PanelAnchor {
            rect: at,
            edge: bead_core::Edge::Top,
        });
        p.canvas_owner = Some(n);
        p.close_epoch = n;
        p.cover = Some((n, Vec::new()));
        p.dock_transition = Some(DockTransition {
            from: Default::default(),
            animation_id: n.to_string(),
            started: odd,
        });
        (p.ready, p.resuming, p.close_heard) = (odd, odd, odd);
        p.open_extent = Some((n as u32, n as u32));
        (p.fallback_ready, p.reload_pending, p.target) = (odd, odd, odd);
        p.open = Some(protocols::PanelOpen {
            epoch: n,
            requested: Instant::now(),
            cold: odd,
            name: n.to_string(),
            content: odd,
            resume_ms: 0.,
            first_frame_seen: odd,
            content_committed: odd,
        });
        (p.gpu_suspended, p.snapshot_pending, p.ambient) = (odd, odd, odd);
        #[cfg(feature = "native-gl")]
        {
            p.cpu_cached = odd;
            p.gl_prewarm_error = Some(n.to_string());
        }
        p.ui_serial = n;
        p.frame_until = Some(n as f64);
        p.slide_reported = Some(odd);
        p.option_companion = Some((Scene::empty(1., 1.), kind));
        (p.lazy_gl, p.release_timer) = (odd, odd);
        p.pearl = Some(Info {
            id: n as u32,
            kind: Kind::Pearl,
            rect: Default::default(),
        });
        p.reserved_pearl_id = Some(n as u32);
        (p.prewarm_attempted, p.promotion_pending) = (odd, odd);
        p.hover_opened = Some(n.to_string());
        p.handover.moved = Some(odd);
        p.body_hovered = odd;
        p.window_gate = Some(n);
        p.home = Some(n.to_string());
        if odd {
            let curve = bead_core::animation::Curve::EaseOut;
            p.animations.target("mark", 1., 0., 0., curve);
            let renderer = bead_render::renderer(RendererKind::Cpu).unwrap();
            p.companion = Some((Scene::empty(1., 1.), renderer, kind));
            p.policy.frame(0., false);
            let grace = Duration::from_secs(60);
            p.exit
                .update(true, (false, false), false, Instant::now(), grace);
        }
        p
    }
    /// One entry per field. Exhaustive (no `..`): a new field must be listed here, or named `_`
    /// below with its reason, before this compiles.
    pub(super) fn fingerprint(p: &PanelState) -> Vec<String> {
        let PanelState {
            // A live source and Wayland objects: a unit test cannot build them.
            runtime: _,
            output: _,
            scale: _,
            dismiss: _,
            tab: _,
            epoch,
            name,
            center,
            origin,
            anchor,
            canvas_owner,
            close_epoch,
            cover,
            dock_transition,
            ready,
            resuming,
            close_heard,
            open_extent,
            fallback_ready,
            reload_pending,
            target,
            open,
            gpu_suspended,
            #[cfg(feature = "native-gl")]
            cpu_cached,
            snapshot_pending,
            ambient,
            ui_serial,
            #[cfg(feature = "native-gl")]
            gl_prewarm_error,
            animations,
            frame_until,
            slide_reported,
            companion,
            policy,
            spec,
            option_companion,
            lazy_gl,
            release_timer,
            pearl,
            reserved_pearl_id,
            prewarm_attempted,
            promotion_pending,
            hover_opened,
            handover,
            exit,
            body_hovered,
            window_gate,
            home,
        } = p;
        let open = open.as_ref().map(|o| (o.epoch, o.cold, &o.name, o.content));
        #[allow(unused_mut)]
        let mut fields = vec![
            format!("{epoch}"),
            format!("{name:?}"),
            format!("{center:?}"),
            format!("{origin:?}"),
            format!("{anchor:?}"),
            format!("{canvas_owner:?}"),
            format!("{close_epoch}"),
            format!("{:?}", cover.as_ref().map(|(serial, _)| serial)),
            format!("{:?}", dock_transition.as_ref().map(|t| &t.animation_id)),
            format!("{ready}"),
            format!("{resuming}"),
            format!("{close_heard}"),
            format!("{open_extent:?}"),
            format!("{fallback_ready}"),
            format!("{reload_pending}"),
            format!("{target}"),
            format!("{open:?}"),
            format!("{gpu_suspended}"),
            format!("{snapshot_pending}"),
            format!("{ambient}"),
            format!("{ui_serial}"),
            format!("{}", animations.value("mark", 1e9).is_some()),
            format!("{frame_until:?}"),
            format!("{slide_reported:?}"),
            format!("{:?}", companion.as_ref().map(|c| c.2)),
            format!("{}", policy.needs_warmup()),
            format!("{:?}", spec.as_ref().map(|s| s.engages_decorations)),
            format!("{:?}", option_companion.as_ref().map(|c| c.1)),
            format!("{lazy_gl}"),
            format!("{release_timer}"),
            format!("{:?}", pearl.as_ref().map(|i| i.id)),
            format!("{reserved_pearl_id:?}"),
            format!("{prewarm_attempted}"),
            format!("{promotion_pending}"),
            format!("{hover_opened:?}"),
            format!("{handover:?}"),
            format!("{}", exit.deadline().is_some()),
            format!("{body_hovered}"),
            format!("{window_gate:?}"),
            format!("{home:?}"),
        ];
        #[cfg(feature = "native-gl")]
        fields.extend([format!("{cpu_cached}"), format!("{gl_prewarm_error:?}")]);
        fields
    }
    #[test]
    fn a_swap_moves_every_panel_field_and_leaves_none_behind() {
        let (one, two) = (fingerprint(&marked(1)), fingerprint(&marked(2)));
        for (i, (a, b)) in one.iter().zip(&two).enumerate() {
            assert_ne!(a, b, "field {i} is marked distinctly");
        }
        let (mut resident, mut surfaces) = (marked(1), Vec::new());
        let mut slot = Group {
            panel: marked(2),
            surfaces: Vec::new(),
            shelved: None,
        };
        swap_panel(&mut resident, &mut surfaces, &mut slot);
        assert_eq!(fingerprint(&resident), two, "the slot's panel is in place");
        assert_eq!(
            fingerprint(&slot.panel),
            one,
            "the resident's waits in the slot"
        );
    }
}
