// SPDX-License-Identifier: MIT
//! B0518: app groups. A view whose [`PanelSpec::app`] is set opens in its app's docked group, a
//! slot beside pearls and guides (`Kind::Docked`), so several apps stay open at once. All views of
//! one app share that group and its one live source; opening another view of it navigates inside
//! it. Views without an app (popouts) keep the one resident panel, which no group ever touches.
//! A group is a slot that is not detached: it keeps the docked behaviours (reveal, lip tab, outside
//! dismissal, keep-alive and warm park) and none of a pearl's (float, place, detach events). Its
//! timers find it by its epoch (`with_epoch`), and its host hears `PanelOpened`/`PanelClosed`.
//!
//! B0521: a group has one form at a time: closed (parked or cold), docked (`Kind::Docked`, a
//! layer) or window (`Kind::Window`, an xdg toplevel). A switch moves the live source, so the
//! factory runs once per cold start. On a detach the old state leaves in a slot of its own
//! (`Kind::Retiring`) with its layer; a Super-drag lifts a docked group first (`Kind::Lifted`).
use super::*;

/// Where a request for a view runs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Serve {
    /// The panel in place now: the resident at the top level, or the view's own group.
    Here,
    /// The resident, asked for from inside a group, where it is out of reach.
    Resident,
    Group(u32),
    /// The view's app has no group yet.
    New,
}

/// `here`: the app of the docked group in place (`None` at the top level); `app`: the view's.
pub(crate) fn serve(here: Option<&str>, app: Option<&str>, slots: &[Group]) -> Serve {
    match app {
        _ if here == app => Serve::Here,
        None => Serve::Resident,
        Some(app) => slots
            .iter()
            .find(|g| g.app() == Some(app))
            .and_then(Group::id)
            .map_or(Serve::New, Serve::Group),
    }
}

/// What a group's host hears when its (open, view) changed. `window`: (it was a window, it is one
/// now).
pub(crate) fn group_events(
    before: (bool, Option<&str>),
    after: (bool, Option<&str>),
    window: (bool, bool),
) -> Vec<UiEvent> {
    let mut events = Vec::new();
    if before != after {
        if let (true, Some(view)) = before {
            events.push(UiEvent::PanelClosed { view: view.into() });
        }
        if let (true, Some(view)) = after {
            // B0549: a window that switched views while open is still one (an open as a window
            // has its form from `move_form`). B0554: it says it switched; a docked group that
            // opened another view as a window did not (`move_form` told its host).
            if window == (true, true) && before.0 {
                events.push(UiEvent::PanelForm {
                    view: view.into(),
                    window: true,
                    switched: true,
                });
            }
            events.push(UiEvent::PanelOpened { view: view.into() });
        }
    }
    events
}
/// B0554: what the host hears when a group's form moves (`form_changed`: an open as a window, a
/// restore, a detach, a dock): a created window, never a switch of views (`group_events`).
pub(crate) fn moved_form(view: String, window: bool) -> UiEvent {
    UiEvent::PanelForm {
        view,
        window,
        switched: false,
    }
}
/// B0554: a `window` request for another view of an open window switches its view: the host
/// hears that switch (`group_events`), not a moved form.
pub(crate) fn switches_window(panel: &PanelState, same_view: bool) -> bool {
    panel.target && panel.windowed() && !same_view
}
/// B0552: a window whose (open, view) changed saves the store, so a restart brings back the view
/// it shows: a navigation or an in-place restart moves no form, so `form_changed` never saved it.
pub(crate) fn saves_store(
    before: (bool, Option<&str>),
    after: (bool, Option<&str>),
    window: bool,
) -> bool {
    window && before != after
}

/// B0521: what `bead.panel window|dock|form-toggle` does to a view's group. `form`: `None` while
/// no live source shows the view (closed), else whether it is a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FormMove {
    Stay,
    /// Closed: open as a window, warm from the park if it can.
    Open,
    Detach,
    Dock,
}
pub(crate) fn form_move(method: &str, form: Option<bool>) -> Result<FormMove, String> {
    match (method, form) {
        ("window", Some(true)) | ("dock", Some(false)) => Ok(FormMove::Stay),
        ("window" | "form-toggle", None) => Ok(FormMove::Open),
        ("window" | "form-toggle", Some(false)) => Ok(FormMove::Detach),
        ("dock" | "form-toggle", Some(true)) => Ok(FormMove::Dock),
        ("dock", None) => Err(NOT_A_WINDOW.into()),
        _ => Err("unknown panel method".into()),
    }
}
pub(crate) const NOT_A_WINDOW: &str = "panel is not a window";
/// The form `bead.panel state` reports for a live group.
pub(crate) fn form_name(panel: &PanelState) -> &'static str {
    if panel.windowed() { "window" } else { "dock" }
}
/// B0521: a detach MOVES the live source: the group's next state takes it with its epoch (so
/// its worker's events find it), its view and its output. `old` keeps the scene, renderer and
/// surfaces it leaves on; `rect` is the docked body, the window's preferred size.
pub(crate) fn successor(old: &mut PanelState, kind: Kind, rect: pearl::Rect) -> PanelState {
    let mut next = PanelState::empty(old.epoch, old.name.clone(), old.spec.clone());
    next.runtime = old.runtime.take();
    next.pearl = old.pearl.map(|info| Info { kind, rect, ..info });
    next.output = old.output.clone();
    next.scale = old.scale.clone();
    next.center = old.center;
    next.canvas_owner = old.canvas_owner;
    next
}
/// B0521: the form a request finds (`form_move`): `None` unless the group is open on `view`.
/// A closed group that is still alive (keep-alive, prepared) opens like any closed one, so its
/// source hears the open.
pub(crate) fn form_of(panel: &PanelState, same_view: bool) -> Option<bool> {
    (panel.runtime.is_some() && panel.target && same_view).then(|| panel.windowed())
}
/// B0521: a window's close request parks its group as a closed docked panel parks: docked
/// again, and without the window's extent, so the next open sizes its layer from docked content.
pub(crate) fn park(panel: &mut PanelState) {
    if panel.windowed() {
        panel.open_extent = None;
    }
    panel.target = false;
    panel.open = None;
    if let Some(info) = &mut panel.pearl {
        info.kind = Kind::Docked;
    }
}
/// B0521: the output a window docks back on: its own while that is live, else the one a fresh
/// open would take (`preferred`), else any. `None`: no output, so it stays a window.
pub(crate) fn dock_output<O: PartialEq + Clone>(
    own: Option<&O>,
    preferred: Option<&O>,
    live: &[O],
) -> Option<O> {
    let is_live = |o: &&O| live.contains(o);
    let chosen = own.filter(is_live).or(preferred.filter(is_live));
    chosen.or(live.first()).cloned()
}
/// B0533: how a remembered entry comes back at start. The store has no form field: a view with a
/// window form is a window, also when an older pearl entry names it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Restore {
    Window,
    Pearl,
    /// An unknown view, or an app's docked view: docked panels are never restored.
    Skip,
}
pub(crate) fn restore_as(spec: Option<&PanelSpec>) -> Restore {
    match spec {
        // Only an app's view has a window form (as `bead.panel window` requires).
        Some(spec) if spec.window.is_some() && spec.app.is_some() => Restore::Window,
        Some(spec) if spec.app.is_none() => Restore::Pearl,
        _ => Restore::Skip,
    }
}
/// B0533: outputs are announced one by one at start, so a window waits for its own output and
/// takes another only once the start has `settled` (`RESTORE_SETTLE`). A pearl always waits.
pub(crate) fn restores_now(restore: Restore, own: bool, any: bool, settled: bool) -> bool {
    match restore {
        Restore::Window => own || (settled && any),
        Restore::Pearl => own,
        Restore::Skip => true,
    }
}
/// B0552: under a hidden shell only an xdg toplevel comes back, as an app window would: a window
/// form, or a pearl while pearls are native xdg toplevels (`xdg`). A layer pearl (a promoted one
/// too) waits for the show, with the shell's own layers.
pub(crate) fn restores_hidden(restore: Restore, xdg: bool) -> bool {
    match restore {
        Restore::Window => true,
        Restore::Pearl => xdg,
        Restore::Skip => false,
    }
}
pub(crate) const RESTORE_SETTLE: Duration = Duration::from_secs(1);
/// B0533: an open window form is remembered; a docked or closed group is not.
pub(crate) fn remembered(panel: &PanelState) -> bool {
    panel.windowed() && panel.target && panel.runtime.is_some()
}
/// B0520: an app group docked on an output that goes is released like the resident there, so its
/// host hears `PanelClosed` and a closed one parks warm. Other slots are dropped as before.
pub(crate) fn closes_with_output(panel: &PanelState, on_output: bool) -> bool {
    on_output && panel.grouped() && !panel.windowed()
}
/// B0520: with a slot in place the resident and the other slots are out of sight, so whether the
/// shared GL or GPU device can shut down is decided at the top level, never from inside one.
#[cfg(any(feature = "native-gl", feature = "wgpu", test))]
pub(crate) fn hides_other_panels(panel: &PanelState) -> bool {
    panel.pearl.is_some()
}
/// B0520: a lip may open by hover only if every open docked panel allows it (`allowed` is the
/// host's answer for one open view, or for none open).
pub(crate) fn hover_allowed<'a>(
    open: impl Iterator<Item = Option<&'a str>>,
    allowed: impl Fn(Option<&str>) -> bool,
) -> bool {
    let mut open = open.peekable();
    if open.peek().is_none() {
        return allowed(None);
    }
    open.all(allowed)
}
/// B0534: a hidden shell draws none of its layers, but a window form stays open and draws.
pub(crate) fn hidden_skips(hidden: bool, window: bool) -> bool {
    hidden && !window
}
/// B0540: the groups a shell hide closes: docked ones, also one a Super-drag lifted (its close
/// ends the drag). A window stays open; a retiring layer goes on its own timer.
pub(crate) fn hides_with_shell(panel: &PanelState) -> bool {
    panel.grouped() && !panel.windowed()
}
/// B0540: a close settled under a hidden shell never drew its motion, which still stands open: it
/// takes its closed pose, as a release does, so the next open slides in again. B0547: the open
/// pose it had is returned, for the show to put back.
pub(crate) fn hidden_close_pose(panel: &mut PanelState) -> bead_core::animation::Animations {
    std::mem::take(&mut panel.animations)
}
/// B0547: what a hide closed, for the show to put back as it was.
#[derive(Default)]
pub(crate) struct Hidden {
    /// The open docked groups, in slot order.
    groups: Vec<Closed>,
    /// The keyboard order then, oldest first: a group's view (None: the resident), and whether a
    /// press focused it.
    focus: Vec<(Option<String>, bool)>,
}
impl Hidden {
    /// The groups `which` picks leave the show's reopen: a request made while hidden (an IPC open,
    /// close or form, a host's close, a withdrawn offer) decides for them.
    pub(crate) fn take(&mut self, which: impl Fn(&Closed) -> bool) -> Vec<Closed> {
        let (taken, kept) = std::mem::take(&mut self.groups)
            .into_iter()
            .partition(which);
        self.groups = kept;
        taken
    }
}
/// B0547: an offer withdrawn while hidden takes the group it opened (ambient) with it, as it would
/// have closed it shown.
pub(crate) fn offer_withdrawn(closed: &Closed, view: &str) -> bool {
    closed.ambient && closed.view == view
}
/// B0555: a group's view asking to retire is the user's decision only while the group is open. A
/// view the hide just closed asks the same on hearing its close, and the show still reopens it.
pub(crate) fn retire_decides(panel: &PanelState) -> bool {
    panel.grouped() && panel.target
}
/// B0547: an open docked group a hide closed.
pub(crate) struct Closed {
    pub(crate) view: String,
    output: String,
    center: Option<f32>,
    anchor: Option<PanelAnchor>,
    origin: Option<(Rect, f32)>,
    ambient: bool,
    /// For a rebuild: its park may be gone by the show.
    saved: serde_json::Value,
    /// Its open pose (`hidden_close_pose`), so it shows at once, as the resident does.
    pose: bead_core::animation::Animations,
}
/// B0547: an open group the hide is about to close, as the show needs it (`output`: its name).
pub(crate) fn closed_group(panel: &PanelState, output: String) -> Option<Closed> {
    let saved = panel.runtime.as_ref().map(|source| source.saved_state());
    Some(Closed {
        view: panel.name.clone().filter(|_| panel.target)?,
        output,
        center: panel.center,
        anchor: panel.anchor,
        origin: panel.origin,
        ambient: panel.ambient,
        saved: saved.unwrap_or_default(),
        pose: Default::default(),
    })
}
/// B0547: a group the show reopened takes back its open pose and its place; rebuilt cold, it
/// returns the state it saved, for its view to hear as `Restore`.
pub(crate) fn reopened(panel: &mut PanelState, closed: Closed) -> Option<serde_json::Value> {
    (panel.animations, panel.origin) = (closed.pose, closed.origin);
    panel.ambient = closed.ambient;
    let cold = panel.open.as_ref().is_some_and(|open| open.cold);
    cold.then_some(closed.saved)
}
/// B0547: the keyboard order by view (None: the resident), as a warm reopen may take a new slot.
fn focus_views(order: Vec<(u32, bool)>, slots: &[Group]) -> Vec<(Option<String>, bool)> {
    let slot = |key| slots.iter().find(|g| g.id() == Some(key));
    let view = |key| match key {
        0 => Some(None),
        key => Some(Some(slot(key)?.panel.name.clone()?)),
    };
    let views = order
        .into_iter()
        .map(|(key, pressed)| Some((view(key)?, pressed)));
    views.flatten().collect()
}
/// B0547: and back, after the show: each view's panel, if it is open in the focus stack again.
fn focus_keys<'a>(
    views: Vec<(Option<String>, bool)>,
    resident: &'a PanelState,
    slots: &'a [Group],
) -> Vec<(u32, &'a PanelState, bool)> {
    let key = |view: Option<String>| match view {
        None => Some((0, resident)),
        Some(view) => {
            let named = |g: &&Group| g.panel.name.as_deref() == Some(view.as_str());
            let g = slots.iter().find(|g| g.panel.docked() && named(g))?;
            Some((g.id()?, &g.panel))
        }
    };
    let keys = views.into_iter().filter_map(|(view, pressed)| {
        let (key, p) = key(view).filter(|(_, p)| p.target && p.dismiss.is_some())?;
        Some((key, p, pressed))
    });
    keys.collect()
}
/// B0534: a host transaction for `view` is heard by its app's group in any form (a window as the
/// docked group), and by any other panel only while it shows the view.
pub(crate) fn hears_view(panel: &PanelState, view: &str) -> bool {
    panel.docked() || panel.grouped() || panel.name.as_deref() == Some(view)
}
/// B0534: the size a window is laid out at before the compositor says one: the docked body it
/// came from, at least the form's minimum.
pub(crate) fn window_size(panel: &PanelState) -> Option<(u32, u32)> {
    let min = panel.spec.as_ref()?.window.as_ref()?.min;
    let body = panel
        .pearl
        .map_or((0., 0.), |info| (info.rect.w, info.rect.h));
    Some(((body.0 as u32).max(min.0), (body.1 as u32).max(min.1)))
}
/// B0534: the viewport an open starts with: a window's own size, so its first layout is the
/// window's; the output's for a docked panel.
pub(crate) fn open_viewport(panel: &PanelState, output: (u32, u32)) -> (u32, u32) {
    let window = window_size(panel).filter(|_| panel.windowed());
    window.unwrap_or(output)
}
/// B0589: a window draws its scene at the body's origin: its surface is the body, and the
/// compositor draws its border. A docked scene keeps a shadow margin (bead-ui's 32 px) in its
/// `bounds` origin, where a motion rests the offset, so both move; the extent stays, as a dock
/// back sizes its layer from it. A host that zeroed the offset already, or a scene without a
/// margin, ends the same.
pub(crate) fn at_window_origin(scene: &mut Scene) {
    (scene.bounds.x, scene.bounds.y) = (scene.bounds.x.max(0.), scene.bounds.y.max(0.));
    scene.offset = (0., 0.);
}
/// B0534: a resized or detached window draws again with the answer to the transaction sent at
/// its configure: every one in flight then was laid out for the old size or form.
pub(crate) fn gate_target((answered, in_flight): (u64, usize)) -> u64 {
    answered + in_flight as u64 + 1
}
pub(crate) fn gate_open(target: u64, answered: u64) -> bool {
    answered >= target
}
/// `PanelState::window_gate` of a detached window before its first configure: its source still
/// shows the dock layout. No answer count reaches it.
pub(crate) const DOCK_LAYOUT: u64 = u64::MAX;
/// The gate after a configure: one still `waiting` from an earlier configure stays, so a resize
/// whose answers lag a configure behind repaints with each of them; else the answer to `now`.
pub(crate) fn next_gate(waiting: Option<u64>, now: (u64, usize)) -> u64 {
    waiting.unwrap_or_else(|| gate_target(now))
}
/// A window opened as one, configured at the size it was opened with: nothing is sent, but until
/// its first scene is there its fallback (a docked panel's) must not be drawn in its place.
pub(crate) fn awaits_first_scene(panel: &PanelState) -> bool {
    !panel.ready || panel.resuming
}
/// B0521: a slot goes with its output, except a window: the compositor moves a toplevel to
/// another output, and its source and stores stay.
pub(crate) fn goes_with_output(panel: &PanelState, on_output: bool) -> bool {
    on_output && !panel.windowed()
}
/// How often a Lift looks for the window's first presented frame, and when it stops waiting.
const LIFT_POLL: Duration = Duration::from_millis(8);
const LIFT_GIVE_UP: Duration = Duration::from_secs(2);
/// B0521: when the layer a detach left behind goes: `None` now, else look again after that long.
/// Slide: once its close motion has unmapped it (`closed`; B0589: its window shows only then),
/// at the latest after `close`. Lift: `settle` after the window's first presented frame, never
/// before it; at once when the window is gone or never shows.
/// `presented`: `None` no window, `Some(None)` not presented yet, else how long ago it first was.
pub(crate) fn retire_after(
    style: FormStyle,
    close: Duration,
    presented: Option<Option<Duration>>,
    closed: bool,
    waited: Duration,
) -> Option<Duration> {
    let left = |total: Duration, spent: Duration| total.checked_sub(spent).filter(|d| !d.is_zero());
    match (style, presented) {
        (FormStyle::Slide, _) if closed => None,
        (FormStyle::Slide, _) => left(close, waited).map(|d| d.min(LIFT_POLL)),
        (FormStyle::Lift { .. }, None) => None,
        (FormStyle::Lift { .. }, Some(None)) => (waited < LIFT_GIVE_UP).then_some(LIFT_POLL),
        (FormStyle::Lift { settle }, Some(Some(ago))) => left(settle, ago),
    }
}
/// B0589: a Slide's layer still closing over its app's window (a Lift's pinned layer is open):
/// the window shows nothing until that layer has gone.
pub(crate) fn closes_over(layer: &PanelState, app: Option<&str>) -> bool {
    let retiring = layer.pearl.is_some_and(|info| info.kind == Kind::Retiring);
    let of = layer.spec.as_ref().and_then(|spec| spec.app.as_deref());
    retiring && !layer.target && app.is_some() && of == app
}
/// B0521: a Super-drag of a docked group ends in its window form when it is released away from
/// an edge; released at its own edge (or another output's) it docks back.
pub(crate) fn drag_detaches(outcome: &Outcome) -> bool {
    matches!(
        outcome,
        Outcome::Detach { dock: None, .. } | Outcome::Moved { .. }
    )
}
/// B0521: an app has one live group, so it is never docked and a window at once.
pub(crate) fn forms_exclusive(slots: &[Group]) -> bool {
    let apps: Vec<_> = slots.iter().filter_map(Group::app).collect();
    (1..apps.len()).all(|i| !apps[..i].contains(&apps[i]))
}

impl Group {
    /// The app a live group serves, in any form (`None` for a pearl, a guide or a layer on its
    /// way out).
    pub(crate) fn app(&self) -> Option<&str> {
        let spec = self.panel.spec.as_ref().filter(|_| self.panel.grouped());
        spec.and_then(|spec| spec.app.as_deref())
    }
}

impl App {
    /// The app of a configured view (`None`: a popout, or no view catalog).
    pub(crate) fn view_app(&self, view: Option<&str>) -> Option<String> {
        let (_, spec) = self.options.panels.as_ref()?.resolve(view).ok()?;
        spec.app.clone()
    }
    fn serve_view(&self, view: Option<&str>) -> Serve {
        if self.panel.detached() && !self.panel.grouped() {
            return Serve::Here; // a pearl or guide keeps its requests in place, as before
        }
        let here = self.panel.spec.as_ref().filter(|_| self.panel.grouped());
        let app = self.view_app(view);
        serve(
            here.and_then(|s| s.app.as_deref()),
            app.as_deref(),
            &self.slots,
        )
    }
    pub(crate) fn serves_view(&self, view: Option<&str>) -> bool {
        self.serve_view(view) == Serve::Here
    }
    /// Run `f` with the panel that serves `view` in place: its app's group (made first when
    /// `create`), or the resident. `None`: the app has no group and `!create`, or the resident was
    /// asked for from inside a group.
    pub(crate) fn in_view<R>(
        &mut self,
        view: Option<&str>,
        create: bool,
        f: impl FnOnce(&mut App) -> R,
    ) -> Option<R> {
        match self.serve_view(view) {
            Serve::Here => Some(f(self)),
            Serve::Resident => None,
            Serve::Group(id) => self.in_slot(id, f),
            Serve::New if create => {
                let (_, spec) = self.options.panels.as_ref()?.resolve(view).ok()?;
                let spec = spec.clone();
                self.pearl_seq += 1;
                let id = self.pearl_seq;
                let mut g = Group::empty(self.next_epoch(), None, Some(spec));
                g.panel.pearl = Some(Info {
                    id,
                    kind: Kind::Docked,
                    rect: Default::default(),
                });
                self.slots.push(g);
                self.in_slot(id, f)
            }
            Serve::New => None,
        }
    }
    /// With a group in place: tell its host what it shows now. True when that changed.
    /// `was_window`: it was a window before.
    pub(crate) fn group_shown(
        &mut self,
        (target, name): (bool, Option<String>),
        was_window: bool,
    ) -> bool {
        let before = (target, name.as_deref());
        let after = (self.panel.target, self.panel.name.as_deref());
        let window = self.panel.windowed();
        for event in group_events(before, after, (was_window, window)) {
            self.notify_panel_owner(event);
        }
        let changed = before != after;
        if saves_store(before, after, window) {
            self.schedule_pearl_save();
        }
        changed
    }
    /// A group opened, closed or switched views: the lips and the frame follow, from the top level.
    pub(crate) fn groups_changed(&mut self) {
        if self.panel.pearl.is_some() {
            return; // a nested slot: the outer swap redraws them
        }
        self.redraw_lips();
        if let Err(error) = self.sync_all_decorations() {
            self.fail(error);
        }
    }
    /// The docked panels lips and tabs belong to: the resident and every app group.
    pub(crate) fn docked_panels(&self) -> impl Iterator<Item = &PanelState> {
        let groups = self.slots.iter().map(|g| &g.panel);
        std::iter::once(&self.panel).chain(groups.filter(|p| p.docked()))
    }
    /// The app groups whose panel `f` picks.
    pub(crate) fn groups_where(&self, f: impl Fn(&PanelState) -> bool) -> Vec<u32> {
        let groups = self
            .slots
            .iter()
            .filter(|g| g.panel.docked() && f(&g.panel));
        groups.filter_map(Group::id).collect()
    }
    /// The open app groups on `output`.
    pub(crate) fn open_groups_on<'a>(
        &'a self,
        output: &'a wl_output::WlOutput,
    ) -> impl Iterator<Item = &'a PanelState> {
        let groups = self.slots.iter().map(|g| &g.panel);
        groups.filter(move |p| p.docked() && p.target && p.output.as_ref() == Some(output))
    }
    /// The output of the docked group a worker epoch belongs to, if it is one.
    pub(crate) fn docked_epoch_output(&self, epoch: u64) -> Option<Option<String>> {
        let g = self.slots.iter().find(|g| g.panel.epoch == epoch)?;
        g.panel
            .grouped()
            .then(|| g.panel.output.as_ref().map(|o| self.output_id(o)))
    }
    /// Every app group, for `bead.panel state`.
    pub(crate) fn group_listing(&self) -> Vec<serde_json::Value> {
        let groups = self.slots.iter().filter(|g| g.panel.grouped());
        groups
            .map(|g| {
                serde_json::json!({
                    "app": g.app(), "view": g.panel.name, "target_open": g.panel.target,
                    "form": form_name(&g.panel),
                    "output": g.panel.output.as_ref().map(|o| self.output_id(o)),
                })
            })
            .collect()
    }
    /// B0540: a shell hide closes its groups. A hidden shell draws no close motion, so each close
    /// settles at once as its last frame would (`unmap_closed_panel`: the tab goes, the layer
    /// unmaps, the park grace starts) and its motion takes the closed pose. The group parks warm
    /// once its worker has answered the close, as after any close.
    /// B0547: each open one is remembered (`Hidden`), with the keyboard order by view, as a warm
    /// reopen may take a new slot.
    pub(crate) fn hide_groups(&mut self) {
        let focus = focus_views(self.desk.focus.order(), &self.slots);
        self.hide_closed = Hidden {
            groups: Vec::new(),
            focus,
        };
        let groups = self.slots.iter().filter(|g| hides_with_shell(&g.panel));
        for id in groups.filter_map(Group::id).collect::<Vec<_>>() {
            let closed = self.in_slot(id, |app| {
                let output = app.panel.output.as_ref().map(|o| app.output_id(o));
                let closed = output.and_then(|output| closed_group(&app.panel, output));
                app.close_panel();
                let mapped = (app.surfaces.iter().enumerate())
                    .filter(|(_, s)| s.companion && !s.panel_unmapped)
                    .map(|(i, _)| i);
                for i in mapped.collect::<Vec<_>>() {
                    app.unmap_closed_panel(i);
                }
                let pose = hidden_close_pose(&mut app.panel);
                closed.map(|closed| Closed { pose, ..closed })
            });
            self.hide_closed.groups.extend(closed.flatten());
        }
    }
    /// B0547: the show reopens what the hide closed, as it was: each group on its output (one that
    /// went stays closed) where it was docked, warm from its park or rebuilt from its saved state,
    /// at its open pose; then the keyboard order of the hide comes back. Opens and closes made
    /// while hidden were taken out (`forget_closed`).
    pub(crate) fn show_groups(&mut self) {
        let hidden = std::mem::take(&mut self.hide_closed);
        self.reopen_groups(hidden.groups);
        let keys = focus_keys(hidden.focus, &self.panel, &self.slots).into_iter();
        let order = keys.filter_map(|(key, p, pressed)| Some((key, p.output.clone()?, pressed)));
        let order: Vec<_> = order.collect();
        self.desk.focus.restore(order);
    }
    pub(crate) fn reopen_groups(&mut self, groups: Vec<Closed>) {
        for closed in groups {
            if !(self.output.outputs()).any(|o| self.output_id(&o) == closed.output) {
                continue;
            }
            let view = closed.view.clone();
            let (output, center, anchor) = (closed.output.clone(), closed.center, closed.anchor);
            let reopen = |app: &mut App| {
                app.request_panel_anchored(Some(&view), Some(&output), true, center, anchor)?;
                if let Some(saved) = reopened(&mut app.panel, closed) {
                    app.panel_ui(UiEvent::Restore(saved));
                }
                Ok::<_, String>(())
            };
            if let Some(Err(error)) = self.in_view(Some(&view), true, reopen) {
                eprintln!("PANEL_SHOW_ERROR view={view} {error}");
            }
        }
    }
    /// B0547: `view`'s app's group leaves the show's reopen (`Hidden::take`).
    pub(crate) fn hold_closed(&mut self, view: Option<&str>) -> Vec<Closed> {
        let app = self.view_app(view);
        let mut hidden = std::mem::take(&mut self.hide_closed);
        let held = hidden.take(|c| app.is_some() && self.view_app(Some(&c.view)) == app);
        self.hide_closed = hidden;
        held
    }
    /// Close the open groups whose view `keep` refuses.
    pub(crate) fn close_groups(&mut self, keep: impl Fn(&str) -> bool) {
        let ids = self.groups_where(|p| p.target && !p.name.as_deref().is_some_and(&keep));
        for id in ids {
            self.in_slot(id, |app| app.close_panel());
        }
    }
}

/// The resident and every app group, mutably, from the two fields that hold them.
pub(crate) fn docked_mut<'a>(
    panel: &'a mut PanelState,
    slots: &'a mut [Group],
) -> impl Iterator<Item = &'a mut PanelState> {
    let groups = slots.iter_mut().map(|g| &mut g.panel);
    std::iter::once(panel).chain(groups.filter(|p| p.docked()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pearls::desk::{FocusStack, outside_closes, press_closes_popout};
    use crate::pearls::swap_tests::fingerprint;
    use bead_core::animation::Curve;
    use wayland_client::Proxy;

    /// A configure's size: 0 is an axis the compositor leaves to the client.
    fn size_of((w, h): (u32, u32)) -> (Option<std::num::NonZeroU32>, Option<std::num::NonZeroU32>) {
        (std::num::NonZeroU32::new(w), std::num::NonZeroU32::new(h))
    }

    /// Three apps (one with two views) and a popout.
    fn app_of(view: &str) -> Option<&'static str> {
        match view {
            "dashboard" | "dashboard-media" => Some("dashboard"),
            "control" => Some("control"),
            "launcher" => Some("bottom"),
            _ => None,
        }
    }
    const POPOUT: &str = "calendar";
    const APPS: [&str; 3] = ["dashboard", "control", "launcher"];
    const REVEAL: &str = "reveal";
    const MIN: (u32, u32) = (984, 650);
    const CLOSE: Duration = Duration::from_millis(860);
    const LIFT: FormStyle = FormStyle::Lift {
        settle: Duration::from_millis(150),
    };

    /// A view with one store (set by `Restore`), laid out at its viewport on every `Relayout`.
    /// `pinned`: an outside press does not close it.
    #[derive(Default)]
    struct Source {
        pinned: bool,
        store: String,
        /// The last `PanelDetached` it heard: its look.
        detached: bool,
        viewport: (u32, u32),
        laid_out: Vec<(u32, u32)>,
        /// B0540: it heard a close it has not answered yet, so it is not dormant (the worker's
        /// `pending`); `Reload` stands for its answer.
        owes: bool,
    }
    impl SceneSource for Source {
        fn watch(
            &mut self,
            _: Box<dyn Fn(Result<(), String>) + Send>,
        ) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
            match event {
                UiEvent::Restore(value) => self.store = value.to_string(),
                UiEvent::PanelDetached(detached) => self.detached = detached,
                UiEvent::Relayout => self.laid_out.push(self.viewport),
                UiEvent::PanelVisibility(false) => self.owes = true,
                UiEvent::Reload => self.owes = false,
                _ => {}
            }
            Ok(None)
        }
        fn viewport(&mut self, width: u32, height: u32) -> bool {
            std::mem::replace(&mut self.viewport, (width, height)) != (width, height)
        }
        fn validate(&self) -> Result<(), Box<dyn Error>> {
            Ok(())
        }
        fn state_summary(&self) -> String {
            let look = if self.detached { "window" } else { "dock" };
            let layouts = self.laid_out.len();
            let last = self.laid_out.last();
            format!("{} look={look} layouts={layouts} {last:?}", self.store)
        }
        fn commit(&mut self) -> bool {
            true
        }
        fn error_scene(&mut self, _: String) -> Scene {
            Scene::empty(1., 1.)
        }
        fn warm_retained_bytes(&self) -> Option<usize> {
            Some(1024)
        }
        fn dormant_ready(&self) -> bool {
            !self.owes
        }
        fn saved_state(&self) -> serde_json::Value {
            serde_json::from_str(&self.store).unwrap_or_default()
        }
        fn outside_dismiss(&self) -> bool {
            !self.pinned
        }
    }
    fn spec(view: &str) -> PanelSpec {
        PanelSpec {
            engages_decorations: false,
            overlay: false,
            retain_when_closed: false,
            passive: false,
            keyboard_focus: true,
            text_focus_only: false,
            initial_open: false,
            factory: std::sync::Arc::new(|_| Err("unused".into())),
            fallback: Scene::empty(1., 1.),
            fallback_factory: None,
            renderer: RendererKind::Cpu,
            position: None,
            app: app_of(view).map(str::to_owned),
            window: app_of(view).map(|app| WindowForm {
                app_id: format!("example.{app}"),
                title: app.into(),
                min: MIN,
                max: None,
            }),
        }
    }

    /// `App`'s dispatch in miniature: `in_view` (`serve`, then `swap_panel` around the request,
    /// `group_events` on the way out) and `with_epoch`, with the panel-state effects of
    /// `select_panel`, `start_panel`, `close_panel` and a keep-alive or park release. Every panel
    /// is on one output, an inert proxy.
    struct Desk {
        output: wl_output::WlOutput,
        focus: FocusStack<()>,
        resident: PanelState,
        surfaces: Vec<Surface>,
        slots: Vec<Group>,
        seq: u32,
        epochs: u64,
        factories: usize,
        warm: warm::Cache,
        heard: Vec<String>,
        /// The views of the windows the last store save held.
        saved: Vec<String>,
        now: f64,
    }
    impl Desk {
        fn new() -> Self {
            let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
            let connection = wayland_client::Connection::from_socket(client).unwrap();
            Self {
                output: wl_output::WlOutput::inert(connection.backend().downgrade()),
                focus: FocusStack::default(),
                resident: PanelState::empty(0, None, None),
                surfaces: Vec::new(),
                slots: Vec::new(),
                seq: 0,
                epochs: 0,
                factories: 0,
                warm: Default::default(),
                heard: Vec::new(),
                saved: Vec::new(),
                now: 0.,
            }
        }
        fn swapped<R>(&mut self, id: u32, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
            let at = self.slots.iter().position(|g| g.id() == Some(id))?;
            let mut g = self.slots.remove(at);
            let before = (g.panel.target, g.panel.name.clone());
            let was_window = g.panel.windowed();
            swap_panel(&mut self.resident, &mut self.surfaces, &mut g);
            let result = f(self);
            let before = (before.0, before.1.as_deref());
            let after = (self.resident.target, self.resident.name.as_deref());
            let window = self.resident.windowed();
            for event in group_events(before, after, (was_window, window)) {
                self.heard.push(format!("{event:?}"));
            }
            let save = saves_store(before, after, window);
            swap_panel(&mut self.resident, &mut self.surfaces, &mut g);
            if g.alive() {
                self.slots.insert(at, g);
            }
            // `schedule_pearl_save`: the windows the store holds, saved from the top level.
            if save {
                let windows = self.slots.iter().filter(|g| remembered(&g.panel));
                self.saved = windows.filter_map(|g| g.panel.name.clone()).collect();
            }
            Some(result)
        }
        fn in_view(&mut self, view: &str, create: bool, f: impl FnOnce(&mut Self)) -> bool {
            match serve(None, app_of(view), &self.slots) {
                Serve::Here | Serve::Resident => f(self),
                Serve::Group(id) => {
                    self.swapped(id, f);
                }
                Serve::New if create => {
                    self.seq += 1;
                    self.epochs += 1;
                    let mut g = Group::empty(self.epochs, None, Some(spec(view)));
                    g.panel.pearl = Some(Info {
                        id: self.seq,
                        kind: Kind::Docked,
                        rect: Default::default(),
                    });
                    self.slots.push(g);
                    self.swapped(self.seq, f);
                }
                Serve::New => return false,
            }
            true
        }
        fn with_epoch(&mut self, epoch: u64, f: impl FnOnce(&mut Self)) {
            if self.resident.epoch == epoch && self.resident.runtime.is_some() {
                return f(self);
            }
            let slot = self.slots.iter().find(|g| g.panel.epoch == epoch);
            if let Some(id) = slot.and_then(Group::id) {
                self.swapped(id, f);
            }
        }
        /// The panel in place takes `view` and opens it; its first frame is still to come.
        fn open_here(&mut self, view: &str) {
            if self.resident.name.as_deref() != Some(view) {
                if self.resident.announces_selection() {
                    self.heard
                        .push(format!("{:?}", UiEvent::PanelSelected(view.into())));
                }
                self.release_here(); // select_panel: the old view retires
                self.resident.name = Some(view.into());
            }
            let mut cold = false;
            if self.resident.runtime.is_none() {
                let warm = self.warm.take(false, view);
                cold = warm.is_none();
                self.factories += usize::from(cold);
                self.epochs += 1;
                // start_panel: a warm source keeps its epoch.
                self.resident.epoch = warm.as_ref().map_or(self.epochs, |entry| entry.epoch);
                let cold = || Box::<Source>::default() as Box<dyn SceneSource>;
                self.resident.runtime = Some(warm.map_or_else(cold, |entry| entry.source));
            }
            self.resident.target = true;
            self.resident.next_close(&mut self.epochs);
            self.resident.close_heard = false;
            // A panel that takes the keyboard: its catcher record, and on top of the focus stack.
            self.resident.output = Some(self.output.clone());
            let output = self.output.clone();
            self.resident.dismiss = Some(crate::panel::Dismiss { output });
            self.focus
                .push(self.resident.pearl.map_or(0, |info| info.id), ());
            self.resident.open = Some(protocols::PanelOpen {
                epoch: self.resident.epoch,
                requested: std::time::Instant::now(),
                cold,
                name: view.into(),
                content: false,
                resume_ms: 0.,
                first_frame_seen: false,
                content_committed: false,
            });
            let now = self.now;
            let reveal = &mut self.resident.animations;
            reveal.open_to(REVEAL, true, now, 0.36, Curve::Standard);
        }
        fn close_here(&mut self) {
            let now = self.now;
            self.resident.dismiss = None;
            self.resident.target = false;
            self.resident.next_close(&mut self.epochs);
            self.resident.open = None;
            self.resident.close_heard = true;
            let reveal = &mut self.resident.animations;
            reveal.open_to(REVEAL, false, now, 0.36, Curve::Standard);
        }
        /// release_panel: a closed source parks warm by its view; the panel state empties.
        fn release_here(&mut self) {
            if let Some(source) = self.resident.runtime.take()
                && let Some(name) = self.resident.name.clone()
            {
                let epoch = self.resident.epoch;
                self.warm
                    .park_closed(false, name, epoch, source, 1 << 20, true);
            }
            self.resident.target = false;
            self.resident.open = None;
            self.resident.animations = Default::default();
            self.epochs += 1;
            self.resident.epoch = self.epochs;
        }
        fn open(&mut self, view: &str) {
            self.in_view(view, true, |desk| desk.open_here(view));
        }
        /// IPC `window|dock|form-toggle <view>`: `App::move_form` in miniature.
        fn form(&mut self, method: &str, view: &str, style: FormStyle) -> Result<(), String> {
            let mut result = Err(NOT_A_WINDOW.to_owned());
            self.in_view(view, method != "dock", |desk| {
                result = desk.form_here(method, view, style)
            });
            assert!(forms_exclusive(&self.slots), "never two forms of one app");
            result
        }
        fn form_here(&mut self, method: &str, view: &str, style: FormStyle) -> Result<(), String> {
            let here = &mut self.resident;
            let same = here.name.as_deref() == Some(view);
            let moved = form_move(method, form_of(here, same))?;
            let switch = moved == FormMove::Open && switches_window(here, same);
            match moved {
                FormMove::Stay => {}
                FormMove::Open => {
                    here.pearl.as_mut().unwrap().kind = Kind::Window;
                    self.open_here(view);
                    // start_panel: the form and the window's viewport, then the first transaction.
                    let (w, h) = open_viewport(&self.resident, (2560, 1440));
                    let source = self.resident.runtime.as_mut().unwrap();
                    source.viewport(w, h);
                    source.stage(UiEvent::PanelDetached(true)).unwrap();
                    source.stage(UiEvent::Relayout).unwrap();
                }
                FormMove::Detach => self.detach_here(style),
                FormMove::Dock => {
                    // dock_here: the same state docks, and its reveal runs from closed.
                    here.pearl.as_mut().unwrap().kind = Kind::Docked;
                    here.animations = Default::default();
                    let now = self.now;
                    let reveal = &mut self.resident.animations;
                    reveal.open_to(REVEAL, true, now, 0.36, Curve::Standard);
                }
            }
            if moved != FormMove::Stay && !switch {
                // form_changed: the host hears the form.
                let event = moved_form(view.into(), self.resident.windowed());
                self.heard.push(format!("{event:?}"));
            }
            Ok(())
        }
        /// detach_here: `retire_layer`, `successor`, the old state in a slot of its own, then
        /// `attach_here`, which starts no source: the one that moved is all the window has.
        fn detach_here(&mut self, style: FormStyle) {
            let now = self.now;
            match style {
                FormStyle::Lift { .. } => self.resident.cover = Some((u64::MAX, Vec::new())),
                FormStyle::Slide => {
                    self.resident.target = false;
                    let reveal = &mut self.resident.animations;
                    reveal.open_to(REVEAL, false, now, 0.36, Curve::Standard);
                }
            }
            let next = successor(&mut self.resident, Kind::Window, Default::default());
            let mut retiring = Group {
                panel: std::mem::replace(&mut self.resident, next),
                surfaces: Vec::new(),
                shelved: None,
            };
            self.seq += 1;
            self.epochs += 1;
            retiring.panel.epoch = self.epochs;
            retiring.panel.pearl = Some(Info {
                id: self.seq,
                kind: Kind::Retiring,
                rect: Default::default(),
            });
            self.slots.push(retiring);
            self.resident.target = true;
        }
        /// The retire timer: the layer a detach left behind goes when `retire_after` says so.
        fn retire(&mut self, style: FormStyle, presented: Option<Duration>, waited: Duration) {
            let window = self.slots.iter().any(|g| g.panel.windowed());
            if retire_after(style, CLOSE, window.then_some(presented), false, waited).is_none() {
                self.slots.retain(|g| g.panel.grouped());
            }
        }
        fn retiring(&self) -> Option<&PanelState> {
            let left = |g: &&Group| g.panel.docked() && !g.panel.grouped();
            self.slots.iter().find(left).map(|g| &g.panel)
        }
        /// A window's close request: `park_here`.
        fn close_window(&mut self, view: &str) {
            self.in_view(view, false, |desk| {
                if desk.resident.windowed() {
                    let source = desk.resident.runtime.as_mut().unwrap();
                    source.stage(UiEvent::PanelDetached(false)).unwrap();
                }
                park(&mut desk.resident);
                desk.release_here();
            });
        }
        /// window_configure: the source lays out at the configured size.
        fn configure(&mut self, view: &str, width: u32, height: u32) {
            let size = (width, height);
            self.in_view(view, false, |desk| {
                let min = desk
                    .resident
                    .spec
                    .as_ref()
                    .unwrap()
                    .window
                    .as_ref()
                    .unwrap()
                    .min;
                let (w, h) = crate::window::configured_size(size_of(size), None, (0, 0), min);
                let source = desk.resident.runtime.as_mut().unwrap();
                if source.viewport(w, h) {
                    source.stage(UiEvent::PanelDetached(true)).unwrap();
                    source.stage(UiEvent::Relayout).unwrap();
                }
            });
        }
        fn stage(&mut self, view: &str, event: UiEvent) {
            self.in_view(view, false, |desk| {
                let source = desk.resident.runtime.as_mut().unwrap();
                source.stage(event).unwrap();
            });
        }
        fn summary(&self, view: &str) -> String {
            let source = self.panel(view).and_then(|p| p.runtime.as_ref());
            source.map_or_else(String::new, |source| source.state_summary())
        }
        fn form_of(&self, view: &str) -> Option<&'static str> {
            let live = self.panel(view).filter(|p| p.runtime.is_some());
            live.map(form_name)
        }
        fn close(&mut self, view: &str) {
            self.in_view(view, false, |desk| desk.close_here());
        }
        /// `bake_panel_fallback`'s channel callback, at the top level: the bake lands by its epoch.
        fn fallback_baked(&mut self, token: (u64, u64)) -> bool {
            let current = std::cell::Cell::new(false);
            let land = |desk: &mut Desk| {
                let p = &desk.resident;
                let now = (p.epoch, p.close_epoch);
                current.set(crate::panel::baked_fallback_current(
                    token, now, p.target, p.ready,
                ));
            };
            self.with_epoch(token.0, land);
            current.get()
        }
        /// `App::hide_groups`: each group `hides_with_shell` picks closes as `close_panel` leaves
        /// it (its worker hears the close; its motion is a draw's to move, and none comes), takes
        /// `hidden_close_pose` and stays in its slot. No surfaces: the settle is not modelled.
        /// B0547: each open one is remembered (`closed_group`), with the keyboard order by view.
        fn hide(&mut self) -> Hidden {
            let mut hidden = Hidden {
                groups: Vec::new(),
                focus: focus_views(self.focus.order(), &self.slots),
            };
            let groups = self.slots.iter().filter(|g| hides_with_shell(&g.panel));
            for id in groups.filter_map(Group::id).collect::<Vec<_>>() {
                let closed = self.swapped(id, |desk| {
                    let closed = closed_group(&desk.resident, "A".into());
                    let here = &mut desk.resident;
                    (here.target, here.open, here.dismiss) = (false, None, None);
                    let source = here.runtime.as_mut().unwrap();
                    source.stage(UiEvent::PanelVisibility(false)).unwrap();
                    let pose = hidden_close_pose(&mut desk.resident);
                    closed.map(|closed| Closed { pose, ..closed })
                });
                hidden.groups.extend(closed.flatten());
            }
            hidden
        }
        /// `App::show_groups`: each group the hide closed opens as an open does, then takes back
        /// what `reopened` gives (a cold one hears its saved state); then the keyboard order.
        fn show(&mut self, hidden: Hidden) {
            for closed in hidden.groups {
                let view = closed.view.clone();
                self.in_view(&view, true, |desk| {
                    desk.open_here(&view);
                    if let Some(saved) = reopened(&mut desk.resident, closed) {
                        let source = desk.resident.runtime.as_mut().unwrap();
                        source.stage(UiEvent::Restore(saved)).unwrap();
                    }
                });
            }
            let keys = focus_keys(hidden.focus, &self.resident, &self.slots).into_iter();
            let order: Vec<_> = keys.map(|(key, _, pressed)| (key, (), pressed)).collect();
            self.focus.restore(order);
        }
        /// The park grace `panel_close_settled` arms: a closed panel whose worker is dormant
        /// (`warm::charge`) is released and parks; otherwise it waits for the next grace.
        fn park_grace(&mut self, epoch: u64) {
            self.with_epoch(epoch, |desk| {
                let source = desk.resident.runtime.as_deref();
                let dormant = source.is_some_and(|s| warm::charge(s, 0, 1 << 20).is_some());
                if !desk.resident.target && dormant {
                    desk.release_here();
                }
            });
        }
        /// The keep-alive `close_panel` arms: it releases its panel only while that close stands.
        fn keep_alive(&mut self, (epoch, token): (u64, u64)) {
            self.with_epoch(epoch, |desk| {
                if !desk.resident.target && desk.resident.close_epoch == token {
                    desk.release_here();
                }
            });
        }
        /// IPC `toggle`: closes the view's own panel when it shows `view`, else opens it there.
        fn toggle(&mut self, view: &str) {
            self.in_view(view, true, |desk| {
                if desk.resident.target && desk.resident.name.as_deref() == Some(view) {
                    desk.close_here();
                } else {
                    desk.open_here(view);
                }
            });
        }
        /// The panel's first frame is committed: its reveal clock starts (B0170).
        fn commit(&mut self, view: &str) {
            let now = self.now;
            self.in_view(view, false, |desk| {
                desk.resident.animations.committed(REVEAL, now, now);
                if let Some(open) = &mut desk.resident.open {
                    open.first_frame_seen = true;
                }
            });
        }
        /// `App::catcher_pressed`, past the lip strip.
        fn catcher_press(&mut self) {
            let groups = self.slots.iter().filter_map(|g| Some((g.id()?, &g.panel)));
            let panels = std::iter::once((0, &self.resident)).chain(groups);
            for key in outside_closes(&self.output, panels) {
                if key == 0 {
                    self.close_here();
                } else {
                    self.swapped(key, Desk::close_here);
                }
            }
        }
        /// `App::panel_pressed` on `view`'s panel.
        fn press(&mut self, view: &str) {
            let key = match serve(None, app_of(view), &self.slots) {
                Serve::Group(id) => {
                    let g = self.slots.iter().find(|g| g.id() == Some(id)).unwrap();
                    if press_closes_popout(&self.resident, &g.panel) {
                        self.close_here();
                    }
                    id
                }
                _ => 0,
            };
            self.focus.promote(key);
        }
        fn panel(&self, view: &str) -> Option<&PanelState> {
            match serve(None, app_of(view), &self.slots) {
                Serve::Group(id) => {
                    let g = self.slots.iter().find(|g| g.id() == Some(id));
                    g.map(|g| &g.panel)
                }
                Serve::New => None,
                _ => Some(&self.resident),
            }
        }
        fn shows(&self, view: &str) -> bool {
            self.panel(view)
                .is_some_and(|p| p.target && p.name.as_deref() == Some(view))
        }
        fn epoch(&self, view: &str) -> u64 {
            self.panel(view).map_or(0, |p| p.epoch)
        }
    }

    #[test]
    fn every_ordered_pair_of_apps_coexists_and_each_toggle_and_close_is_its_own() {
        for a in APPS {
            for b in APPS.into_iter().filter(|b| *b != a) {
                for close_a_first in [true, false] {
                    let mut desk = Desk::new();
                    desk.open(a);
                    desk.open(b);
                    assert!(desk.shows(a) && desk.shows(b), "{a} then {b}: both open");
                    assert_eq!(desk.slots.len(), 2, "one group per app");
                    assert!(desk.resident.runtime.is_none(), "the resident is untouched");
                    // A popout opens and closes in the resident; both groups stay open.
                    desk.open(POPOUT);
                    assert!(desk.shows(POPOUT) && desk.shows(a) && desk.shows(b));
                    desk.close(POPOUT);
                    assert!(!desk.shows(POPOUT) && desk.shows(a) && desk.shows(b));
                    // Each toggle affects only its own group.
                    desk.toggle(a);
                    assert!(
                        !desk.shows(a) && desk.shows(b),
                        "toggle {a} closes only {a}"
                    );
                    desk.toggle(a);
                    assert!(
                        desk.shows(a) && desk.shows(b),
                        "toggle {a} reopens only {a}"
                    );
                    let (first, second) = if close_a_first { (a, b) } else { (b, a) };
                    desk.close(first);
                    assert!(!desk.shows(first) && desk.shows(second));
                    desk.close(second);
                    assert!(!desk.shows(first) && !desk.shows(second));
                    assert_eq!(desk.factories, 3, "{a}, {b} and the popout start once each");
                }
            }
        }
    }

    #[test]
    fn another_view_of_an_open_app_navigates_inside_its_group() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.open("dashboard-media");
        assert_eq!(desk.slots.len(), 2, "no second dashboard group");
        assert!(desk.shows("dashboard-media") && desk.shows("control"));
        desk.toggle("dashboard");
        assert!(
            desk.shows("dashboard"),
            "a toggle of the app's other view navigates"
        );
        let heard = desk.heard.join(" ");
        assert!(
            heard.contains(r#"PanelClosed { view: "dashboard-media" }"#),
            "{heard}"
        );
        assert!(
            heard.ends_with(r#"PanelOpened { view: "dashboard" }"#),
            "{heard}"
        );
    }

    /// REQUIRED 1: B opens in the same millisecond as A, before A's first frame.
    #[test]
    fn required_a_group_opened_before_the_first_frame_of_another_leaves_it_pending() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        let pending = fingerprint(desk.panel("dashboard").unwrap());
        desk.open("control");
        desk.commit("control");
        let a = desk.panel("dashboard").unwrap();
        assert_eq!(
            fingerprint(a),
            pending,
            "A keeps its pending open, untouched"
        );
        assert!(a.target && a.open.as_ref().is_some_and(|o| !o.first_frame_seen));
        assert!(
            !a.animations.drawn(REVEAL),
            "B's commit does not start A's clock"
        );
        assert!(desk.panel("control").unwrap().animations.drawn(REVEAL));
        desk.now = 0.05;
        desk.commit("dashboard");
        let a = desk.panel("dashboard").unwrap();
        assert!(
            a.animations.drawn(REVEAL),
            "A's clock starts at A's own first commit"
        );
        assert_eq!(a.animations.value(REVEAL, 0.05).map(|(v, _)| v), Some(0.));
    }

    /// REQUIRED 2: A closes, then B opens back to back.
    #[test]
    fn required_a_closing_group_finishes_its_close_while_another_opens() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.commit("dashboard");
        desk.close("dashboard");
        let closing = fingerprint(desk.panel("dashboard").unwrap());
        desk.open("control");
        let a = desk.panel("dashboard").unwrap();
        assert_eq!(fingerprint(a), closing, "A is never replaced or cut");
        assert!(a.runtime.is_some() && !a.target, "A still slides closed");
        assert!(desk.shows("control"));
        // A's keep-alive (or park) fires: it releases A alone, which parks warm.
        desk.with_epoch(desk.epoch("dashboard"), Desk::release_here);
        assert!(desk.panel("dashboard").is_none(), "A's group is gone");
        assert!(desk.shows("control"), "B is untouched");
        assert_eq!(desk.warm.stats().0, 1, "A waits parked");
    }

    #[test]
    fn a_timer_for_one_group_acts_on_that_group_only() {
        let mut desk = Desk::new();
        for view in APPS {
            desk.open(view);
        }
        desk.close("control");
        let (dashboard, launcher) = (
            fingerprint(desk.panel("dashboard").unwrap()),
            fingerprint(desk.panel("launcher").unwrap()),
        );
        desk.with_epoch(desk.epoch("control"), Desk::release_here);
        assert!(desk.panel("control").is_none());
        assert_eq!(fingerprint(desk.panel("dashboard").unwrap()), dashboard);
        assert_eq!(fingerprint(desk.panel("launcher").unwrap()), launcher);
        // A stale epoch (the released group's) finds nothing.
        let stale = desk.epochs;
        desk.with_epoch(stale + 1, Desk::release_here);
        assert!(desk.shows("dashboard") && desk.shows("launcher"));
    }

    #[test]
    fn a_host_model_reaches_only_its_group_and_a_closed_app_gets_none() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        let mark = |desk: &mut Desk| desk.resident.ui_serial += 1;
        assert!(
            desk.in_view("dashboard-media", false, mark),
            "any view of the app"
        );
        assert_eq!(desk.panel("dashboard").unwrap().ui_serial, 1);
        assert_eq!(desk.panel("control").unwrap().ui_serial, 0);
        assert!(!desk.in_view("launcher", false, mark), "no group: dropped");
        assert_eq!(desk.slots.len(), 2, "and no group made for it");
    }

    #[test]
    fn a_warm_reopen_finds_the_parked_source_without_the_factory() {
        let mut desk = Desk::new();
        desk.open("launcher");
        desk.close("launcher");
        desk.with_epoch(desk.epoch("launcher"), Desk::release_here);
        assert_eq!(desk.factories, 1);
        desk.open("launcher");
        assert!(desk.shows("launcher"));
        assert_eq!(desk.factories, 1, "the reopen is warm");
        assert_eq!(desk.warm.stats().0, 0, "its source left the cache");
    }

    /// B0521: a form switch moves the live source.
    #[test]
    fn a_store_and_the_factory_count_survive_detach_dock_close_and_reopen() {
        for style in [FormStyle::Slide, LIFT] {
            let mut desk = Desk::new();
            desk.open("launcher");
            desk.stage("launcher", UiEvent::Restore(serde_json::json!("query")));
            desk.form("window", "launcher", style).unwrap();
            assert_eq!(desk.form_of("launcher"), Some("window"));
            assert!(
                desk.summary("launcher").starts_with("\"query\""),
                "after detach"
            );
            desk.form("dock", "launcher", style).unwrap();
            assert_eq!(desk.form_of("launcher"), Some("dock"));
            assert!(
                desk.summary("launcher").starts_with("\"query\""),
                "after dock"
            );
            assert_eq!(desk.factories, 1, "{style:?}: the source moved, twice");
            desk.close("launcher");
            desk.with_epoch(desk.epoch("launcher"), Desk::release_here);
            desk.form("window", "launcher", style).unwrap();
            assert_eq!(desk.form_of("launcher"), Some("window"));
            assert_eq!(desk.factories, 1, "{style:?}: closed and reopened warm");
        }
    }

    #[test]
    fn a_window_lays_out_at_every_configured_size_also_below_its_minimum() {
        let mut desk = Desk::new();
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        desk.configure("dashboard", 1200, 800);
        assert!(desk.summary("dashboard").ends_with("Some((1200, 800))"));
        desk.configure("dashboard", 1200, 800);
        let laid_out = |desk: &Desk| desk.summary("dashboard");
        let once = laid_out(&desk);
        desk.configure("dashboard", 600, 500);
        assert_ne!(laid_out(&desk), once, "a resize lays out again");
        assert!(
            laid_out(&desk).ends_with("Some((600, 500))"),
            "below {MIN:?}: the minimum is a hint, the configure is the size"
        );
        // An axis the compositor leaves free takes the minimum, never less.
        desk.configure("dashboard", 0, 0);
        assert!(laid_out(&desk).ends_with(&format!("Some({MIN:?})")));
    }

    #[test]
    fn a_window_draws_its_scene_at_the_body_origin_also_when_its_host_zeroed_the_offset() {
        // As bead-ui stages a view: a 984x650 body at 0,0 in a 32 px shadow margin.
        let docked = || {
            let mut scene = Scene::empty(984., 650.);
            (scene.offset, scene.bounds) = ((32., 32.), Rect::new(-32., -32., 1048., 714.));
            scene.motion = Some(bead_render::Motion {
                id: REVEAL.into(),
                open: true,
                duration: 0.36,
                return_duration: None,
                return_curve: None,
                auto_open: false,
                spring: false,
                curve: None,
                edge: bead_core::Edge::Top,
                slide_distance: None,
                scale_from: None,
                fade: false,
                reveal: true,
                progress: 1.,
                parts: Vec::new(),
                art: None,
                body: Some(Rect::new(0., 0., 984., 650.)),
                origin: None,
            });
            scene
        };
        let mut zeroed = docked();
        zeroed.offset = (0., 0.);
        let drawn = crate::rendering::content_window_rect(&zeroed);
        assert_eq!(drawn, Some([32, 32, 984, 650]), "a motion rests at -bounds");
        let body = Some([0, 0, 984, 650]);
        for mut scene in [docked(), zeroed] {
            at_window_origin(&mut scene);
            assert_eq!(scene.offset, (0., 0.));
            assert_eq!(crate::rendering::content_window_rect(&scene), body, "drawn");
            assert_eq!(crate::rendering::content_input_rect(&scene), body, "hit");
            let extent = crate::panels::content_extent(&scene);
            assert_eq!(extent, (1048, 714), "a dock back sizes its layer as before");
            let once = (scene.offset, scene.bounds);
            at_window_origin(&mut scene);
            assert_eq!(
                (scene.offset, scene.bounds),
                once,
                "a second pass is a no-op"
            );
        }
    }

    #[test]
    fn a_window_close_request_parks_the_group_and_the_next_open_is_warm() {
        for reopen in ["window", "open"] {
            let mut desk = Desk::new();
            desk.form("window", "control", FormStyle::Slide).unwrap();
            desk.close_window("control");
            desk.close_window("control"); // a second close, a moment later: nothing left to act on
            assert!(desk.panel("control").is_none(), "the group left its slot");
            assert_eq!(desk.warm.stats().0, 1, "its source waits parked");
            assert!(
                desk.heard
                    .join(" ")
                    .ends_with(r#"PanelClosed { view: "control" }"#)
            );
            match reopen {
                "window" => desk.form("window", "control", FormStyle::Slide).unwrap(),
                _ => desk.open("control"),
            }
            let form = if reopen == "window" { "window" } else { "dock" };
            assert_eq!(desk.form_of("control"), Some(form));
            assert_eq!(desk.factories, 1, "{reopen}: warm");
        }
    }

    /// Review 1: a closed group that is still alive opens as a window; only an open one detaches.
    #[test]
    fn a_closed_group_kept_alive_opens_as_a_window_through_the_open_path() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.close("dashboard"); // closing: its source stays for the keep-alive
        let closed = desk.panel("dashboard").unwrap();
        assert!(closed.runtime.is_some() && !closed.target);
        assert_eq!(
            form_of(closed, true),
            None,
            "closed, whatever is still alive"
        );
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        let window = desk.panel("dashboard").unwrap();
        assert!(window.windowed() && window.target);
        assert!(
            window.open.is_some(),
            "it went through the open, not the detach"
        );
        assert!(desk.retiring().is_none(), "and left no layer behind");
        assert_eq!(desk.factories, 1, "the same source reopened");
        let heard = desk.heard.join(" ");
        assert!(
            heard.ends_with(r#"PanelOpened { view: "dashboard" }"#),
            "{heard}"
        );
        // Open, another view of the app asked for: not this view's form either.
        assert_eq!(form_of(window, false), None);
        assert_eq!(form_of(window, true), Some(true));
    }

    /// Review 2: a window's close leaves nothing of the window form in the parked source.
    #[test]
    fn a_closed_window_reopens_docked_in_its_docked_look_and_extent() {
        let mut desk = Desk::new();
        desk.form("window", "control", FormStyle::Slide).unwrap();
        desk.configure("control", 700, 900);
        assert!(desk.summary("control").contains("look=window"));
        let set_extent = |desk: &mut Desk| desk.resident.open_extent = Some((700, 900));
        assert!(desk.in_view("control", false, set_extent));
        let mut parked = None;
        desk.in_view("control", false, |desk| {
            let source = desk.resident.runtime.as_mut().unwrap();
            source.stage(UiEvent::PanelDetached(false)).unwrap(); // park_here, a window
            park(&mut desk.resident);
            parked = Some((desk.resident.open_extent, desk.resident.docked()));
            desk.release_here();
        });
        assert_eq!(
            parked,
            Some((None, true)),
            "parked docked, without the window's extent"
        );
        desk.open("control");
        assert_eq!(desk.form_of("control"), Some("dock"));
        assert!(
            desk.summary("control").contains("look=dock"),
            "it heard the dock"
        );
        assert_eq!(desk.factories, 1);
    }

    /// Re-review: a window whose dock output is gone docks on a live one, or stays a window.
    #[test]
    fn a_window_docks_back_on_a_live_output() {
        let live = ["A", "B"];
        assert_eq!(
            dock_output(Some(&"B"), Some(&"A"), &live),
            Some("B"),
            "its own"
        );
        assert_eq!(
            dock_output(Some(&"gone"), Some(&"B"), &live),
            Some("B"),
            "the one a fresh open takes"
        );
        assert_eq!(dock_output(Some(&"gone"), Some(&"gone"), &live), Some("A"));
        assert_eq!(dock_output(None, None, &live), Some("A"));
        assert_eq!(
            dock_output(Some(&"gone"), None, &[]),
            None,
            "it stays a window"
        );
    }

    /// B0533: remembered windows come back as windows; docked and unknown entries do not.
    #[test]
    fn remembered_windows_come_back_at_start_on_their_output_or_a_live_one() {
        let known = |view: &str| (app_of(view).is_some() || view == POPOUT).then(|| spec(view));
        let as_of = |view: &str| restore_as(known(view).as_ref());
        // Two windows, an old pearl entry of a windowed view, a pearl, and an unknown view.
        let entries = [
            ("dashboard", "B"),
            ("control", "gone"),
            ("launcher", "A"),
            (POPOUT, "A"),
            ("removed-view", "A"),
        ];
        let live = ["A".to_owned(), "B".to_owned()];
        let mut desk = Desk::new();
        let mut outputs = Vec::new();
        for (view, origin) in entries {
            match as_of(view) {
                Restore::Window => {
                    desk.form("window", view, FormStyle::Slide).unwrap();
                    let origin = origin.to_owned();
                    outputs.push(dock_output(Some(&origin), live.first(), &live).unwrap());
                }
                Restore::Pearl => assert_eq!(view, POPOUT, "a view without an app floats"),
                Restore::Skip => assert_eq!(view, "removed-view"),
            }
        }
        for view in APPS {
            assert_eq!(desk.form_of(view), Some("window"), "{view}");
            assert!(remembered(desk.panel(view).unwrap()));
        }
        assert_eq!(outputs, ["B", "A", "A"], "its own output, or the fallback");
        // Two monitors, A announced first: a window of B waits for B, then lands on it.
        let only_a = ["A".to_owned()];
        let waits = |live: &[String], settled| {
            let own = live.iter().any(|o| o == "B");
            restores_now(Restore::Window, own, !live.is_empty(), settled)
        };
        assert!(!waits(&only_a, false), "B is not announced yet");
        assert!(waits(&live, false), "B arrived");
        let b = "B".to_owned();
        assert_eq!(dock_output(Some(&b), live.first(), &live), Some(b));
        assert!(
            waits(&only_a, true),
            "B never came: the fallback, once the start settled"
        );
        assert!(!waits(&[], true), "no output at all");
        assert!(
            !restores_now(Restore::Pearl, false, true, true),
            "a pearl waits for its own"
        );
        // A view without an app never takes the window path, whatever its spec says.
        let mut popout = spec(POPOUT);
        popout.window = spec("control").window;
        assert_eq!(restore_as(Some(&popout)), Restore::Pearl);
        // Docked panels are never remembered or restored.
        desk.form("dock", "control", FormStyle::Slide).unwrap();
        assert!(!remembered(desk.panel("control").unwrap()));
        let mut docked_only = spec("control");
        docked_only.window = None;
        assert_eq!(restore_as(Some(&docked_only)), Restore::Skip);
    }

    /// B0520 (b): a docked group on a removed output closes for its host and parks if closed.
    #[test]
    fn a_docked_group_on_a_removed_output_closes_for_its_host_and_parks_when_closed() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.close("control"); // closed, kept alive
        desk.form("window", "launcher", FormStyle::Slide).unwrap();
        let ids = |desk: &Desk| -> Vec<u32> {
            let closes = |g: &&Group| closes_with_output(&g.panel, true);
            desk.slots
                .iter()
                .filter(closes)
                .filter_map(Group::id)
                .collect()
        };
        assert_eq!(ids(&desk).len(), 2, "the two docked groups, not the window");
        for id in ids(&desk) {
            desk.swapped(id, Desk::release_here);
        }
        assert!(desk.panel("dashboard").is_none() && desk.panel("control").is_none());
        assert_eq!(desk.form_of("launcher"), Some("window"), "the window stays");
        let heard = desk.heard.join(" ");
        assert!(
            heard.ends_with(r#"PanelClosed { view: "dashboard" }"#),
            "{heard}"
        );
        // The panel's own release ran for both (it parks a closed source; the model parks any).
        assert_eq!(desk.warm.stats().0, 2);
        assert!(
            !closes_with_output(&PanelState::empty(0, None, None), true),
            "not a slot"
        );
    }

    /// B0540, a model test (`App::hide_groups` in miniature, sharing `hides_with_shell` and the
    /// warm gate): a hide closes every docked group at once, but each stays in its slot until its
    /// worker has answered the close, then parks warm at the park grace. Released at the hide
    /// itself, a worker still owing that answer is refused by the warm cache and goes cold.
    #[test]
    fn a_shell_hide_closes_docked_groups_and_each_parks_once_its_worker_answers() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.form("window", "launcher", FormStyle::Slide).unwrap();
        let epochs = [desk.epoch("dashboard"), desk.epoch("control")];
        desk.hide();
        assert!(
            !desk.shows("dashboard") && !desk.shows("control"),
            "both close"
        );
        let heard = desk.heard.join(" ");
        assert!(
            heard.contains(r#"PanelClosed { view: "control" }"#),
            "{heard}"
        );
        let kept =
            |desk: &Desk| desk.panel("dashboard").is_some() && desk.panel("control").is_some();
        assert!(kept(&desk), "neither goes cold at the hide");
        for epoch in epochs {
            desk.park_grace(epoch);
        }
        assert!(kept(&desk) && desk.warm.stats().0 == 0, "not dormant yet");
        desk.stage("dashboard", UiEvent::Reload); // the workers answer the close
        desk.stage("control", UiEvent::Reload);
        for epoch in epochs {
            desk.park_grace(epoch);
        }
        assert_eq!(desk.warm.stats().0, 2, "both parked warm");
        assert!(desk.panel("dashboard").is_none() && desk.panel("control").is_none());
        assert_eq!(desk.form_of("launcher"), Some("window"), "the window stays");
        // A group lifted mid-drag closes too (its close ends the drag); a retiring layer does not.
        let mut panel = PanelState::empty(0, None, None);
        for (kind, hides) in [
            (Kind::Docked, true),
            (Kind::Lifted, true),
            (Kind::Window, false),
        ] {
            panel.pearl = Some(Info {
                id: 1,
                kind,
                rect: Default::default(),
            });
            assert_eq!(hides_with_shell(&panel), hides, "{kind:?}");
        }
        for kind in [Kind::Retiring, Kind::Pearl, Kind::Guide] {
            panel.pearl = Some(Info {
                id: 1,
                kind,
                rect: Default::default(),
            });
            assert!(!hides_with_shell(&panel), "{kind:?}");
        }
    }

    /// B0540, a model test (`hidden_close_pose` is shared with `App::hide_groups`): a group open at
    /// a hide never drew its close, so its motion still stood open and the reopen showed it at once.
    /// It takes its closed pose, so the reopen slides in again.
    #[test]
    fn a_group_open_at_a_hide_slides_in_again_when_reopened() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.commit("dashboard");
        desk.now = 1.; // its reveal has run
        let pose = |desk: &Desk| {
            let reveal = &desk.panel("dashboard").unwrap().animations;
            reveal.value(REVEAL, desk.now).map(|(v, _)| v)
        };
        assert_eq!(pose(&desk), Some(1.), "open");
        desk.hide();
        desk.open("dashboard"); // within the park grace: the group is still built
        assert_eq!(
            pose(&desk),
            Some(0.),
            "the reopen starts closed and slides in"
        );
    }

    /// B0540, a model test (`Desk::fallback_baked` mirrors `bake_panel_fallback`'s callback, which
    /// needs a live App): a group's cold open bakes its fallback on a thread; the result comes back
    /// at the top level, where the resident is in place, and must land in that group to show.
    #[test]
    fn a_fallback_bake_lands_in_the_group_it_was_baked_for() {
        let mut desk = Desk::new();
        desk.open(POPOUT);
        desk.open("dashboard");
        // A cold open waits for its worker's first scene (`start_panel` clears `ready`).
        desk.in_view("dashboard", false, |desk| desk.resident.ready = false);
        let group = desk.panel("dashboard").unwrap();
        let token = (group.epoch, group.close_epoch);
        assert!(desk.fallback_baked(token), "it lands in its group");
        desk.close("dashboard");
        assert!(!desk.fallback_baked(token), "a closed group drops it");
    }

    /// B0546, a model test (`PanelState::next_close` is shared with `start_panel` and
    /// `close_panel`): a group parked and reopened warm takes its old epoch in a new slot. Its
    /// close tokens restarted there, so the keep-alive of the close before the park matched the
    /// next close and released the reopened group early.
    #[test]
    fn an_earlier_close_timer_never_releases_a_group_reopened_warm() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.close("dashboard");
        let token = |desk: &Desk| desk.panel("dashboard").map(|p| (p.epoch, p.close_epoch));
        let first = token(&desk).unwrap();
        desk.park_grace(first.0);
        assert!(
            desk.panel("dashboard").is_none() && desk.warm.stats().0 == 1,
            "parked"
        );
        desk.open("dashboard");
        assert_eq!(desk.epoch("dashboard"), first.0, "warm: its old epoch");
        desk.close("dashboard");
        let second = token(&desk).unwrap();
        desk.keep_alive(first);
        assert_eq!(
            token(&desk),
            Some(second),
            "the first close's keep-alive finds nothing"
        );
        desk.keep_alive(second);
        assert_eq!(desk.warm.stats().0, 1, "its own keep-alive parks it");
    }

    /// B0547, a model test (`App::hide_groups` and `App::show_groups` in miniature, sharing
    /// `closed_group`, `hidden_close_pose`, `reopened`, `Hidden::take` and the focus stack's
    /// `order` and `restore`): the show reopens each group the hide closed as it was. It shows at
    /// once (its open pose, as the resident does on show), warm with its state, or rebuilt cold
    /// from the state it saved when its park is gone; the keyboard goes back to the panel that held
    /// it. A group closed while hidden stays closed.
    #[test]
    fn a_show_reopens_the_groups_a_hide_closed_as_they_were() {
        use serde_json::json;
        let mut desk = Desk::new();
        for view in APPS {
            desk.open(view);
        }
        desk.stage("dashboard", UiEvent::Restore(json!({"tab": "media"})));
        desk.stage("control", UiEvent::Restore(json!({"query": "wifi"})));
        desk.press("dashboard"); // it holds the keyboard
        for view in APPS {
            desk.commit(view);
        }
        desk.now = 1.; // the reveals have run
        let mut hidden = desk.hide();
        assert!(APPS.iter().all(|view| !desk.shows(view)), "all closed");
        // While hidden: `close launcher` (IPC) decides for its group; the others park warm.
        drop(hidden.take(|c| app_of(&c.view) == Some("bottom")));
        for view in ["dashboard", "control"] {
            desk.stage(view, UiEvent::Reload); // the worker answers the close
            desk.park_grace(desk.epoch(view));
        }
        assert_eq!(desk.warm.stats().0, 2, "parked warm");
        drop(desk.warm.take(false, "control")); // its park is gone by the show
        let factories = desk.factories;
        desk.show(hidden);
        let pose = |desk: &Desk, view| {
            let reveal = &desk.panel(view).unwrap().animations;
            reveal.value(REVEAL, desk.now).map(|(v, _)| v)
        };
        for view in ["dashboard", "control"] {
            assert!(desk.shows(view), "{view} reopens");
            assert_eq!(pose(&desk, view), Some(1.), "{view} shows at once");
        }
        assert!(
            !desk.shows("launcher"),
            "closed while hidden: it stays closed"
        );
        assert_eq!(desk.factories, factories + 1, "only control starts cold");
        assert!(
            desk.summary("dashboard").contains(r#"{"tab":"media"}"#),
            "warm"
        );
        assert!(
            desk.summary("control").contains(r#"{"query":"wifi"}"#),
            "its saved state"
        );
        let key = desk.panel("dashboard").and_then(|p| p.pearl).map(|i| i.id);
        assert_eq!(
            desk.focus.top(&()),
            key,
            "the keyboard is the dashboard's again"
        );
        let closed = PanelState::empty(0, Some("dashboard".into()), None);
        assert!(
            closed_group(&closed, "A".into()).is_none(),
            "a closed group stays closed"
        );
    }

    /// B0547, a model test (sharing `offer_withdrawn` with the offer's `!open` branch): an offer
    /// withdrawn while hidden takes the group it opened (ambient), as it would have closed it
    /// shown; the show does not bring it back. An open the user made stays for the show.
    #[test]
    fn an_offer_withdrawn_while_hidden_takes_its_group_for_good() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.in_view("dashboard", false, |desk| desk.resident.ambient = true); // an offer opened it
        let mut hidden = desk.hide();
        for view in ["dashboard", "control"] {
            drop(hidden.take(|c| offer_withdrawn(c, view)));
        }
        desk.show(hidden);
        assert!(!desk.shows("dashboard"), "its offer is gone");
        assert!(desk.shows("control"), "the user's open stands");
    }

    /// B0555, a model test (sharing `retire_decides` with the worker-event path): a view hearing the
    /// hide's close asks to retire, as any closing view may (B0414). That is not the user's
    /// decision, so the show reopens it; a retire from an open group, and an IPC close while
    /// hidden, still decide.
    #[test]
    fn the_hides_own_close_never_cancels_the_reopen() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.open("launcher");
        assert!(
            retire_decides(desk.panel("control").unwrap()),
            "open: it decides"
        );
        let mut hidden = desk.hide();
        for view in ["dashboard", "control", "launcher"] {
            let closed = desk.panel(view).unwrap();
            if retire_decides(closed) {
                drop(hidden.take(|c| c.view == view)); // the echo of the hide's close
            }
        }
        drop(hidden.take(|c| app_of(&c.view) == Some("bottom"))); // `close launcher` while hidden
        desk.show(hidden);
        assert!(desk.shows("dashboard") && desk.shows("control"), "reopened");
        assert!(!desk.shows("launcher"), "a real close while hidden stands");
    }

    /// B0520 (c): no slot decides the shared GL's shutdown from inside.
    #[test]
    fn a_gl_shutdown_is_never_decided_from_inside_a_slot() {
        let mut panel = PanelState::empty(0, None, None);
        assert!(
            !hides_other_panels(&panel),
            "the top level sees every panel"
        );
        for kind in [
            Kind::Pearl,
            Kind::Guide,
            Kind::Docked,
            Kind::Window,
            Kind::Lifted,
        ] {
            panel.pearl = Some(Info {
                id: 1,
                kind,
                rect: Default::default(),
            });
            assert!(hides_other_panels(&panel), "{kind:?}");
        }
    }

    /// B0520 (e): a hover-open asks about every open docked panel, not only the resident.
    #[test]
    fn a_hover_open_respects_every_open_panel() {
        let refuses_strand = |open: Option<&str>| open != Some("strand");
        assert!(hover_allowed([].into_iter(), refuses_strand), "none open");
        assert!(hover_allowed(
            [Some("calendar")].into_iter(),
            refuses_strand
        ));
        let open = [Some("calendar"), Some("strand")];
        assert!(
            !hover_allowed(open.into_iter(), refuses_strand),
            "a group refuses"
        );
        let none_only = |open: Option<&str>| open.is_none();
        assert!(!hover_allowed([Some("calendar")].into_iter(), none_only));
    }

    /// B0534: a window keeps drawing under a hidden shell; the shell's own layers do not.
    #[test]
    fn a_window_draws_while_the_shell_is_hidden() {
        assert!(hidden_skips(true, false), "a bar, a docked panel, a lip");
        assert!(!hidden_skips(true, true), "a window form");
        assert!(!hidden_skips(false, false) && !hidden_skips(false, true));
    }

    /// B0534: a scene already on its way at the configure does not open the window's gate.
    #[test]
    fn a_window_gate_opens_with_the_answer_to_its_own_configure() {
        // Two transactions answered, one (a dock-layout model tick) in flight at the detach.
        let target = gate_target((2, 1));
        assert!(!gate_open(target, 2));
        assert!(
            !gate_open(target, 3),
            "the scene that was on its way: the old layout"
        );
        assert!(
            gate_open(target, 4),
            "the answer to the form and size sent at the configure"
        );
        assert!(gate_open(target, 5), "and anything after it");
        assert!(
            gate_open(gate_target((7, 0)), 8),
            "nothing in flight: the next answer"
        );
        // A drag-resize: a second configure while the first gate waits keeps that gate, so the
        // first answer repaints; the configure after it gates on its own answer again.
        let first = next_gate(None, (2, 1));
        assert_eq!(first, target);
        assert_eq!(
            next_gate(Some(first), (2, 3)),
            first,
            "not moved to the newest"
        );
        assert!(gate_open(first, 4));
        assert_eq!(next_gate(None, (4, 2)), 7);
        assert!(
            !gate_open(DOCK_LAYOUT, u64::MAX - 1),
            "a marker, not a count"
        );
        // A window opened as one waits for its first scene, not its fallback.
        let mut opened = PanelState::empty(0, None, None);
        assert!(
            !awaits_first_scene(&opened),
            "a live source: it has a scene"
        );
        opened.ready = false;
        assert!(awaits_first_scene(&opened), "cold");
        (opened.ready, opened.resuming) = (true, true);
        assert!(awaits_first_scene(&opened), "resuming");
    }

    /// B0534: a group opened straight as a window lays out once, for the window.
    #[test]
    fn a_window_opened_from_closed_lays_out_once_at_its_own_size() {
        let mut desk = Desk::new();
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        let first = format!("look=window layouts=1 Some({MIN:?})");
        assert!(
            desk.summary("dashboard").ends_with(&first),
            "its first layout"
        );
        // The compositor configures that size: nothing more is asked of the source.
        desk.configure("dashboard", MIN.0, MIN.1);
        assert!(desk.summary("dashboard").ends_with(&first), "one layout");
        // A docked open keeps the output's viewport.
        let docked = PanelState::empty(0, None, Some(spec("control")));
        assert_eq!(open_viewport(&docked, (2560, 1440)), (2560, 1440));
    }

    /// B0534: a host transaction for another view of an app reaches its group in either form.
    #[test]
    fn a_window_hears_a_host_transaction_for_another_view_of_its_app() {
        let mut desk = Desk::new();
        desk.open("control");
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        let (docked, window) = (
            desk.panel("control").unwrap(),
            desk.panel("dashboard").unwrap(),
        );
        assert!(
            hears_view(docked, "control-other"),
            "the docked group always did"
        );
        assert!(hears_view(window, "dashboard-media"), "the window does now");
        let popout = PanelState::empty(0, Some(POPOUT.into()), Some(spec(POPOUT)));
        assert!(hears_view(&popout, POPOUT) && !hears_view(&popout, "dashboard-media"));
    }

    /// Review 4: a window stays when the output it was docked on goes.
    #[test]
    fn a_window_is_not_dropped_with_the_output_it_docked_on() {
        let mut desk = Desk::new();
        desk.open("control");
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        let (docked, window) = (
            desk.panel("control").unwrap(),
            desk.panel("dashboard").unwrap(),
        );
        assert!(
            goes_with_output(docked, true),
            "a docked group goes with its output"
        );
        assert!(
            !goes_with_output(window, true),
            "a toplevel moves to another one"
        );
        assert!(!goes_with_output(docked, false));
    }

    #[test]
    fn form_requests_move_between_closed_docked_and_window() {
        let (closed, docked, window) = (None, Some(false), Some(true));
        let moves = |method| [closed, docked, window].map(|form| form_move(method, form));
        use FormMove::{Detach, Dock, Open, Stay};
        assert_eq!(moves("window"), [Ok(Open), Ok(Detach), Ok(Stay)]);
        assert_eq!(
            moves("dock"),
            [Err(NOT_A_WINDOW.into()), Ok(Stay), Ok(Dock)]
        );
        assert_eq!(moves("form-toggle"), [Ok(Open), Ok(Detach), Ok(Dock)]);

        let mut desk = Desk::new();
        let slide = FormStyle::Slide;
        assert_eq!(
            desk.form("dock", "dashboard", slide),
            Err(NOT_A_WINDOW.into())
        );
        assert!(desk.slots.is_empty(), "and no group made for it");
        desk.form("window", "dashboard", slide).unwrap(); // closed -> window
        assert_eq!(desk.form_of("dashboard"), Some("window"));
        desk.open("control");
        desk.form("window", "control", slide).unwrap(); // docked -> window
        assert_eq!(desk.form_of("control"), Some("window"));
        desk.form("window", "control", slide).unwrap(); // already one
        desk.form("dock", "control", slide).unwrap(); // window -> docked
        assert_eq!(desk.form_of("control"), Some("dock"));
        assert_eq!(desk.form_of("dashboard"), Some("window"), "untouched");
        for form in ["window", "dock", "window"] {
            desk.form("form-toggle", "control", slide).unwrap();
            assert_eq!(desk.form_of("control"), Some(form));
        }
        // The docked key on a window: the same group answers, no second one.
        desk.open("dashboard");
        assert_eq!(desk.slots.iter().filter(|g| g.panel.grouped()).count(), 2);
        assert_eq!(desk.factories, 2, "one cold start per app");
        let heard = desk.heard.join(" ");
        assert_eq!(heard.matches("PanelClosed").count(), 0, "{heard}");
    }

    #[test]
    fn a_lift_keeps_the_layer_until_the_window_has_presented_and_settled() {
        let mut desk = Desk::new();
        desk.open("control");
        desk.commit("control");
        desk.now = 1.;
        desk.form("window", "control", LIFT).unwrap();
        let layer = desk.retiring().expect("the layer stays mapped");
        assert!(layer.runtime.is_none(), "its source moved to the window");
        assert!(layer.target, "no close: it stays as it was");
        assert_eq!(layer.cover.as_ref().map(|c| c.0), Some(u64::MAX), "pinned");
        assert!(!layer.animations.active(1.1), "no close motion starts");
        let ms = Duration::from_millis;
        // Not presented yet: it waits, however long the map takes.
        desk.retire(LIFT, None, ms(900));
        assert!(desk.retiring().is_some());
        // Presented: the settle delay counts from that frame.
        assert_eq!(
            retire_after(LIFT, CLOSE, Some(Some(ms(0))), false, ms(900)),
            Some(ms(150))
        );
        desk.retire(LIFT, Some(ms(149)), ms(1049));
        assert!(desk.retiring().is_some(), "1 ms early");
        desk.retire(LIFT, Some(ms(150)), ms(1050));
        assert!(desk.retiring().is_none(), "gone at once");
        assert_eq!(desk.form_of("control"), Some("window"));
        // A window that went away, or never shows, does not keep the layer.
        assert_eq!(retire_after(LIFT, CLOSE, None, false, ms(1)), None);
        assert_eq!(retire_after(LIFT, CLOSE, Some(None), false, ms(2000)), None);
    }

    #[test]
    fn a_slide_closes_the_layer_on_its_motion_while_the_window_opens() {
        let mut desk = Desk::new();
        desk.open("control");
        desk.commit("control");
        desk.now = 1.;
        desk.form("window", "control", FormStyle::Slide).unwrap();
        let layer = desk.retiring().expect("the layer leaves on its own");
        assert!(!layer.target && layer.cover.is_none(), "closing, drawn");
        assert!(layer.animations.active(1.), "its close motion runs");
        assert!(desk.shows("control"), "the window is open");
        assert_eq!(desk.form_of("control"), Some("window"));
        desk.retire(FormStyle::Slide, None, CLOSE - Duration::from_millis(1));
        assert!(desk.retiring().is_some(), "until the motion has run");
        desk.retire(FormStyle::Slide, None, CLOSE);
        assert!(desk.retiring().is_none());
    }

    #[test]
    fn a_slide_window_shows_only_once_its_closing_layer_has_gone() {
        let mut desk = Desk::new();
        desk.open("control");
        desk.commit("control");
        desk.form("window", "control", FormStyle::Slide).unwrap();
        let layer = desk.retiring().expect("the layer closes");
        assert!(
            closes_over(layer, Some("control")),
            "its window waits behind it"
        );
        assert!(
            !closes_over(layer, Some("dashboard")),
            "another app's does not"
        );
        // It goes as soon as its close has unmapped it (looked for every 8 ms), at most at CLOSE.
        let (slide, ms) = (FormStyle::Slide, Duration::from_millis);
        assert_eq!(retire_after(slide, CLOSE, None, false, ms(10)), Some(ms(8)));
        assert_eq!(retire_after(slide, CLOSE, None, true, ms(10)), None);
        assert_eq!(retire_after(slide, CLOSE, None, false, CLOSE), None);
        desk.retire(slide, None, CLOSE);
        assert!(desk.retiring().is_none(), "gone: the window shows");
        // A Lift's layer stays open and pinned over its window, which shows under it at once.
        desk.open("dashboard");
        desk.commit("dashboard");
        desk.form("window", "dashboard", LIFT).unwrap();
        assert!(!closes_over(desk.retiring().unwrap(), Some("dashboard")));
    }

    #[test]
    fn a_super_drag_released_away_from_the_edge_detaches_and_near_it_cancels() {
        let monitors = [Monitor {
            name: "A".into(),
            rect: pearl::Rect::new(0., 0., 1920., 1200.),
            frame: Default::default(),
        }];
        let t = Tuning::default();
        let body = pearl::Rect::new(1520., 300., 400., 580.); // docked at the right edge
        let at = |x, y| Point { x, y };
        let edge = bead_core::Edge::Right;
        let mut drag = Drag::begin(
            pearl::Source::Docked,
            edge,
            "A",
            body,
            at(1700., 500.),
            &monitors,
            &t,
        );
        assert!(!drag_detaches(&drag.release()), "a press alone");
        drag.update(at(1700. - t.threshold / 2., 500.), &monitors, &t);
        assert!(
            !drag.ready && !drag_detaches(&drag.release()),
            "under the threshold"
        );
        drag.update(at(900., 500.), &monitors, &t);
        assert!(
            drag.ready && drag_detaches(&drag.release()),
            "pulled off its edge"
        );
        drag.update(at(1700., 620.), &monitors, &t);
        assert!(drag.ready, "past the threshold, along the edge");
        assert_eq!(drag.release(), Outcome::Return);
        assert!(
            !drag_detaches(&drag.release()),
            "released at its edge: it docks back"
        );
    }

    #[test]
    fn a_catcher_press_closes_every_outside_dismissing_panel_and_a_pinned_one_stays() {
        let mut desk = Desk::new();
        for view in APPS {
            desk.open(view);
        }
        let pin = |desk: &mut Desk| {
            let pinned = Source {
                pinned: true,
                ..Default::default()
            };
            desk.resident.runtime = Some(Box::new(pinned));
        };
        assert!(desk.in_view("control", false, pin));
        desk.open(POPOUT);
        desk.catcher_press();
        assert!(!desk.shows(POPOUT), "the popout closes");
        assert!(
            !desk.shows("dashboard") && !desk.shows("launcher"),
            "both groups close"
        );
        assert!(desk.shows("control"), "the pinned group stays");
        let heard = desk.heard.join(" ");
        for view in ["dashboard", "launcher"] {
            assert!(
                heard.contains(&format!("PanelClosed {{ view: {view:?} }}")),
                "{heard}"
            );
        }
        assert!(
            !heard.contains(r#"PanelClosed { view: "control" }"#),
            "{heard}"
        );
    }

    #[test]
    fn a_press_on_a_group_closes_only_the_popout_and_focuses_that_group() {
        let mut desk = Desk::new();
        desk.open("dashboard");
        desk.open("control");
        desk.open(POPOUT);
        assert_eq!(
            desk.focus.top(&()),
            Some(0),
            "the popout opened last and is focused"
        );
        desk.press("dashboard");
        assert!(!desk.shows(POPOUT), "the press is outside the popout");
        assert!(
            desk.shows("dashboard") && desk.shows("control"),
            "no group closes"
        );
        let dashboard = desk.slots.iter().find(|g| g.app() == Some("dashboard"));
        assert_eq!(desk.focus.top(&()), dashboard.and_then(Group::id));
        desk.open(POPOUT);
        desk.press(POPOUT);
        assert!(desk.shows(POPOUT), "a press in the popout closes nothing");
        assert_eq!(desk.focus.top(&()), Some(0));
    }

    #[test]
    fn group_events_name_each_change_once() {
        let open = |view| (true, Some(view));
        assert!(group_events(open("a"), open("a"), (true, true)).is_empty());
        assert!(
            group_events((false, None), (false, Some("a")), (false, false)).is_empty(),
            "prepared"
        );
        let names = |events: Vec<UiEvent>| format!("{events:?}");
        assert_eq!(
            names(group_events((false, Some("a")), open("a"), (false, false))),
            r#"[PanelOpened { view: "a" }]"#
        );
        assert_eq!(
            names(group_events((false, Some("a")), open("a"), (true, true))),
            r#"[PanelOpened { view: "a" }]"#,
            "an open as a window has its form from move_form"
        );
        assert_eq!(
            names(group_events(open("a"), open("b"), (false, false))),
            r#"[PanelClosed { view: "a" }, PanelOpened { view: "b" }]"#
        );
        assert_eq!(
            names(group_events(open("a"), (false, Some("a")), (false, false))),
            r#"[PanelClosed { view: "a" }]"#
        );
    }

    /// B0549: a window that shows another view of its app (a navigation, an in-place restart)
    /// tells its host that view is a window before it opens; a docked group's switch has no form.
    /// B0554: that form says it switched; an open as a window's does not.
    #[test]
    fn a_window_that_switches_views_tells_its_host_the_new_view_is_a_window() {
        for window in [false, true] {
            let mut desk = Desk::new();
            if window {
                desk.form("window", "dashboard", FormStyle::Slide).unwrap();
                let form = r#"PanelForm { view: "dashboard", window: true, switched: false }"#;
                let opened = format!(r#"{form} PanelOpened {{ view: "dashboard" }}"#);
                assert_eq!(desk.heard.join(" "), opened, "an open as a window");
            } else {
                desk.open("dashboard");
            }
            desk.heard.clear();
            desk.open("dashboard-media");
            let form = if window { "window" } else { "dock" };
            assert_eq!(desk.form_of("dashboard-media"), Some(form));
            let form = r#"PanelForm { view: "dashboard-media", window: true, switched: true } "#;
            let heard = format!(
                r#"PanelClosed {{ view: "dashboard" }} {}PanelOpened {{ view: "dashboard-media" }}"#,
                if window { form } else { "" }
            );
            assert_eq!(desk.heard.join(" "), heard, "window: {window}");
        }
    }

    /// B0554: a `window` request for another view of an open group sends one form: a docked
    /// group's window is a created one, an open window's is a switch of views.
    #[test]
    fn a_window_request_for_another_view_sends_one_form() {
        for window in [false, true] {
            let mut desk = Desk::new();
            if window {
                desk.form("window", "dashboard", FormStyle::Slide).unwrap();
            } else {
                desk.open("dashboard");
            }
            desk.heard.clear();
            desk.form("window", "dashboard-media", FormStyle::Slide)
                .unwrap();
            assert_eq!(desk.form_of("dashboard-media"), Some("window"));
            let heard = desk.heard.join(" ");
            assert_eq!(heard.matches("PanelForm").count(), 1, "{heard}");
            let form = r#"PanelForm { view: "dashboard-media", window: true, switched: "#;
            assert!(heard.contains(&format!("{form}{window} }}")), "{heard}");
        }
    }

    /// B0552: a window that shows another view (an in-place restart, a navigation) saves the store
    /// with that view, so a restart brings it back there; before, nothing saved the switch.
    #[test]
    fn a_window_that_switches_views_is_saved_with_its_new_view() {
        let mut desk = Desk::new();
        desk.form("window", "dashboard", FormStyle::Slide).unwrap();
        desk.open("control"); // a docked group is never in the store
        desk.saved.clear();
        desk.open("dashboard-media");
        assert_eq!(desk.saved, ["dashboard-media"], "an in-place restart");
        let navigate = |desk: &mut Desk| desk.resident.name = Some("dashboard".into());
        assert!(desk.in_view("dashboard-media", false, navigate));
        assert_eq!(desk.saved, ["dashboard"], "a navigation (panel_navigated)");
    }

    /// B0552: an output replugged under a hidden shell brings back its windows and native pearls
    /// at once; a layer pearl, also a promoted one, waits for the show.
    #[test]
    fn under_a_hidden_shell_a_replug_brings_back_only_toplevels() {
        // (entry, pearls are native xdg toplevels, comes back while hidden)
        for (restore, xdg, back) in [
            (Restore::Window, false, true),
            (Restore::Window, true, true),
            (Restore::Pearl, true, true),
            (Restore::Pearl, false, false),
            (Restore::Skip, true, false),
        ] {
            assert_eq!(restores_hidden(restore, xdg), back, "{restore:?} xdg={xdg}");
        }
    }

    /// B0550: a group that restarts in place (a `view.open` inside it), in any form, is never the
    /// resident's selection: no `PanelSelected`. The resident's own selection still is one.
    #[test]
    fn a_group_restarting_in_place_is_never_the_residents_selection() {
        for kind in [Kind::Docked, Kind::Window, Kind::Lifted] {
            let mut desk = Desk::new();
            desk.open("dashboard");
            let form = |desk: &mut Desk| desk.resident.pearl.as_mut().unwrap().kind = kind;
            assert!(desk.in_view("dashboard", false, form));
            desk.open("dashboard-media");
            assert!(desk.shows("dashboard-media"), "{kind:?}");
            let heard = desk.heard.join(" ");
            assert!(!heard.contains("PanelSelected"), "{kind:?}: {heard}");
        }
        let mut desk = Desk::new();
        desk.open(POPOUT);
        assert_eq!(desk.heard, [format!("PanelSelected({POPOUT:?})")]);
    }
}
