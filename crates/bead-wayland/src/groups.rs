// SPDX-License-Identifier: MIT
//! B0518: app groups. A view whose [`PanelSpec::app`] is set opens in its app's docked group, a
//! slot beside pearls and guides (`Kind::Docked`), so several apps stay open at once. All views of
//! one app share that group and its one live source; opening another view of it navigates inside
//! it. Views without an app (popouts) keep the one resident panel, which no group ever touches.
//! A group is a slot that is not detached: it keeps the docked behaviours (reveal, lip tab, outside
//! dismissal, keep-alive and warm park) and none of a pearl's (float, place, detach events). Its
//! timers find it by its epoch (`with_epoch`), and its host hears `PanelOpened`/`PanelClosed`.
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

/// What a group's host hears when its (open, view) changed.
pub(crate) fn group_events(
    before: (bool, Option<&str>),
    after: (bool, Option<&str>),
) -> Vec<UiEvent> {
    let mut events = Vec::new();
    if before != after {
        if let (true, Some(view)) = before {
            events.push(UiEvent::PanelClosed { view: view.into() });
        }
        if let (true, Some(view)) = after {
            events.push(UiEvent::PanelOpened { view: view.into() });
        }
    }
    events
}

impl Group {
    /// The app a docked group serves (`None` for a pearl or a guide).
    pub(crate) fn app(&self) -> Option<&str> {
        let spec = self.panel.spec.as_ref().filter(|_| self.panel.docked());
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
        if self.panel.detached() {
            return Serve::Here; // a pearl or guide keeps its requests in place, as before
        }
        let here = self.panel.spec.as_ref().filter(|_| self.panel.docked());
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
    pub(crate) fn group_shown(&mut self, (target, name): (bool, Option<String>)) -> bool {
        let after = (self.panel.target, self.panel.name.as_deref());
        let events = group_events((target, name.as_deref()), after);
        for event in events {
            self.notify_panel_owner(event);
        }
        (target, name.as_deref()) != after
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
            .docked()
            .then(|| g.panel.output.as_ref().map(|o| self.output_id(o)))
    }
    /// Every app group, for `bead.panel state`.
    pub(crate) fn group_listing(&self) -> Vec<serde_json::Value> {
        let groups = self.slots.iter().filter(|g| g.panel.docked());
        groups
            .map(|g| {
                serde_json::json!({
                    "app": g.app(), "view": g.panel.name, "target_open": g.panel.target,
                    "output": g.panel.output.as_ref().map(|o| self.output_id(o)),
                })
            })
            .collect()
    }
    /// Close the open groups whose view `keep` refuses (all of them on a shell hide).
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

    /// `.0`: an outside press closes it (false: pinned).
    struct Source(bool);
    impl SceneSource for Source {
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
            Scene::empty(1., 1.)
        }
        fn warm_retained_bytes(&self) -> Option<usize> {
            Some(1024)
        }
        fn outside_dismiss(&self) -> bool {
            self.0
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
                now: 0.,
            }
        }
        fn swapped<R>(&mut self, id: u32, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
            let at = self.slots.iter().position(|g| g.id() == Some(id))?;
            let mut g = self.slots.remove(at);
            let before = (g.panel.target, g.panel.name.clone());
            swap_panel(&mut self.resident, &mut self.surfaces, &mut g);
            let result = f(self);
            let after = (self.resident.target, self.resident.name.as_deref());
            for event in group_events((before.0, before.1.as_deref()), after) {
                self.heard.push(format!("{event:?}"));
            }
            swap_panel(&mut self.resident, &mut self.surfaces, &mut g);
            if g.alive() {
                self.slots.insert(at, g);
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
                self.release_here(); // select_panel: the old view retires
                self.resident.name = Some(view.into());
            }
            if self.resident.runtime.is_none() {
                self.epochs += 1;
                self.resident.epoch = self.epochs;
                let warm = self.warm.take(false, view);
                self.factories += usize::from(warm.is_none());
                let cold = || Box::new(Source(true)) as Box<dyn SceneSource>;
                self.resident.runtime = Some(warm.map_or_else(cold, |entry| entry.source));
            }
            self.resident.target = true;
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
                cold: false,
                name: view.into(),
                content: false,
                resume_ms: 0.,
                first_frame_seen: false,
            });
            let now = self.now;
            let reveal = &mut self.resident.animations;
            reveal.open_to(REVEAL, true, now, 0.36, Curve::Standard);
        }
        fn close_here(&mut self) {
            let now = self.now;
            self.resident.dismiss = None;
            self.resident.target = false;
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
        fn close(&mut self, view: &str) {
            self.in_view(view, false, |desk| desk.close_here());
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

    #[test]
    fn a_catcher_press_closes_every_outside_dismissing_panel_and_a_pinned_one_stays() {
        let mut desk = Desk::new();
        for view in APPS {
            desk.open(view);
        }
        let pin = |desk: &mut Desk| desk.resident.runtime = Some(Box::new(Source(false)));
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
        assert!(group_events(open("a"), open("a")).is_empty());
        assert!(
            group_events((false, None), (false, Some("a"))).is_empty(),
            "prepared"
        );
        let names = |events: Vec<UiEvent>| format!("{events:?}");
        assert_eq!(
            names(group_events((false, Some("a")), open("a"))),
            r#"[PanelOpened { view: "a" }]"#
        );
        assert_eq!(
            names(group_events(open("a"), open("b"))),
            r#"[PanelClosed { view: "a" }, PanelOpened { view: "b" }]"#
        );
        assert_eq!(
            names(group_events(open("a"), (false, Some("a")))),
            r#"[PanelClosed { view: "a" }]"#
        );
    }
}
