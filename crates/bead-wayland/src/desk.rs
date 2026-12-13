// SPDX-License-Identifier: MIT
//! B0519: the open docked panels of an output (the resident popout and every app group) share one
//! keyboard focus stack and one outside-click catcher.
//! - BA-2: each output's stack top holds `Exclusive` keyboard focus; every other open panel is
//!   `OnDemand`. Opening a panel puts it on top, a press in an older one focuses it without a raise,
//!   and a closed one hands focus back to the one focused before it. A pass after every dispatch
//!   commits the modes, each demotion before any promotion; a draw asks for `Exclusive` only for
//!   that pass's tops.
//! - BA-3: one catcher per output while an open panel there dismisses on an outside press. Its
//!   holes are the lips and every open panel's and pearl's body; a press on it closes all such
//!   panels. Strand (an open overlay panel) stays modal: while it is open the catcher is on the
//!   Overlay layer, holes only Strand's body and a press on it closes only Strand.
//! - B0519b/c: only a panel that takes the keyboard now, or a pinned one pressed since it opened,
//!   tops the focus stack.
use super::*;

/// BA-2: open panels in the order they were opened or pressed, newest last, each on its output.
/// Key 0 is the resident (the popout); any other key is an app group's slot id. Only a panel that
/// takes the keyboard now, or a pinned one pressed since it opened, can be an output's top.
pub(crate) struct FocusStack<O> {
    order: Vec<Entry<O>>,
    /// Outputs where no panel holds the keyboard (`demote_all_docked`) until a press, or an open that takes it now.
    idle: Vec<O>,
}
struct Entry<O> {
    key: u32,
    output: O,
    /// It asks for the keyboard and is not pinned (as of the last `sync`).
    takes: Takes,
    /// A press focused it since it opened.
    pressed: bool,
    /// B0521: it opened since the last `sync`, which decides whether that open takes the keyboard
    /// from a focused window (`demote_all_docked`).
    opened: bool,
}
impl<O> Entry<O> {
    /// It can top the stack: it takes the keyboard now, or it is pinned and was pressed.
    fn eligible(&self) -> bool {
        self.takes == Takes::Now || (self.pressed && self.takes == Takes::OnClick)
    }
}
/// How an open panel takes the keyboard (`takes_keyboard`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Takes {
    /// It asks for it (or has a focused input) and is not pinned: it can hold `Exclusive`.
    Now,
    /// Pinned: only through a click (`OnDemand`).
    OnClick,
    No,
}
impl<O> Default for FocusStack<O> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            idle: Vec::new(),
        }
    }
}
impl<O: PartialEq + Clone> FocusStack<O> {
    /// A panel opened: it goes on top.
    pub(crate) fn push(&mut self, key: u32, output: O) {
        self.add(key, output, false);
    }
    /// A press in an open panel focuses it; the visual stack stays as it is (no remap).
    pub(crate) fn promote(&mut self, key: u32) {
        if let Some(at) = self.order.iter().position(|e| e.key == key) {
            let entry = self.order.remove(at);
            self.add(entry.key, entry.output, true);
        }
    }
    fn add(&mut self, key: u32, output: O, pressed: bool) {
        self.order.retain(|e| e.key != key);
        if pressed {
            self.idle.retain(|o| *o != output);
        }
        let takes = Takes::Now; // until `sync` says otherwise
        (self.order).push(Entry {
            key,
            output,
            takes,
            pressed,
            opened: !pressed,
        });
    }
    /// The hook for the window form (BA-4): a window took the keyboard, so every docked panel on
    /// `output` drops to `OnDemand` until a press there, or an open that takes the keyboard now.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn demote_all_docked(&mut self, output: O) {
        // Panels opened before the window do not take the keyboard back at the next `sync`.
        for entry in self.order.iter_mut().filter(|e| e.output == output) {
            entry.opened = false;
        }
        if !self.idle.contains(&output) {
            self.idle.push(output);
        }
    }
    /// B0547: the order a hide takes down, oldest first: each key, and whether a press focused it.
    pub(crate) fn order(&self) -> Vec<(u32, bool)> {
        self.order.iter().map(|e| (e.key, e.pressed)).collect()
    }
    /// B0547: a show puts that order back (keys as they are now) above the opens that reopened
    /// them, which take nothing from a window that held the keyboard before the hide.
    pub(crate) fn restore(&mut self, order: Vec<(u32, O, bool)>) {
        for (key, output, pressed) in order {
            self.order.retain(|e| e.key != key);
            let (takes, opened) = (Takes::Now, false); // `takes` until `sync` says otherwise
            (self.order).push(Entry {
                key,
                output,
                takes,
                pressed,
                opened,
            });
        }
    }
    pub(crate) fn top(&self, output: &O) -> Option<u32> {
        if self.idle.contains(output) {
            return None;
        }
        let eligible = |e: &&Entry<O>| e.output == *output && e.eligible();
        self.order.iter().rev().find(eligible).map(|e| e.key)
    }
    /// Keep only the `open` panels (key, output, how it takes the keyboard): a closed one hands
    /// focus down the order. Put any opened by another path on top, and return each output's top:
    /// the panels that hold the keyboard.
    pub(crate) fn sync(&mut self, open: &[(u32, O, Takes)]) -> Vec<u32> {
        (self.order).retain(|e| open.iter().any(|(key, ..)| *key == e.key));
        for (key, output, takes) in open {
            if !self.order.iter().any(|e| e.key == *key) {
                self.push(*key, output.clone());
            }
            let entry = self.order.iter_mut().find(|e| e.key == *key).unwrap();
            (entry.output, entry.takes) = (output.clone(), *takes);
            // B0521: only an open that takes the keyboard now takes it from a focused window; a
            // pinned panel's open leaves it there.
            // A cold source reads as pinned until it reports, so `OnClick` leaves the open pending.
            if entry.opened && *takes != Takes::OnClick {
                entry.opened = false;
                if *takes == Takes::Now {
                    self.idle.retain(|o| o != output);
                }
            }
        }
        let tops = self
            .order
            .iter()
            .filter(|e| self.top(&e.output) == Some(e.key));
        tops.map(|e| e.key).collect()
    }
}

/// The commits that take each panel's keyboard mode from `now` to `want`, every demotion first: two
/// `Exclusive` layers never coexist, not even between two commits.
pub(crate) fn focus_commits(
    panels: &[(u32, KeyboardInteractivity, KeyboardInteractivity)],
) -> Vec<(u32, KeyboardInteractivity)> {
    let mut commits: Vec<_> = panels
        .iter()
        .filter(|(_, now, want)| now != want)
        .map(|&(key, _, want)| (key, want))
        .collect();
    commits.sort_by_key(|&(_, want)| want == KeyboardInteractivity::Exclusive);
    commits
}

/// BA-3: a catcher's input on an output of `size`: all of it but the bar strip (`bar` deep at
/// `edge`), less a hole for each lip and each open panel's body.
pub(crate) fn catcher_input(
    (width, height): (i32, i32),
    edge: bead_core::Edge,
    bar: i32,
    lips: &[[i32; 4]],
    bodies: &[[i32; 4]],
) -> ([i32; 4], Vec<[i32; 4]>) {
    use bead_core::Edge;
    let across = matches!(edge, Edge::Top | Edge::Bottom);
    let bar = bar.clamp(0, if across { height } else { width });
    let bounds = match edge {
        Edge::Top => [0, bar, width, height - bar],
        Edge::Bottom => [0, 0, width, height - bar],
        Edge::Left => [bar, 0, width - bar, height],
        Edge::Right => [0, 0, width - bar, height],
    };
    (bounds, lips.iter().chain(bodies).copied().collect())
}

/// An open panel that has a catcher record and whose source closes on an outside press (a dead
/// source too). A pinned panel's source keeps it open.
pub(crate) fn dismisses_outside(p: &PanelState) -> bool {
    p.target
        && p.dismiss.is_some()
        && (p.runtime.as_ref()).is_none_or(|r| r.outside_dismiss() || !r.alive())
}

/// B0540: a start that failed before its source was set leaves a panel nothing can close (a close
/// needs its source), so it is not open: no catcher, Strand modal or keyboard entry stays for it.
pub(crate) fn drop_failed_open(p: &mut PanelState) {
    if p.runtime.is_none() {
        (p.target, p.open, p.dismiss) = (false, None, None);
    }
}

/// How an open panel takes the keyboard: now when it asks for it (or has a focused text input)
/// and is not pinned, on a click when pinned.
pub(crate) fn takes_keyboard(p: &PanelState) -> Takes {
    let (Some(spec), source) = (&p.spec, p.runtime.as_ref()) else {
        return Takes::No;
    };
    if source.is_some_and(|r| !r.outside_dismiss()) {
        Takes::OnClick
    } else if (spec.keyboard_focus && !spec.text_focus_only)
        || source.is_some_and(|r| r.surrounding_text().is_some())
    {
        Takes::Now
    } else {
        Takes::No
    }
}

/// Strand: an open overlay panel, docked (a pearl never is). It is modal over the panels it covers
/// on its output: they get no catcher hole, and an outside press closes only it.
pub(crate) fn modal(p: &PanelState) -> bool {
    p.target && !p.detached() && matches!(&p.spec, Some(spec) if spec.overlay)
}

/// The panels a press on `output`'s catcher closes; while Strand is open there, only Strand.
pub(crate) fn outside_closes<'a>(
    output: &wl_output::WlOutput,
    panels: impl Iterator<Item = (u32, &'a PanelState)>,
) -> Vec<u32> {
    let on: Vec<_> = panels
        .filter(|(_, p)| p.output.as_ref() == Some(output))
        .collect();
    let strand = on.iter().any(|(_, p)| modal(p));
    let closes = on.into_iter().filter(|(_, p)| {
        let here = p.dismiss.as_ref().is_some_and(|d| d.output == *output);
        here && dismisses_outside(p) && (modal(p) || !strand)
    });
    closes.map(|(key, _)| key).collect()
}

/// A press on an open app group closes the popout on its output: the press is outside the popout.
/// A press on Strand closes nothing it covers.
pub(crate) fn press_closes_popout(popout: &PanelState, group: &PanelState) -> bool {
    dismisses_outside(popout) && popout.output == group.output && !modal(group)
}

/// The bodies a catcher leaves holes for, from each panel on its output with its input rects:
/// every open panel's and pearl's, or only Strand's while it covers the others.
pub(crate) fn catcher_bodies(panels: &[(&PanelState, Vec<[i32; 4]>)]) -> Vec<[i32; 4]> {
    let strand = panels.iter().any(|(p, _)| modal(p));
    let holed = panels.iter().filter(|(p, _)| modal(p) || !strand);
    holed.flat_map(|(_, rects)| rects.iter().copied()).collect()
}

/// An open docked panel, as the last pass saw it.
#[derive(Clone, PartialEq)]
pub(crate) struct Open {
    key: u32,
    output: wl_output::WlOutput,
    /// It has a catcher record, so it is in the focus stack.
    focus: bool,
    /// How it takes the keyboard (`takes_keyboard`).
    takes: Takes,
    /// Its output needs a catcher.
    catches: bool,
    /// Strand: its output keeps a catcher, on the Overlay layer, covering the other panels.
    modal: bool,
}

/// The outputs that keep a catcher, each with whether it is Strand's Overlay one: every output with
/// an open panel that catches (or Strand), and (B0531) a catcher that took a press, on its layer,
/// until the release.
fn catcher_outputs(
    open: &[Open],
    held: Option<(&wl_output::WlOutput, bool)>,
) -> Vec<(wl_output::WlOutput, bool)> {
    let mut wanted: Vec<(wl_output::WlOutput, bool)> = Vec::new();
    for o in open.iter().filter(|o| o.catches || o.modal) {
        if !wanted.iter().any(|(output, _)| *output == o.output) {
            let modal = open.iter().any(|m| m.modal && m.output == o.output);
            wanted.push((o.output.clone(), modal));
        }
    }
    if let Some((output, overlay)) = held
        && !wanted.iter().any(|(o, _)| o == output)
    {
        wanted.push((output.clone(), overlay));
    }
    wanted
}
/// BA-3: the one outside-click catcher on an output: a transparent full-output layer with holes.
pub(crate) struct Catcher {
    output: wl_output::WlOutput,
    overlay: bool,
    size: Option<(i32, i32)>,
    input: Option<([i32; 4], Vec<[i32; 4]>)>,
    layer: LayerSurface,
    viewport: WpViewport,
    buffer: smithay_client_toolkit::shm::slot::Buffer,
    attached: bool,
    _pool: SlotPool,
}
impl Drop for Catcher {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}

#[derive(Default)]
pub(crate) struct Desk {
    pub(crate) focus: FocusStack<wl_output::WlOutput>,
    /// The panels the last pass gave the keyboard: a draw asks for `Exclusive` only for these.
    held: Vec<u32>,
    /// The open panels the catchers were last built for.
    open: Vec<Open>,
    catchers: Vec<Catcher>,
    /// A lip, an output size or a panel body may have moved: rebuild the catchers' input.
    pub(crate) stale: bool,
    /// B0531: the output whose catcher took a press: it keeps that catcher until the press's
    /// release (or a pointer leave), so the release never reaches the window below.
    pub(crate) pressed: Option<wl_output::WlOutput>,
    /// The last rebuild's error, logged once.
    error: Option<String>,
}
impl Desk {
    /// The open panels are now `open`: true when the catchers need a rebuild.
    fn changed(&mut self, open: Vec<Open>) -> bool {
        let stale = std::mem::take(&mut self.stale) || open != self.open;
        self.open = open;
        stale
    }
    /// A rebuild's outcome: a new error, to log once. A failed rebuild is retried on the next real
    /// change (an open, a close, a frame, a control change or a configure), never on its own.
    fn rebuilt(&mut self, result: Result<(), String>) -> Option<String> {
        let error = result.err();
        let new = error.clone().filter(|e| self.error.as_ref() != Some(e));
        self.error = error;
        new
    }
}

impl App {
    /// The resident and every app group, each with its companion surfaces (the resident's
    /// `surfaces` also hold the bar's).
    fn keyed_panels(&self) -> impl Iterator<Item = (u32, &PanelState, &[Surface])> {
        let groups = self.slots.iter().filter(|g| g.panel.docked());
        std::iter::once((0, &self.panel, &self.surfaces[..]))
            .chain(groups.filter_map(|g| Some((g.id()?, &g.panel, &g.surfaces[..]))))
    }
    /// The panel in place's key in the focus stack.
    pub(crate) fn focus_key(&self) -> u32 {
        self.panel.pearl.map_or(0, |info| info.id)
    }
    /// The panel in place held the keyboard at the last pass, so a draw may ask for `Exclusive`.
    pub(crate) fn focus_held(&self) -> bool {
        self.desk.held.contains(&self.focus_key())
    }
    /// After every dispatch: one keyboard owner per output, then the catchers.
    pub(crate) fn sync_desk(&mut self) {
        let catching = !self.hidden && !self.options.test_passive;
        let open: Vec<Open> = (self.keyed_panels())
            .filter_map(|(key, p, _)| {
                Some(Open {
                    key,
                    output: p.output.clone().filter(|_| p.target)?,
                    focus: p.dismiss.is_some(),
                    takes: takes_keyboard(p),
                    catches: catching && dismisses_outside(p),
                    modal: catching && modal(p),
                })
            })
            .collect();
        let focus: Vec<_> = (open.iter().filter(|o| o.focus))
            .map(|o| (o.key, o.output.clone(), o.takes))
            .collect();
        let held = self.desk.focus.sync(&focus);
        if held != self.desk.held {
            self.desk.held = held;
            self.apply_focus();
        }
        if self.desk.changed(open) {
            let result = self.sync_catchers();
            if let Some(error) = self.desk.rebuilt(result) {
                eprintln!("DISMISS_INPUT_ERROR {error}");
            }
        }
    }
    /// Commit the keyboard modes `held` asks for, on panels a draw already gave a mode: only the
    /// layer state, no buffer.
    fn apply_focus(&mut self) {
        let modes: Vec<_> = (self.keyed_panels())
            .filter_map(|(key, p, surfaces)| {
                let now = (surfaces.iter().filter(|s| s.companion)).find_map(|s| {
                    s.keyboard_visible
                        .filter(|m| *m != KeyboardInteractivity::None)
                })?;
                let exclusive = self.desk.held.contains(&key)
                    && (p.runtime.as_ref()).is_none_or(|r| r.outside_dismiss());
                let want = if exclusive {
                    KeyboardInteractivity::Exclusive
                } else {
                    KeyboardInteractivity::OnDemand
                };
                Some((key, now, want))
            })
            .collect();
        for (key, mode) in focus_commits(&modes) {
            let surfaces = if key == 0 {
                &mut self.surfaces
            } else if let Some(g) = self.slots.iter_mut().find(|g| g.id() == Some(key)) {
                &mut g.surfaces
            } else {
                continue;
            };
            for s in surfaces.iter_mut().filter(|s| {
                s.companion
                    && s.keyboard_visible
                        .is_some_and(|m| m != KeyboardInteractivity::None)
            }) {
                s.layer.set_keyboard_interactivity(mode);
                s.keyboard_visible = Some(mode);
                s.commit();
            }
            bead_core::vprintln!("PANEL_FOCUS key={key} mode={mode:?}");
        }
    }
    /// One catcher per output with a panel that dismisses on an outside press, or with Strand
    /// open (it then closes nothing if nothing there dismisses); on the Overlay layer while Strand
    /// is open. Each catcher's input follows the lips and the open panels. An error on one output
    /// leaves the others built; it is the one returned.
    fn sync_catchers(&mut self) -> Result<(), String> {
        let held = (self.desk.pressed.as_ref())
            .and_then(|p| self.desk.catchers.iter().find(|c| c.output == *p))
            .map(|c| (&c.output, c.overlay));
        let wanted = catcher_outputs(&self.desk.open, held);
        let mut result = Ok(());
        for (output, overlay) in &wanted {
            let built =
                (self.desk.catchers.iter()).any(|c| c.output == *output && c.overlay == *overlay);
            if !built {
                match self.create_catcher(output, *overlay) {
                    Ok(catcher) => self.desk.catchers.push(catcher),
                    Err(error) => result = Err(error),
                }
            }
        }
        // On a layer change (Strand opens or closes) the old catcher stays until the new one shows.
        let shown = |c: &Catcher| (c.output.clone(), c.overlay, c.attached);
        let shown: Vec<_> = self.desk.catchers.iter().map(shown).collect();
        (self.desk.catchers).retain(|c| {
            let wanted_here = wanted.iter().find(|(o, _)| *o == c.output);
            wanted_here.is_some_and(|(o, overlay)| {
                *overlay == c.overlay || !shown.contains(&(o.clone(), *overlay, true))
            })
        });
        for at in 0..self.desk.catchers.len() {
            if let Err(error) = self.set_catcher_input(at) {
                result = Err(error);
            }
        }
        result
    }
    fn set_catcher_input(&mut self, at: usize) -> Result<(), String> {
        let catcher = &self.desk.catchers[at];
        let output = catcher.output.clone();
        let Some(size) =
            (catcher.size).or_else(|| self.output.info(&output).and_then(|info| info.logical_size))
        else {
            return Ok(());
        };
        // After dispatch `options.bar` is the bar's own (panel events run with it cleared).
        let bar = (self.surfaces.iter())
            .find(|s| self.options.bar && !s.companion && s.output == output)
            .map_or(0, |s| match self.options.edge {
                bead_core::Edge::Top | bead_core::Edge::Bottom => s.height as i32,
                bead_core::Edge::Left | bead_core::Edge::Right => s.width as i32,
            });
        let control = self.options.control.as_ref();
        let hover = (self.keyed_panels())
            .filter(|(_, p, _)| p.target && p.output.as_ref() == Some(&output))
            .all(|(_, p, _)| control.is_some_and(|c| c.edge_hover_allowed(p.name.as_deref())));
        let lips = (control.filter(|_| hover))
            .map(|c| c.edge_input_regions(size))
            .unwrap_or_default();
        let lips: Vec<_> = (lips.iter())
            .map(|r| [r.x as i32, r.y as i32, r.w as i32, r.h as i32])
            .collect();
        // Stacking inside one layer is the compositor's choice (sway 1.9 keeps an older catcher
        // above a newer panel), so every panel body is a hole: the popout's, each group's and each
        // layer pearl's (`catcher_bodies` keeps only Strand's while it is open).
        let rect = |s: &Surface| {
            let (x, y) = s.layer.state().origin((s.width, s.height), size);
            let [dx, dy, w, h] = (s.input_rect).unwrap_or([0, 0, s.width as i32, s.height as i32]);
            [x + dx, y + dy, w, h]
        };
        let pearls = self.slots.iter().filter(|g| g.is_pearl());
        let panels: Vec<_> = (self.keyed_panels())
            .map(|(_, p, surfaces)| (p, surfaces))
            .chain(pearls.map(|g| (&g.panel, &g.surfaces[..])))
            .filter(|(p, _)| p.output.as_ref() == Some(&output))
            .map(|(p, surfaces)| {
                let shown = (surfaces.iter())
                    .filter(|s| s.companion && s.output == output && s.configured)
                    .filter(|s| s.input_visible == Some(true) && s.native.is_none());
                (p, shown.map(rect).collect::<Vec<_>>())
            })
            .collect();
        let bodies = catcher_bodies(&panels);
        let input = catcher_input(size, self.options.edge, bar, &lips, &bodies);
        let catcher = &mut self.desk.catchers[at];
        if catcher.input.as_ref() == Some(&input) {
            return Ok(());
        }
        let region = Region::new(&self.compositor).map_err(|e| e.to_string())?;
        let ([x, y, w, h], holes) = &input;
        if *w > 0 && *h > 0 {
            region.add(*x, *y, *w, *h);
        }
        for [x, y, w, h] in holes {
            region.wl_region().subtract(*x, *y, *w, *h);
        }
        let surface = catcher.layer.wl_surface();
        surface.set_input_region(Some(region.wl_region()));
        catcher.layer.commit();
        catcher.input = Some(input);
        Ok(())
    }
    fn create_catcher(
        &self,
        output: &wl_output::WlOutput,
        overlay: bool,
    ) -> Result<Catcher, String> {
        // Everything that can fail comes before the surface: a failure leaves nothing behind.
        let manager = (self.viewporter.as_ref()).ok_or("dismissal requires viewporter")?;
        let empty = Region::new(&self.compositor).map_err(|e| e.to_string())?;
        let mut pool = SlotPool::new(4096, &self.shm).map_err(|e| e.to_string())?;
        let (buffer, bytes) = pool
            .create_buffer(1, 1, 4, wl_shm::Format::Argb8888)
            .map_err(|e| e.to_string())?;
        bytes.fill(0);
        let surface = self.compositor.create_surface(&self.qh);
        let viewport = manager.get_viewport(&surface, &self.qh, ());
        let layer = self.layers.create_layer_surface(
            &self.qh,
            surface,
            if overlay { Layer::Overlay } else { Layer::Top },
            Some("bead-panel-dismiss"),
            Some(output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.wl_surface().set_input_region(Some(empty.wl_region()));
        layer.commit();
        Ok(Catcher {
            output: output.clone(),
            overlay,
            size: None,
            input: None,
            layer,
            viewport,
            buffer,
            attached: false,
            _pool: pool,
        })
    }
    /// A catcher's configure: its one transparent pixel spans the output. False: not a catcher.
    pub(crate) fn catcher_configure(&mut self, layer: &LayerSurface, (w, h): (u32, u32)) -> bool {
        let Some(catcher) = self.desk.catchers.iter_mut().find(|c| c.layer == *layer) else {
            return false;
        };
        let size = (w.max(1) as i32, h.max(1) as i32);
        catcher.size = Some(size);
        catcher.viewport.set_destination(size.0, size.1);
        layer.wl_surface().damage_buffer(0, 0, 1, 1);
        if !catcher.attached {
            if let Err(error) = catcher.buffer.attach_to(layer.wl_surface()) {
                self.fail(error);
                return true;
            }
            catcher.attached = true;
        }
        layer.commit();
        self.desk.stale = true;
        true
    }
    pub(crate) fn catcher_output(
        &self,
        surface: &wl_surface::WlSurface,
    ) -> Option<wl_output::WlOutput> {
        let catcher = self
            .desk
            .catchers
            .iter()
            .find(|c| c.layer.wl_surface() == surface);
        catcher.map(|c| c.output.clone())
    }
    /// BA-3: a press on `output`'s catcher closes every open panel there that dismisses on an
    /// outside press (the popout and the app groups). The press goes no further.
    pub(crate) fn catcher_pressed(&mut self, output: &wl_output::WlOutput, position: (f64, f64)) {
        if self.dismiss_press_on_open_strip(output, position) {
            return;
        }
        let panels = self.keyed_panels().map(|(key, p, _)| (key, p));
        for key in outside_closes(output, panels) {
            if key == 0 {
                self.close_panel();
            } else {
                self.in_slot(key, |app| app.close_panel());
            }
        }
    }
    /// A press on an open docked panel focuses it without a raise (BA-2). On an app group it first
    /// closes the popout on that output (BA-3); the press then reaches the group.
    pub(crate) fn panel_pressed(&mut self, surface: &wl_surface::WlSurface) {
        let group = self
            .slots
            .iter()
            .find(|g| g.panel.docked() && g.owns(surface));
        let key = if let Some(g) = group {
            if press_closes_popout(&self.panel, &g.panel) {
                let id = g.id();
                self.close_panel();
                id
            } else {
                g.id()
            }
        } else if (self.surfaces.iter()).any(|s| s.companion && s.owns_surface(surface)) {
            Some(0)
        } else {
            None
        };
        if let Some(key) = key {
            self.desk.focus.promote(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyboardInteractivity::{Exclusive, OnDemand};
    use wayland_client::Proxy;

    /// One output for every panel: an inert proxy.
    fn output() -> wl_output::WlOutput {
        let (client, _server) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection = wayland_client::Connection::from_socket(client).unwrap();
        wl_output::WlOutput::inert(connection.backend().downgrade())
    }
    fn spec(overlay: bool, keyboard_focus: bool, text_focus_only: bool) -> PanelSpec {
        PanelSpec {
            engages_decorations: false,
            overlay,
            retain_when_closed: false,
            passive: false,
            keyboard_focus,
            text_focus_only,
            initial_open: false,
            factory: std::sync::Arc::new(|_| Err("unused".into())),
            fallback: Scene::empty(1., 1.),
            fallback_factory: None,
            renderer: RendererKind::Cpu,
            position: None,
            app: None,
            window: None,
        }
    }
    /// An open panel on `output` that takes the keyboard (with its catcher record), as
    /// `start_panel` leaves it; `overlay` makes it Strand.
    fn open_on(output: &wl_output::WlOutput, overlay: bool) -> PanelState {
        let mut panel = PanelState::empty(0, None, Some(spec(overlay, true, false)));
        panel.target = true;
        panel.output = Some(output.clone());
        let output = output.clone();
        panel.dismiss = Some(crate::panel::Dismiss { output });
        panel
    }
    /// A source that keeps its panel open on outside presses (a pinned panel).
    struct Pinned;
    impl SceneSource for Pinned {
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
        fn outside_dismiss(&self) -> bool {
            false
        }
    }

    /// B0540, a helper test (`start_panel_with_source` calls `drop_failed_open` on any error; that
    /// call needs a live App): a cold start that failed has no source to close it, so it leaves no
    /// catcher that would swallow every press on its output, and no Strand modal.
    #[test]
    fn a_failed_cold_start_leaves_no_catcher() {
        let output = output();
        let mut failed = open_on(&output, true);
        drop_failed_open(&mut failed);
        assert!(!dismisses_outside(&failed) && !modal(&failed));
        let mut started = open_on(&output, true);
        started.runtime = Some(Box::new(Pinned));
        drop_failed_open(&mut started);
        assert!(started.target && modal(&started), "its source can close it");
    }

    #[test]
    fn strand_stays_modal_over_the_panels_it_covers() {
        let output = output();
        let (popout, group, strand) = (
            open_on(&output, false),
            open_on(&output, false),
            open_on(&output, true),
        );
        // A layer pearl, even one showing an overlay view, is never the modal overlay.
        let mut pearl = open_on(&output, true);
        pearl.pearl = Some(Info {
            id: 9,
            kind: Kind::Pearl,
            rect: Default::default(),
        });
        assert!(!modal(&pearl));
        let ([p, g, s, l], lip) = (
            [
                [0, 0, 9, 9],
                [100, 0, 9, 9],
                [0, 0, 1920, 900],
                [500, 500, 9, 9],
            ],
            [0, 0, 4, 80],
        );
        let bodies = |strand_open: bool| {
            let mut panels = vec![(&popout, vec![p]), (&group, vec![g]), (&pearl, vec![l])];
            if strand_open {
                panels.push((&strand, vec![s]));
            }
            catcher_bodies(&panels)
        };
        assert_eq!(
            bodies(false),
            [p, g, l],
            "the popout, the group and the overlay pearl"
        );
        assert_eq!(
            bodies(true),
            [s],
            "only Strand: a press never reaches what it covers"
        );
        let (_, holes) = catcher_input(
            (1920, 1080),
            bead_core::Edge::Top,
            30,
            &[lip],
            &bodies(true),
        );
        assert_eq!(holes, [lip, s], "the lips stay reachable");
        let panels = [(0, &popout), (1, &group), (2, &strand)];
        assert_eq!(
            outside_closes(&output, panels.into_iter()),
            [2],
            "a press closes only Strand"
        );
        assert_eq!(
            outside_closes(&output, panels.into_iter().take(2)),
            [0, 1],
            "without it, both"
        );
        assert!(
            !press_closes_popout(&popout, &strand),
            "a press on Strand closes nothing"
        );
        assert!(press_closes_popout(&popout, &group));
    }

    #[test]
    fn only_a_panel_that_takes_the_keyboard_or_a_pressed_pinned_one_tops_the_focus_stack() {
        use Takes::{No, Now, OnClick};
        let output = output();
        let mut pinned = open_on(&output, false);
        pinned.runtime = Some(Box::new(Pinned));
        let mut search = open_on(&output, false);
        search.spec = Some(spec(false, true, true)); // text_focus_only, no input focused yet
        assert_eq!(takes_keyboard(&open_on(&output, false)), Now);
        assert_eq!(takes_keyboard(&pinned), OnClick, "pinned: only on a click");
        assert_eq!(takes_keyboard(&search), No, "no focused input: no keyboard");
        let mut focus = FocusStack::<u8>::default();
        focus.push(1, 0);
        focus.push(2, 0);
        let pinned_over = [(1, 0, Now), (2, 0, OnClick)];
        assert_eq!(focus.sync(&pinned_over), [1], "the pinned 2 opened over 1");
        focus.promote(2);
        assert_eq!(focus.sync(&pinned_over), [2], "a click on it focuses it");
        focus.push(3, 0);
        let open = |takes| [(1, 0, Now), (2, 0, OnClick), (3, 0, takes)];
        assert_eq!(
            focus.sync(&open(No)),
            [2],
            "the search opened with no input focused"
        );
        assert_eq!(focus.sync(&open(Now)), [3], "its input took focus");
        assert_eq!(focus.sync(&pinned_over), [2], "it closed: back to 2");
        // A press on a panel that takes no keyboard (a text_focus_only one outside its input, or
        // after its input blurred) never takes the top from the one that does.
        let mut focus = FocusStack::<u8>::default();
        focus.push(1, 0);
        focus.push(3, 0);
        let open = |takes| [(1, 0, Now), (3, 0, takes)];
        assert_eq!(focus.sync(&open(No)), [1]);
        focus.promote(3);
        assert_eq!(
            focus.sync(&open(No)),
            [1],
            "a press outside its input: 1 keeps it"
        );
        assert_eq!(focus.sync(&open(Now)), [3], "its input focused");
        assert_eq!(focus.sync(&open(No)), [1], "its input blurred: back to 1");
    }

    #[test]
    fn a_catcher_that_took_a_press_stays_until_its_release() {
        let o = output();
        let open = |catches| Open {
            key: 0,
            output: o.clone(),
            focus: true,
            takes: Takes::Now,
            catches,
            modal: false,
        };
        assert_eq!(catcher_outputs(&[open(true)], None).len(), 1);
        // The press closed the panel: nothing open, but the pressed catcher stays for the release.
        assert!(catcher_outputs(&[], None).is_empty());
        let kept = catcher_outputs(&[], Some((&o, false)));
        assert_eq!(kept.len(), 1, "kept until the release");
        assert!(!kept[0].1, "on the layer it has");
        assert_eq!(
            catcher_outputs(&[open(true)], Some((&o, false))).len(),
            1,
            "never twice"
        );
    }
    #[test]
    fn the_catchers_rebuild_when_a_panel_opens_or_closes_and_when_marked_stale() {
        let output = output();
        let mut desk = Desk::default();
        let panel = |key| Open {
            key,
            output: output.clone(),
            focus: true,
            takes: Takes::Now,
            catches: true,
            modal: false,
        };
        assert!(!desk.changed(Vec::new()), "nothing open, nothing to build");
        assert!(desk.changed(vec![panel(0)]), "the popout opened");
        assert!(!desk.changed(vec![panel(0)]), "the same panels: no rebuild");
        assert!(desk.changed(vec![panel(0), panel(7)]), "a group opened");
        desk.stale = true; // a frame moved a body
        assert!(desk.changed(vec![panel(0), panel(7)]));
        assert!(!desk.stale, "the mark is spent");
        assert!(desk.changed(vec![panel(7)]), "the popout closed");
        // A failed rebuild (no catcher could be made) logs once and waits for the next change.
        let failed = || Err::<(), _>("no shm".to_string());
        assert_eq!(desk.rebuilt(failed()), Some("no shm".into()), "logged");
        assert!(
            !desk.changed(vec![panel(7)]),
            "it does not reschedule itself"
        );
        assert_eq!(
            desk.rebuilt(failed()),
            None,
            "the same error is not logged again"
        );
        assert!(
            desk.changed(vec![panel(7), panel(8)]),
            "the next change retries"
        );
        assert_eq!(desk.rebuilt(Ok(())), None);
        assert_eq!(
            desk.rebuilt(failed()),
            Some("no shm".into()),
            "a new failure logs"
        );
    }

    #[test]
    fn the_stack_focuses_the_newest_a_press_promotes_and_esc_falls_back_in_focus_order() {
        let mut focus = FocusStack::<u8>::default();
        for key in [0, 1, 2, 3] {
            focus.push(key, 0);
        }
        assert_eq!(focus.top(&0), Some(3), "the newest opened is focused");
        focus.promote(1);
        assert_eq!(focus.top(&0), Some(1), "a press focuses an older panel");
        focus.promote(9);
        assert_eq!(
            focus.top(&0),
            Some(1),
            "a press outside the stack changes nothing"
        );
        // Esc closes the focused panel each time: focus falls back to the one focused before it.
        let mut open = vec![
            (0, 0, Takes::Now),
            (1, 0, Takes::Now),
            (2, 0, Takes::Now),
            (3, 0, Takes::Now),
        ];
        let mut order = Vec::new();
        while let Some(top) = focus.top(&0) {
            order.push(top);
            open.retain(|(key, ..)| *key != top);
            focus.sync(&open);
        }
        assert_eq!(order, [1, 3, 2, 0]);
        assert!(
            focus.sync(&[]).is_empty(),
            "none open: nobody holds the keyboard"
        );
    }

    #[test]
    fn each_output_has_its_own_top_and_a_closed_panel_leaves_the_order() {
        let mut focus = FocusStack::<u8>::default();
        focus.push(1, 0);
        focus.push(2, 1);
        focus.push(3, 0);
        assert_eq!(
            focus.sync(&[(1, 0, Takes::Now), (2, 1, Takes::Now), (3, 0, Takes::Now)]),
            [2, 3]
        );
        assert_eq!(
            focus.sync(&[(1, 0, Takes::Now), (2, 1, Takes::Now)]),
            [1, 2],
            "3 closed: 1 again"
        );
        assert_eq!(
            focus.sync(&[(1, 0, Takes::Now), (2, 1, Takes::Now), (4, 1, Takes::Now)]),
            [1, 4],
            "4 opened elsewhere: on top"
        );
        assert_eq!(
            focus.sync(&[(1, 0, Takes::Now), (2, 0, Takes::Now), (4, 1, Takes::Now)]),
            [2, 4],
            "2 moved to output 0"
        );
    }

    #[test]
    fn demote_all_docked_frees_the_keyboard_until_the_next_open_or_press_there() {
        let mut focus = FocusStack::<u8>::default();
        let open = [(1, 0, Takes::Now), (2, 0, Takes::Now), (3, 1, Takes::Now)];
        for (key, output, _) in open {
            focus.push(key, output);
        }
        focus.demote_all_docked(0);
        assert_eq!(
            focus.sync(&open),
            [3],
            "no panel on 0 holds the keyboard; 1 is untouched"
        );
        let modes = [(1, OnDemand, OnDemand), (2, Exclusive, OnDemand)];
        assert_eq!(
            focus_commits(&modes),
            [(2, OnDemand)],
            "the old top drops to OnDemand"
        );
        focus.promote(1);
        assert_eq!(focus.sync(&open), [3, 1], "a press focuses one again");
        focus.demote_all_docked(0);
        focus.push(4, 0);
        assert_eq!(
            focus.sync(&[(1, 0, Takes::Now), (4, 0, Takes::Now), (3, 1, Takes::Now)]),
            [3, 4],
            "so does an open"
        );
    }

    /// B0521: while a window holds the keyboard, a pinned panel's open leaves it there.
    #[test]
    fn a_pinned_open_does_not_take_the_keyboard_back_from_a_focused_window() {
        let mut focus = FocusStack::<u8>::default();
        let older = (1, 0, Takes::Now);
        focus.push(1, 0);
        focus.sync(&[older]);
        focus.demote_all_docked(0);
        let pinned = (2, 0, Takes::OnClick);
        focus.push(2, 0); // start_panel, before its source says it is pinned
        assert!(
            focus.sync(&[older, pinned]).is_empty(),
            "the older panel does not get the keyboard back"
        );
        // A cold source reads as pinned until its first report: its open is judged then.
        focus.push(4, 0);
        let cold = [older, pinned, (4, 0, Takes::OnClick)];
        assert!(focus.sync(&cold).is_empty(), "not yet known");
        let reported = [older, pinned, (4, 0, Takes::Now)];
        assert_eq!(
            focus.sync(&reported),
            [4],
            "it takes the keyboard after all"
        );
        assert_eq!(
            focus.sync(&reported[..2]),
            [1],
            "and hands it down when it closes"
        );
        focus.demote_all_docked(0);
        focus.promote(2);
        assert_eq!(focus.sync(&[older, pinned]), [2], "a click still does");
        focus.demote_all_docked(0);
        let opened = (3, 0, Takes::Now);
        focus.push(3, 0);
        assert_eq!(
            focus.sync(&[older, pinned, opened]),
            [3],
            "a keyboard-taking open takes it"
        );
    }

    /// `App`'s keyboard path for panels 0 (the popout) to 3 on one output: an open's first frame
    /// is drawn before or after the pass, the pass commits `focus_commits` one at a time, and a
    /// close drops the keyboard at once. After each commit no two panels are `Exclusive`.
    struct Seat {
        focus: FocusStack<u8>,
        open: Vec<u32>,
        modes: std::collections::BTreeMap<u32, KeyboardInteractivity>,
        held: Vec<u32>,
        draw_first: bool,
    }
    impl Seat {
        fn new(draw_first: bool) -> Self {
            Self {
                focus: FocusStack::default(),
                open: Vec::new(),
                modes: Default::default(),
                held: Vec::new(),
                draw_first,
            }
        }
        fn check(&self, step: &str) {
            let exclusive = self.modes.values().filter(|m| **m == Exclusive).count();
            assert!(
                exclusive <= 1,
                "{step}: {exclusive} Exclusive in {:?}",
                self.modes
            );
        }
        fn draw(&mut self, key: u32) {
            let mode = if self.held.contains(&key) {
                Exclusive
            } else {
                OnDemand
            };
            self.modes.insert(key, mode);
            self.check("draw");
        }
        fn pass(&mut self) {
            let open: Vec<_> = self.open.iter().map(|key| (*key, 0, Takes::Now)).collect();
            self.held = self.focus.sync(&open);
            let modes: Vec<_> = (self.modes.iter())
                .map(|(key, now)| {
                    let want = if self.held.contains(key) {
                        Exclusive
                    } else {
                        OnDemand
                    };
                    (*key, *now, want)
                })
                .collect();
            for (key, mode) in focus_commits(&modes) {
                self.modes.insert(key, mode);
                self.check("commit");
            }
            assert_eq!(self.held, Vec::from_iter(self.focus.top(&0)));
            for (key, mode) in &self.modes {
                assert_eq!(*mode == Exclusive, self.held.contains(key), "only the top");
            }
        }
        fn open(&mut self, key: u32) {
            self.focus.push(key, 0);
            self.open.push(key);
            if self.draw_first {
                self.draw(key);
                self.pass();
            } else {
                self.pass();
                self.draw(key);
            }
        }
        fn press(&mut self, key: u32) {
            self.focus.promote(key);
            self.pass();
        }
        fn close(&mut self, key: u32) {
            self.open.retain(|k| *k != key);
            self.modes.remove(&key);
            self.pass();
        }
        fn esc(&mut self) -> u32 {
            let top = self.focus.top(&0).unwrap();
            self.close(top);
            top
        }
    }

    /// Every order of the four panels.
    fn orders() -> Vec<Vec<u32>> {
        let mut all = vec![vec![]];
        for _ in 0..4 {
            let mut longer = Vec::new();
            for order in &all {
                for key in (0..4).filter(|key| !order.contains(key)) {
                    let mut next = order.clone();
                    next.push(key);
                    longer.push(next);
                }
            }
            all = longer;
        }
        all
    }

    #[test]
    fn never_two_exclusive_panels_over_every_open_press_esc_and_close_order() {
        let orders = orders();
        assert_eq!(orders.len(), 24);
        for draw_first in [true, false] {
            for opened in &orders {
                for other in &orders {
                    let mut seat = Seat::new(draw_first);
                    for key in opened {
                        seat.open(*key);
                    }
                    for key in other {
                        seat.press(*key);
                        assert_eq!(seat.focus.top(&0), Some(*key), "a press focuses");
                    }
                    let escaped: Vec<_> = (0..4).map(|_| seat.esc()).collect();
                    let mut back = other.clone();
                    back.reverse();
                    assert_eq!(escaped, back, "Esc falls back in focus order");
                    assert!(seat.modes.is_empty());
                    for key in opened {
                        seat.open(*key);
                    }
                    for key in other {
                        seat.close(*key);
                    }
                }
            }
        }
    }

    #[test]
    fn the_catcher_skips_the_bar_and_holes_every_lip_and_open_panel() {
        use bead_core::Edge;
        let lips = [[0, 500, 4, 80]];
        let popout = [600, 30, 300, 200];
        let (dashboard, control) = ([0, 30, 400, 600], [1500, 30, 420, 700]);
        let holes = |bodies: &[[i32; 4]]| catcher_input((1920, 1080), Edge::Top, 30, &lips, bodies);
        let (bounds, open) = holes(&[popout, dashboard]);
        assert_eq!(bounds, [0, 30, 1920, 1050], "the bar strip stays outside");
        assert_eq!(
            open,
            [lips[0], popout, dashboard],
            "the popout and the group"
        );
        let (_, opened) = holes(&[popout, dashboard, control]);
        assert_eq!(
            opened,
            [lips[0], popout, dashboard, control],
            "a group opened after"
        );
        let (_, closed) = holes(&[control]);
        assert_eq!(
            closed,
            [lips[0], control],
            "the popout and the dashboard closed"
        );
        let at = |edge| catcher_input((1920, 1080), edge, 30, &[], &[]).0;
        assert_eq!(at(Edge::Bottom), [0, 0, 1920, 1050]);
        assert_eq!(at(Edge::Left), [30, 0, 1890, 1080]);
        assert_eq!(at(Edge::Right), [0, 0, 1890, 1080]);
        let tall = catcher_input((100, 20), Edge::Top, 30, &[], &[]).0;
        assert_eq!(
            tall,
            [0, 20, 100, 0],
            "a bar deeper than the output leaves nothing"
        );
    }
}
