// SPDX-License-Identifier: MIT
//! Compositor, presentation, seat, keyboard and IME protocol dispatch.
// Handlers hand events for a detached pearl's surfaces to the same handler with that
// pearl swapped in, so some parameters are used only by that recursive call.
#![allow(clippy::only_used_in_recursion)]
use super::*;

fn closed_panel_ready_to_unmap(
    companion: bool,
    panel_target: bool,
    redraw: bool,
    cpu_animation_active: bool,
    compositor_motion_active: bool,
    already_unmapped: bool,
) -> bool {
    companion
        && !panel_target
        && !redraw
        && !cpu_animation_active
        && !compositor_motion_active
        && !already_unmapped
}

fn companion_frame_active(animation_active: bool, frame_until: Option<f64>, now: f64) -> bool {
    animation_active || frame_until.is_some_and(|until| now <= until)
}

/// B0408: seconds from a frame callback's stamp (`time`: milliseconds on CLOCK_MONOTONIC, as niri
/// sends it) to `now_ns`; 0 when the stamp is ahead or more than 1 s behind (another clock).
fn callback_sent_ago(now_ns: u64, time: u32) -> f64 {
    let late = ((now_ns / 1_000_000) as u32).wrapping_sub(time);
    if late <= 1000 {
        f64::from(late) / 1000.
    } else {
        0.
    }
}

#[cfg(test)]
mod callback_stamp_tests {
    use super::callback_sent_ago;

    #[test]
    fn a_callback_stamp_on_the_monotonic_clock_gives_its_dispatch_delay_and_any_other_none() {
        assert_eq!(callback_sent_ago(5_003_400_000, 5_000), 0.003);
        // Milliseconds wrap at 2^32 (about 49.7 days of uptime).
        assert_eq!(
            callback_sent_ago((1u64 << 32) * 1_000_000 + 2_000_000, u32::MAX - 1),
            0.004
        );
        assert_eq!(
            callback_sent_ago(5_000_000_000, 5_001),
            0.,
            "stamped ahead: another clock"
        );
        assert_eq!(
            callback_sent_ago(9_000_000_000, 5_000),
            0.,
            "4 s behind: another clock"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerCloseAction {
    IgnoreDormantXdg,
    ClosePromotedPearl,
    KeepLayerSession,
}

fn layer_close_action(dormant_xdg: bool, promoted_pearl: bool) -> LayerCloseAction {
    if dormant_xdg {
        LayerCloseAction::IgnoreDormantXdg
    } else if promoted_pearl {
        LayerCloseAction::ClosePromotedPearl
    } else {
        LayerCloseAction::KeepLayerSession
    }
}

fn native_promotion_pearl_close(
    pearl_slot: bool,
    manager: bool,
    controller: bool,
    pending: bool,
) -> bool {
    pearl_slot && manager && (controller || pending)
}

#[cfg(test)]
mod closed_panel_unmap_tests {
    use super::{closed_panel_ready_to_unmap, companion_frame_active};

    #[test]
    fn unmaps_only_after_the_close_frame_finishes() {
        assert!(closed_panel_ready_to_unmap(
            true, false, false, false, false, false
        ));
        assert!(!closed_panel_ready_to_unmap(
            false, false, false, false, false, false
        ));
        assert!(!closed_panel_ready_to_unmap(
            true, true, false, false, false, false
        ));
        assert!(!closed_panel_ready_to_unmap(
            true, false, true, false, false, false
        ));
        assert!(!closed_panel_ready_to_unmap(
            true, false, false, true, false, false
        ));
        assert!(!closed_panel_ready_to_unmap(
            true, false, false, false, false, true
        ));
    }

    #[test]
    fn delayed_cpu_callback_keeps_compositor_owned_close_mapped_until_done() {
        assert!(!closed_panel_ready_to_unmap(
            true, false, false, false, true, false
        ));
        assert!(closed_panel_ready_to_unmap(
            true, false, false, false, false, false
        ));
    }

    /// One reveal as `frame()` and `draw_current` run it, with callbacks every `period` off the
    /// motion's grid: a callback draws when the surface is armed (its last pose was mid-motion)
    /// or frame-active, and a callback that draws nothing ends the stream. `restart` replaces the
    /// reveal as `panel_content_ready` does on a cold open, leaving `frame_until` stale.
    fn slide(armed: bool, period: f64, restart: Option<f64>) -> Option<(f64, f64, u32)> {
        use bead_core::animation::{Animations, Curve};
        let duration = 0.360;
        let mut animations = Animations::default();
        animations.open_to("dashboard", true, 0., duration, Curve::EaseInOut);
        let (mut frame_until, mut redraw, mut last, mut max_gap) = (None, false, None, 0_f64);
        for frame in 0..1000 {
            let now = 0.0003 + frame as f64 * period;
            if restart.is_some_and(|at| now >= at && at > now - period) {
                animations = Animations::default();
                animations.open_to("dashboard", true, now, duration, Curve::EaseInOut);
            }
            if frame > 0
                && !redraw
                && !companion_frame_active(animations.active(now), frame_until, now)
            {
                return None;
            }
            let (_, active) = animations.value("dashboard", now).unwrap();
            redraw = armed && active;
            let slide = animations.committed("dashboard", now, now);
            if let Some(previous) = last.replace(now) {
                max_gap = max_gap.max(now - previous);
            }
            if frame_until.is_none() && animations.value("dashboard", now).is_some_and(|v| v.1) {
                frame_until = Some(now + duration);
            }
            if let Some(slide) = slide {
                return Some((slide.duration_ms, max_gap, slide.frames));
            }
        }
        None
    }

    #[test]
    fn companion_slide_commits_its_terminal_pose_on_the_next_callback() {
        for period in [1. / 120., 1. / 60.] {
            for restart in [None, Some(0.06)] {
                // B0283: with the arm cleared (B0221's order) a callback after the end draws nothing.
                assert_eq!(slide(false, period, restart), None, "{period} {restart:?}");
                let (duration_ms, max_gap, frames) =
                    slide(true, period, restart).expect("terminal pose committed");
                assert!(
                    (360. ..=360. + period * 1000.).contains(&duration_ms),
                    "{period} {restart:?}: {duration_ms} ms"
                );
                assert!(
                    max_gap <= period + 1e-9,
                    "{period} {restart:?}: gap {max_gap}"
                );
                assert!(frames >= (0.360 / period) as u32, "{frames} frames");
            }
        }
    }
}

#[cfg(test)]
mod promoted_layer_close_tests {
    use super::{LayerCloseAction, layer_close_action, native_promotion_pearl_close};

    #[test]
    fn native_promotion_close_releases_only_the_pearl_slot() {
        assert_eq!(
            layer_close_action(false, native_promotion_pearl_close(true, true, true, false)),
            LayerCloseAction::ClosePromotedPearl
        );
        assert_eq!(
            layer_close_action(false, native_promotion_pearl_close(true, true, false, true)),
            LayerCloseAction::ClosePromotedPearl,
            "pending restore intent owns the pearl close"
        );
        assert!(!native_promotion_pearl_close(false, true, true, true));
        assert_eq!(
            layer_close_action(true, false),
            LayerCloseAction::IgnoreDormantXdg
        );
        assert_eq!(
            layer_close_action(false, false),
            LayerCloseAction::KeepLayerSession
        );
    }
}
delegate_noop!(App: ignore ZwpRelativePointerManagerV1);
impl Dispatch<ZwpRelativePointerV1, ()> for App {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event {
            state.gesture_relative_motion(dx, dy);
        }
    }
}
impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        scale: i32,
    ) {
        if let Some(id) = self.slot_of_surface(surface) {
            self.in_slot(id, |app| app.scale_factor_changed(conn, qh, surface, scale));
            return;
        }
        if self.window_surface() == Some(surface)
            && self.window.as_ref().is_some_and(|w| !w.has_fractional())
        {
            self.window_scale(scale.max(1) as u32 * 120);
            return;
        }
        if self.overlay_surface() == Some(surface)
            && self.overlay.as_ref().is_some_and(|o| !o.has_fractional())
        {
            self.overlay_scale(scale.max(1) as u32 * 120);
            return;
        }
        if self.canvas_surface(surface) && !self.canvas_has_fractional(surface) {
            self.canvas_scale(surface, scale.max(1) as u32 * 120);
            return;
        }
        if self
            .edge_surfaces
            .iter()
            .any(|s| s.layer.wl_surface() == surface)
        {
            // Integer scale only matters without wp_fractional_scale.
            return;
        }
        if let Some(i) = self.surfaces.iter().position(|s| s.wl_surface() == surface)
            && self.surfaces[i].fractional.is_none()
        {
            self.surfaces[i].scale120 = scale.max(1) as u32 * 120;
            if self.surfaces[i].companion {
                self.panel.scale =
                    Some((self.surfaces[i].output.clone(), self.surfaces[i].scale120));
            }
            if self.options.primary_factory.is_some() && !self.surfaces[i].companion {
                let id = self.surfaces[i].output_name.clone();
                if let Some(session) = self.output_sessions.get(&id) {
                    let deferred = session
                        .source
                        .as_ref()
                        .is_some_and(|s| s.deferred_updates());
                    self.ui(UiEvent::Output(
                        session.epoch,
                        id,
                        Box::new(UiEvent::Relayout),
                    ));
                    if deferred {
                        return;
                    }
                }
            }
            self.draw(i, qh);
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        time: u32,
    ) {
        if let Some(id) = self.slot_of_surface(surface) {
            self.in_slot(id, |app| app.frame(conn, qh, surface, time));
            return;
        }
        let scroll_target = self.scroll_surface_target(surface);
        if let Some(target) = &scroll_target {
            self.scroll_frame(target, Instant::now());
        }
        if let Some(i) = self.surfaces.iter().position(|s| s.wl_surface() == surface) {
            let now_seconds = self.started.elapsed().as_secs_f64();
            let animation_active = if self.surfaces[i].companion {
                companion_frame_active(
                    self.panel.animations.active(now_seconds),
                    self.panel.frame_until,
                    now_seconds,
                ) || self.panel.dock_transition.is_some()
            } else if self.options.primary_factory.is_some() {
                self.output_sessions
                    .get(&self.surfaces[i].output_name)
                    .is_some_and(|session| session.animations.active(now_seconds))
            } else {
                self.animations.active(now_seconds)
            };
            #[cfg(feature = "native-gl")]
            if self.surfaces[i].companion && !animation_active {
                self.prime_after_slide();
            }
            let s = &mut self.surfaces[i];
            if bead_core::profile::frame_trace() {
                println!(
                    "UI_CALLBACK monotonic_ns={} companion={}",
                    bead_core::profile::monotonic_ns(),
                    s.companion
                );
            }
            let now = Instant::now();
            if self.started.elapsed().as_secs_f64() > 2.
                && let Some(last) = s.last_callback
            {
                s.callbacks_ms
                    .push(now.duration_since(last).as_secs_f64() * 1000.);
            }
            s.last_callback = Some(now);
            s.callback_sent_ago = callback_sent_ago(bead_core::profile::monotonic_ns(), time);
            if !s.ready {
                s.ready = true;
                println!(
                    "READY output={} elapsed_ms={:.3}",
                    s.output.id().protocol_id(),
                    self.started.elapsed().as_secs_f64() * 1000.
                );
            }
            if closed_panel_ready_to_unmap(
                s.companion,
                self.panel.target,
                s.redraw,
                animation_active,
                s.layer_motion_active,
                s.panel_unmapped,
            ) {
                self.unmap_closed_panel(i);
                return;
            }
            if self
                .options
                .seconds
                .is_some_and(|secs| self.started.elapsed().as_secs_f64() >= secs)
            {
                self.signal.stop();
            } else if self.prewarm_native_pearl_on_idle_frame(i, animation_active) {
                let dirty: Vec<_> = self
                    .surfaces
                    .iter_mut()
                    .enumerate()
                    .filter_map(|(index, surface)| {
                        (surface.companion && !surface.callbacks.pending).then(|| {
                            surface.redraw = true;
                            index
                        })
                    })
                    .collect();
                for index in dirty {
                    self.draw(index, qh);
                }
            } else if self.options.animate
                || self.options.debug_continuous
                || self.surfaces[i].redraw
                || (self.surfaces[i].companion
                    && self.panel.lazy_gl
                    && self.panel.policy.needs_warmup())
                || animation_active
            {
                self.draw(i, qh);
            }
            self.pointer_visual_commit(i);
        }
        if let Some(target) = &scroll_target {
            self.request_scroll_frame(target);
        }
        self.schedule_source_frames();
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}
impl Dispatch<WpFractionalScaleV1, wl_surface::WlSurface> for App {
    fn event(
        state: &mut Self,
        proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &wl_surface::WlSurface,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(id) = state.slot_of_surface(surface) {
            state.in_slot(id, |app| Self::event(app, proxy, event, surface, conn, qh));
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && state.window_surface() == Some(surface)
        {
            state.window_scale(scale);
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && state.overlay_surface() == Some(surface)
        {
            state.overlay_scale(scale);
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && state.canvas_surface(surface)
        {
            state.canvas_scale(surface, scale);
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && state.edge_scale(surface, scale)
        {
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(i) = state.surfaces.iter().position(|surface_state| {
                surface_state
                    .prepared_native
                    .as_ref()
                    .is_some_and(|prepared| {
                        prepared
                            .window
                            .as_ref()
                            .is_some_and(|window| window.wl_surface() == surface)
                    })
            })
        {
            state.prepared_native_scale_changed(i, scale);
            return;
        }
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(i) = state
                .surfaces
                .iter()
                .position(|s| s.wl_surface() == surface)
        {
            let changed = state.surfaces[i].scale120 != scale;
            state.surfaces[i].scale120 = scale;
            if state.surfaces[i].companion {
                state.panel.scale = Some((state.surfaces[i].output.clone(), scale));
            }
            let relayout = if state.surfaces[i].companion {
                state.panel.runtime.as_ref().map(|source| {
                    (
                        UiEvent::Panel(state.panel.epoch, Box::new(UiEvent::Relayout)),
                        source.deferred_updates(),
                    )
                })
            } else if state.options.primary_factory.is_some() {
                let id = state.surfaces[i].output_name.clone();
                state.output_sessions.get(&id).and_then(|session| {
                    session.source.as_ref().map(|source| {
                        (
                            UiEvent::Output(session.epoch, id, Box::new(UiEvent::Relayout)),
                            source.deferred_updates(),
                        )
                    })
                })
            } else {
                state
                    .runtime
                    .as_ref()
                    .map(|source| (UiEvent::Relayout, source.deferred_updates()))
            };
            if let Some((event, deferred)) = relayout {
                state.surfaces[i].scale_relayout_pending |= changed && deferred;
                state.ui(event);
                if deferred {
                    return;
                }
            }
            state.draw(i, qh);
        }
    }
}
impl Dispatch<WpPresentation, ()> for App {
    fn event(
        _: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            println!("PRESENTATION clock_id={clk_id}");
        }
    }
}
fn layout_input_point(visual_point: (f32, f32), content_offset: (f32, f32)) -> (f32, f32) {
    (
        visual_point.0 - content_offset.0,
        visual_point.1 - content_offset.1,
    )
}
/// B0579: the output under the pointer, copied only when the pointer moves to another output.
fn keep_output_name(active: &mut Option<String>, name: &str) {
    if active.as_deref() != Some(name) {
        *active = Some(name.to_owned());
    }
}
/// B0586: the topmost panel-preparing region at `(x, y)` (a child action wins over its clickable
/// parent, as in UI hit testing), borrowed when the source lends its regions (a worker's mirror).
pub(crate) fn prepare_region_at(
    source: &dyn SceneSource,
    (x, y): (f64, f64),
) -> Option<std::borrow::Cow<'_, InputRegion>> {
    use std::borrow::Cow;
    let hit = |r: &&InputRegion| {
        r.prepare_panel
            && x >= f64::from(r.rect.x)
            && y >= f64::from(r.rect.y)
            && x < f64::from(r.rect.x + r.rect.w)
            && y < f64::from(r.rect.y + r.rect.h)
            && r.clip.is_none_or(|c| {
                x >= f64::from(c.x)
                    && y >= f64::from(c.y)
                    && x < f64::from(c.x + c.w)
                    && y < f64::from(c.y + c.h)
            })
    };
    let Some(regions) = source.input_regions_ref() else {
        let regions = source.input_regions();
        return regions.into_iter().rev().find(|r| hit(&r)).map(Cow::Owned);
    };
    regions.iter().rev().find(hit).map(Cow::Borrowed)
}

impl App {
    fn record_first_frame(&mut self, surface: &wl_surface::WlSurface, revision: u64, epoch: u64) {
        let Some(index) = self.surfaces.iter().position(|s| s.wl_surface() == surface) else {
            return;
        };
        let companion = self.surfaces[index].companion;
        if (companion && epoch != self.panel.epoch)
            || self.surfaces[index].recovered_generation == Some((epoch, revision))
        {
            return;
        }
        if !companion && self.options.primary_factory.is_some() {
            let output = self.surfaces[index].output_name.clone();
            let source = if self.active_output.as_deref() == Some(output.as_str()) {
                self.runtime.as_mut()
            } else {
                self.output_sessions
                    .get_mut(&output)
                    .and_then(|session| session.source.as_mut())
            };
            if let Some(source) = source {
                source.presented(revision);
                self.surfaces[index].recovered_generation = Some((epoch, revision));
            }
            return;
        }
        let source = if companion {
            &mut self.panel.runtime
        } else {
            &mut self.runtime
        };
        if let Some(source) = source {
            source.presented(revision);
            self.surfaces[index].recovered_generation = Some((epoch, revision));
        }
    }
}

/// B0346: one panel open request, timed to the first presented frame with real content.
pub(super) struct PanelOpen {
    pub(super) epoch: u64,
    pub(super) requested: Instant,
    pub(super) cold: bool,
    pub(super) name: String,
    /// A fresh worker scene has been committed since the request; the fallback and a retained
    /// snapshot are committed before it.
    pub(super) content: bool,
    /// B0415: ms from the request to that first fresh scene (0 until then).
    pub(super) resume_ms: f64,
    pub(super) first_frame_seen: bool,
    /// B0611: a frame with that fresh content has been committed (`commit_content`).
    pub(super) content_committed: bool,
}
impl PanelOpen {
    /// Ends the open when a presented frame of its epoch was committed with fresh content.
    fn take_first_content(open: &mut Option<Self>, epoch: u64, content: bool) -> Option<Self> {
        let fresh = open.as_ref().is_some_and(|o| o.epoch == epoch && content);
        if fresh { open.take() } else { None }
    }
    /// B0611: a companion frame was committed; true once per open, for its first with content.
    pub(super) fn commit_content(open: &mut Option<Self>) -> bool {
        open.as_mut()
            .is_some_and(|o| o.content && !std::mem::replace(&mut o.content_committed, true))
    }
}
#[cfg(test)]
mod panel_open_latency_tests {
    use super::*;
    fn open(epoch: u64) -> Option<PanelOpen> {
        Some(PanelOpen {
            epoch,
            requested: Instant::now(),
            cold: true,
            name: "p".into(),
            content: false,
            resume_ms: 0.,
            first_frame_seen: false,
            content_committed: false,
        })
    }
    #[test]
    fn only_a_content_frame_of_the_same_epoch_ends_the_open_once() {
        let mut o = open(7);
        // The fallback and the retained snapshot are committed before content.
        assert!(PanelOpen::take_first_content(&mut o, 7, false).is_none());
        // A content frame of another epoch is not this open's.
        assert!(PanelOpen::take_first_content(&mut o, 8, true).is_none());
        assert!(o.is_some());
        assert!(PanelOpen::take_first_content(&mut o, 7, true).is_some());
        assert!(PanelOpen::take_first_content(&mut o, 7, true).is_none());
    }
}
impl Dispatch<WpPresentationFeedback, PresentationData> for App {
    fn event(
        state: &mut Self,
        proxy: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        data: &PresentationData,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(surface) = state
            .wallpaper_surfaces
            .iter()
            .find(|surface| surface.layer.wl_surface() == &data.surface)
        {
            if let wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } = event
            {
                let ns = ((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo)) * 1_000_000_000
                    + u64::from(tv_nsec);
                if let Some(provider) = &state.options.wallpaper {
                    provider.presented(&surface.name, data.update);
                }
                println!(
                    "WALLPAPER_PRESENTED output={} revision={} monotonic_ns={ns} refresh_ns={refresh}",
                    surface.name, data.update
                );
            }
            return;
        }
        if state.window_presentation(data, &event) || state.overlay_presentation(data, &event) {
            return;
        }
        if state.canvas_presentation(data, &event) {
            return;
        }
        if let Some(id) = state.slot_of_surface(&data.surface) {
            state.in_slot(id, |app| Self::event(app, proxy, event, data, conn, qh));
            return;
        }
        if matches!(&event, wp_presentation_feedback::Event::Presented { .. })
            && state
                .surfaces
                .iter()
                .any(|surface| surface.companion && surface.wl_surface() == &data.surface)
            && let Some(open) = &mut state.panel.open
            && open.epoch == data.visibility
        {
            if !open.first_frame_seen && std::env::var_os("BEAD_ACCEPTANCE_PANEL_LATENCY").is_some()
            {
                eprintln!(
                    "PANEL_FIRST_FRAME_LATENCY name={} cold={} ms_to_first_frame={:.3}",
                    open.name,
                    open.cold,
                    open.requested.elapsed().as_secs_f64() * 1000.
                );
            }
            open.first_frame_seen = true;
            if let Some(open) =
                PanelOpen::take_first_content(&mut state.panel.open, data.visibility, data.content)
            {
                bead_core::profile::eline(format_args!(
                    "PANEL_OPEN_LATENCY name={} cold={} ms_to_first_content_frame={:.3} resume_ms={:.3} monotonic_ns={}",
                    open.name,
                    open.cold,
                    open.requested.elapsed().as_secs_f64() * 1000.,
                    open.resume_ms,
                    super::monotonic_ns()
                ));
            }
        }
        let mut frame_interval_update = None;
        if let Some(s) = state
            .surfaces
            .iter_mut()
            .find(|s| s.wl_surface() == &data.surface)
        {
            match event {
                wp_presentation_feedback::Event::Presented {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    refresh,
                    flags,
                    ..
                } => {
                    if refresh > 0 && s.refresh_ns != refresh {
                        frame_interval_update = Some((
                            s.output.clone(),
                            s.output_name.clone(),
                            s.companion,
                            refresh,
                        ));
                    }
                    let ns = ((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo)) * 1_000_000_000
                        + u64::from(tv_nsec);
                    crate::scroll::note_refresh(refresh);
                    if state.started.elapsed().as_secs_f64() > 2.
                        && let Some(last) = s.last_presented
                        && ns > last
                    {
                        s.presented_ms.push((ns - last) as f64 / 1_000_000.);
                    }
                    if state.options.trace_state && s.companion {
                        bead_core::vprintln!("PANEL_PRESENTED monotonic_ns={ns}");
                    }
                    if state.options.debug_luau_stall_ms.is_some() {
                        bead_core::vprintln!(
                            "DEBUG_PRESENTED monotonic_ns={ns} companion={}",
                            s.companion
                        );
                    }
                    if s.presented_generation != Some(data.update)
                        && (!s.companion || data.visibility == state.panel.close_epoch)
                    {
                        bead_core::vprintln!(
                            "UI_PRESENTED generation={} monotonic_ns={} refresh_ns={} companion={} update={} cpu_ns={}",
                            data.generation,
                            ns,
                            refresh,
                            s.companion,
                            data.update,
                            if bead_core::profile::enabled() {
                                bead_core::profile::process_cpu_ns()
                            } else {
                                0
                            }
                        );
                        s.presented_generation = Some(data.update);
                    }
                    s.last_presented = Some(ns);
                    s.refresh_ns = refresh;
                    s.presentation_kind = flags.into();
                }
                wp_presentation_feedback::Event::Discarded => {
                    s.discarded += 1;
                    bead_core::vprintln!(
                        "UI_DISCARDED generation={} monotonic_ns={} companion={} update={}",
                        data.generation,
                        monotonic_ns(),
                        s.companion,
                        data.update
                    );
                }
                _ => {}
            }
        }
        if let Some((output, name, companion, refresh_ns)) = frame_interval_update {
            state.output_presented(&output, &name, companion, refresh_ns);
        }
        if matches!(event, wp_presentation_feedback::Event::Presented { .. }) {
            state.record_first_frame(&data.surface, data.generation, data.source_epoch);
        }
    }
}
delegate_noop!(App: ignore WpFractionalScaleManagerV1);
delegate_noop!(App: ignore WpViewporter);
delegate_noop!(App: ignore WpViewport);
impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.add_output(qh, output.clone());
        self.output_mode_changed(&output);
        self.restore_pearls();
        self.sync_edges();
        self.app_open_pending();
    }
    fn update_output(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.add_output(qh, output.clone());
        self.output_mode_changed(&output);
        self.restore_pearls();
        self.sync_edges();
        self.app_open_pending();
        self.canvas_output_updated(&output);
        if self.options.primary_factory.is_some() {
            let id = self.output_id(&output);
            let viewport = if self.options.primary_surface_viewport {
                self.surfaces
                    .iter()
                    .find(|s| s.output == output && !s.companion && s.configured)
                    .map(|s| (s.width as i32, s.height as i32))
            } else {
                self.output.info(&output).and_then(|info| info.logical_size)
            };
            if let Some(session) = self.output_sessions.get_mut(&id)
                && let Some(source) = &mut session.source
                && let Some((width, height)) = viewport
                && width > 0
                && height > 0
                && source.viewport(width as u32, height as u32)
            {
                let epoch = session.epoch;
                self.ui(UiEvent::Output(epoch, id, Box::new(UiEvent::Relayout)));
            }
        }
    }
    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        let output_id = self
            .surfaces
            .iter()
            .find(|surface| surface.output == output)
            .map(|surface| surface.output_name.clone())
            .unwrap_or_else(|| self.output_id(&output));
        if let Some(mut session) = self.output_sessions.remove(&output_id) {
            self.cancel_scroll(&scroll::Target::Primary(Some((
                session.epoch,
                output_id.clone(),
            ))));
            session.epoch = session.epoch.wrapping_add(1);
            session.source = None;
            if self.active_output.as_deref() == Some(output_id.as_str()) {
                self.active_output = None;
                self.active_output_epoch = None;
            }
            println!(
                "UI_SESSION_REMOVED output={output_id} epoch={}",
                session.epoch
            );
        }
        let finish_palette = if let Some(waiting) = &mut self.wallpaper_palette_outputs {
            waiting.expected.remove(&output_id);
            waiting.ready()
        } else {
            false
        };
        if finish_palette && let Some(waiting) = self.wallpaper_palette_outputs.take() {
            self.finish_wallpaper_palette_group(waiting);
        }
        if self.panel.output.as_ref() == Some(&output) {
            self.release_panel();
        }
        self.drop_slots_on(&output);
        if self.overlay_on(&output) {
            self.release_overlay();
        }
        self.canvas_output_removed(&output);
        self.surfaces.retain(|s| s.output != output);
        self.edge_output_removed(&output);
        let removed: Vec<String> = self
            .wallpaper_surfaces
            .iter()
            .filter(|s| s.output == output)
            .map(|s| s.name.clone())
            .collect();
        // B0403: the upload thread is done with their pools before they go.
        #[cfg(feature = "native-gl")]
        self.flush_shm_jobs();
        #[cfg(feature = "native-gl")]
        for run in self
            .wallpaper_surfaces
            .iter_mut()
            .filter(|s| s.output == output)
            .filter_map(|s| s.fade.take())
            .collect::<Vec<_>>()
        {
            self.drop_fade_run(run);
        }
        self.wallpaper_surfaces.retain(|s| s.output != output);
        #[cfg(feature = "native-gl")]
        self.release_wallpaper_gl();
        if let Some(provider) = &self.options.wallpaper {
            for name in &removed {
                provider.output_removed(name);
            }
        }
        for name in &removed {
            self.wallpaper_jobs.remove(name);
            self.wallpaper_dirty.remove(name);
        }
        let discarded: Vec<_> = self
            .wallpaper_pending_frames
            .iter()
            .filter(|frame| removed.contains(&frame.output))
            .map(|frame| (frame.output.clone(), frame.revision))
            .collect();
        self.wallpaper_pending_frames
            .retain(|frame| !removed.contains(&frame.output));
        if let Some(provider) = &self.options.wallpaper {
            for (name, revision) in discarded {
                provider.discarded(&name, revision);
            }
        }
        for name in &removed {
            println!("WALLPAPER_SURFACE_RELEASED output={name}");
        }
        println!("OUTPUT_REMOVED remaining={}", self.surfaces.len());
    }
}
impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
impl LayerShellHandler for App {
    fn closed(&mut self, conn: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface) {
        // The dormant layer role is retained while the visible xdg pearl is open.
        let dormant_xdg = self
            .surfaces
            .iter()
            .any(|s| s.layer == *layer && s.native.is_some());
        if let Some(id) = self.slot_of_layer(layer) {
            let promoted_pearl = self
                .in_slot(id, |app| {
                    native_promotion_pearl_close(
                        app.panel
                            .pearl
                            .is_some_and(|info| info.kind == pearls::Kind::Pearl),
                        app.compositor_promotion_enabled(),
                        app.surfaces.iter().any(|surface| {
                            surface.layer == *layer && surface.layer_promotion.is_some()
                        }),
                        app.panel.promotion_pending,
                    )
                })
                .unwrap_or(false);
            match layer_close_action(dormant_xdg, promoted_pearl) {
                LayerCloseAction::IgnoreDormantXdg => return,
                LayerCloseAction::ClosePromotedPearl => {
                    if let Err(error) = self.close_pearl(id) {
                        eprintln!("PEARL_CLOSE_ERROR {error}");
                    }
                    return;
                }
                LayerCloseAction::KeepLayerSession => {}
            }
            self.in_slot(id, |app| app.closed(conn, qh, layer));
            return;
        }
        if dormant_xdg {
            return;
        }
        if self.edge_closed(layer) {
            return;
        }
        if self.overlay_layer_is(layer) {
            self.release_overlay();
            return;
        }
        if self.canvas_layer_is(layer) {
            self.canvas_release_layer(layer);
            return;
        }
        let removed: Vec<String> = self
            .wallpaper_surfaces
            .iter()
            .filter(|surface| surface.layer == *layer)
            .map(|surface| surface.name.clone())
            .collect();
        self.wallpaper_surfaces
            .retain(|surface| surface.layer != *layer);
        if let Some(provider) = &self.options.wallpaper {
            for name in &removed {
                provider.output_removed(name);
            }
        }
        for name in &removed {
            self.wallpaper_jobs.remove(name);
            self.wallpaper_dirty.remove(name);
        }
        let discarded: Vec<_> = self
            .wallpaper_pending_frames
            .iter()
            .filter(|frame| removed.contains(&frame.output))
            .map(|frame| (frame.output.clone(), frame.revision))
            .collect();
        self.wallpaper_pending_frames
            .retain(|frame| !removed.contains(&frame.output));
        if let Some(provider) = &self.options.wallpaper {
            for (name, revision) in discarded {
                provider.discarded(&name, revision);
            }
        }
        self.surfaces.retain(|s| s.layer != *layer);
    }
    fn configure(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        config: LayerSurfaceConfigure,
        serial: u32,
    ) {
        if let Some(id) = self.slot_of_layer(layer) {
            self.in_slot(id, |app| app.configure(conn, qh, layer, config, serial));
            return;
        }
        if self.edge_configure(layer, config.new_size) {
            return;
        }
        if self.overlay_layer_is(layer) {
            self.overlay_configure(config.new_size);
            return;
        }
        if self.canvas_layer_is(layer) {
            self.canvas_configure(layer, config.new_size);
            return;
        }
        if let Some(surface) = self
            .wallpaper_surfaces
            .iter_mut()
            .find(|surface| surface.layer == *layer)
        {
            if let Some(viewport) = &surface.viewport {
                let destination = (
                    config.new_size.0.max(1) as i32,
                    config.new_size.1.max(1) as i32,
                );
                if surface.viewport_destination != Some(destination) {
                    viewport.set_destination(destination.0, destination.1);
                    surface.viewport_destination = Some(destination);
                }
            }
            return;
        }
        if self.catcher_configure(layer, config.new_size) {
            return;
        }
        if let Some(i) = self.surfaces.iter().position(|s| s.layer == *layer) {
            // Native pearl content is configured by its fresh xdg toplevel role.
            // This retained layer role is blank and exists for a later dock.
            if self.surfaces[i].native.is_some() {
                return;
            }
            let s = &mut self.surfaces[i];
            s.layer.configured();
            if !s.layer.can_attach() {
                // This configure answers a commit from before the last unmap.
                return;
            }
            if (s.width, s.height) != config.new_size || !s.configured {
                // A compositor may park the old-size callback until a buffer
                // satisfying this configure arrives. Do not wait on that epoch.
                s.callbacks.invalidate();
                s.redraw = true;
            }
            s.width = config.new_size.0;
            s.height = config.new_size.1;
            s.configured = true;
            if s.companion && bead_core::profile::frame_trace() {
                // Pairs with the next companion UI_FRAME: the first-frame latency after configure.
                println!("PANEL_CONFIGURE monotonic_ns={}", super::monotonic_ns());
            }
            if let Some(bridge) = &mut self.accessibility {
                let bounds = accesskit::Rect {
                    x0: 0.,
                    y0: 0.,
                    x1: f64::from(s.width),
                    y1: f64::from(s.height),
                };
                bridge.adapter.set_root_window_bounds(bounds, bounds);
            }

            if self.surfaces[i].companion && self.panel.runtime.is_some() {
                let surface = &self.surfaces[i];
                let viewport = policy::panel_viewport_from_output(
                    self.output
                        .info(&surface.output)
                        .and_then(|info| info.logical_size),
                    (surface.width, surface.height),
                );
                let viewport_changed = self
                    .panel
                    .runtime
                    .as_mut()
                    .is_some_and(|source| source.viewport(viewport.0, viewport.1));
                if viewport_changed {
                    self.panel_ui(UiEvent::Relayout);
                } else {
                    // Configure can still change the layer allocation while the
                    // layout viewport stays fixed. Redraw the current scene, but
                    // don't enqueue a duplicate worker transaction for no layout
                    // change.
                    self.draw(i, qh);
                }
                return;
            }
            if self.options.primary_factory.is_some() && !self.surfaces[i].companion {
                let id = self.surfaces[i].output_name.clone();
                let viewport = if self.options.primary_surface_viewport {
                    Some((
                        self.surfaces[i].width as i32,
                        self.surfaces[i].height as i32,
                    ))
                } else {
                    self.output
                        .info(&self.surfaces[i].output)
                        .and_then(|info| info.logical_size)
                }
                .filter(|(w, h)| *w > 0 && *h > 0);
                if let Some(session) = self.output_sessions.get_mut(&id) {
                    let initial_load = !session.initialized;
                    if let (Some(source), Some((w, h))) = (&mut session.source, viewport) {
                        source.viewport(w as u32, h as u32);
                    }
                    let event = if session.initialized {
                        UiEvent::Relayout
                    } else {
                        UiEvent::Reload
                    };
                    let epoch = session.epoch;
                    let apply_palette = initial_load && self.wallpaper_palette_outputs.is_none();
                    self.ui(UiEvent::Output(epoch, id, Box::new(event)));
                    if apply_palette && let Some(palette) = self.wallpaper_palette.clone() {
                        self.ui(UiEvent::Output(
                            epoch,
                            self.surfaces[i].output_name.clone(),
                            Box::new(UiEvent::WallpaperPalette(palette)),
                        ));
                    }
                }
                return;
            }
            // One shared view fits the smallest output; anonymous layout boxes never own state.
            let viewport = self
                .surfaces
                .iter()
                .filter_map(|surface| {
                    self.output
                        .info(&surface.output)
                        .and_then(|info| info.logical_size)
                })
                .fold(None, |old: Option<(i32, i32)>, size| {
                    Some(old.map_or(size, |old| (old.0.min(size.0), old.1.min(size.1))))
                });
            let viewport_changed =
                if let (Some(runtime), Some((w, h))) = (&mut self.runtime, viewport) {
                    runtime.viewport(w.max(1) as u32, h.max(1) as u32)
                } else {
                    false
                };
            if self.runtime.is_some() && !self.ui_initialized {
                self.ui_initialized = true;
                self.ui(UiEvent::Reload);
            } else if viewport_changed {
                self.ui(UiEvent::Relayout);
            } else {
                self.draw(i, qh);
            }
        }
    }
}
delegate_registry!(App);
impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}
smithay_client_toolkit::delegate_dispatch2!(App);
impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.options.interactive {
            self.clipboard.seat(&seat, qh);
        }
    }
    fn new_capability(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if !self.options.interactive {
            return;
        }
        self.clipboard.seat(&seat, qh);
        match capability {
            Capability::Keyboard if self.keyboard.is_none() => {
                self.clipboard.seat(&seat, qh);
                if self.text_input.is_none()
                    && let Some(manager) = &self.text_input_manager
                {
                    self.text_input = Some(manager.get_text_input(&seat, qh, ()));
                    println!("IME_PROTOCOL text_input_v3=true");
                }

                // Older compositors send repeat_info, not repeated key events.
                // SCTK owns the timer, keymap repeatability and release/focus cancellation.
                let repeat_conn = conn.clone();
                let repeat_qh = qh.clone();
                match self.seat.get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(move |app, keyboard, event| {
                        app.repeat_key(
                            &repeat_conn,
                            &repeat_qh,
                            keyboard,
                            app.last_input_serial,
                            event,
                        );
                    }),
                ) {
                    Ok(k) => self.keyboard = Some(k),
                    Err(e) => self.fail(e),
                }
            }
            Capability::Pointer if self.pointer.is_none() => {
                // This callback already validated the live seat capability.
                let p = seat.get_pointer(
                    qh,
                    ReadyPointer {
                        inner: smithay_client_toolkit::seat::pointer::PointerData::new(
                            seat.clone(),
                            (),
                        ),
                        batch: Default::default(),
                    },
                );
                if let Some(manager) = &self.relative_manager {
                    self.relative_pointer = Some(manager.get_relative_pointer(&p, qh, ()));
                }
                if let Some(manager) = &self.cursor_manager {
                    self.cursor_device = Some(manager.get_pointer(&p, qh, ()));
                    self.cursor_sent = None;
                }
                self.pointer = Some(p);
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Keyboard => {
                if let Some(k) = self.keyboard.take() {
                    k.release();
                    self.keyboard_surface = None;
                }
            }
            Capability::Pointer => {
                if let Some(relative) = self.relative_pointer.take() {
                    relative.destroy();
                }
                self.gesture_release();
                self.cursor_sent = None;
                if let Some(p) = self.pointer.take() {
                    p.release();
                }
            }
            _ => {}
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}
/// SCTK still assembles logical button/axis frames. An established drag can
/// consume its motion prefix on fd dispatch without waiting for wl_pointer.frame.
struct ReadyPointer {
    inner: smithay_client_toolkit::seat::pointer::PointerData<()>,
    batch: std::sync::Mutex<ReadyPointerBatch>,
}
#[derive(Default)]
struct ReadyPointerBatch {
    surface: Option<wl_surface::WlSurface>,
    blocked: bool,
    fast_motions: usize,
}
impl ReadyPointerBatch {
    fn motion(&mut self, eligible: bool) -> bool {
        if !self.blocked && eligible {
            self.fast_motions = self.fast_motions.saturating_add(1);
            true
        } else {
            self.blocked = true;
            false
        }
    }
}
impl smithay_client_toolkit::dispatch2::Dispatch2<wl_pointer::WlPointer, App> for ReadyPointer {
    fn event(
        &self,
        app: &mut App,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        conn: &Connection,
        qh: &QueueHandle<App>,
    ) {
        match &event {
            wl_pointer::Event::Motion {
                time,
                surface_x,
                surface_y,
            } => {
                bead_core::profile::position("pointer_wire", *surface_x as f32, *surface_y as f32);
                bead_core::profile::mark("pointer_wire");
                let surface = {
                    let batch = self.batch.lock().unwrap();
                    (!batch.blocked).then(|| batch.surface.clone()).flatten()
                };
                let fast = surface.is_some_and(|surface| {
                    app.ready_drag_motion(&PointerEvent {
                        surface,
                        position: (*surface_x, *surface_y),
                        kind: PointerEventKind::Motion { time: *time },
                    })
                });
                self.batch.lock().unwrap().motion(fast);
            }
            wl_pointer::Event::Frame => {}
            other => {
                if matches!(other, wl_pointer::Event::Leave { .. }) {
                    app.cursor_sent = None;
                }
                let mut batch = self.batch.lock().unwrap();
                batch.blocked = true;
                match other {
                    wl_pointer::Event::Enter { surface, .. } => {
                        batch.surface = Some(surface.clone())
                    }
                    wl_pointer::Event::Leave { .. } => batch.surface = None,
                    _ => {}
                }
            }
        }
        let frame = matches!(event, wl_pointer::Event::Frame);
        self.inner.event(app, pointer, event, conn, qh);
        if frame {
            self.batch.lock().unwrap().blocked = false;
        }
    }
}
#[cfg(test)]
mod ready_pointer_tests {
    use super::*;
    #[test]
    fn fast_motion_is_a_prefix_and_buttons_or_axes_are_barriers() {
        let mut batch = ReadyPointerBatch::default();
        assert!(batch.motion(true));
        assert!(batch.motion(true));
        batch.blocked = true;
        assert!(!batch.motion(true));
        assert_eq!(batch.fast_motions, 2);
        batch.blocked = false;
        batch.fast_motions = 0;
        assert!(batch.motion(true));
    }
    #[test]
    fn an_unaccelerated_motion_keeps_the_remaining_frame_in_order() {
        let mut batch = ReadyPointerBatch::default();
        assert!(!batch.motion(false));
        assert!(!batch.motion(true));
        assert_eq!(batch.fast_motions, 0);
    }
}

// axis_source applies to the entire wl_pointer.frame. SCTK merges adjacent axis
// events only, so a motion/button between source and delta can split them.
fn frame_axis_source<'a>(
    mut kinds: impl Iterator<Item = &'a PointerEventKind>,
) -> Option<wl_pointer::AxisSource> {
    kinds.find_map(|kind| match kind {
        PointerEventKind::Axis { source, .. } => *source,
        _ => None,
    })
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let mut early = pointer.data::<ReadyPointer>().map_or(0, |data| {
            std::mem::take(&mut data.batch.lock().unwrap().fast_motions)
        });
        let source = frame_axis_source(events.iter().map(|event| &event.kind));
        for (index, event) in events.iter().enumerate() {
            let mut sourced;
            let event = if source.is_some()
                && matches!(event.kind, PointerEventKind::Axis { source: None, .. })
            {
                sourced = event.clone();
                if let PointerEventKind::Axis { source: own, .. } = &mut sourced.kind {
                    *own = source;
                }
                &sourced
            } else {
                event
            };
            if early > 0 && matches!(event.kind, PointerEventKind::Motion { .. }) {
                early -= 1;
                continue;
            }
            // Only consecutive same-surface motions are replaceable. Buttons,
            // crossing a surface and scroll/enter/leave events remain barriers.
            if matches!(event.kind, PointerEventKind::Motion { .. })
                && events.get(index + 1).is_some_and(|next| {
                    next.surface == event.surface
                        && matches!(next.kind, PointerEventKind::Motion { .. })
                })
            {
                continue;
            }
            // B0048: a held Super+drag belongs to the gesture, wherever the panel is now.
            let owned = self.gesture_owns(&event.surface);
            self.end_gesture_if(matches!(
                event.kind,
                PointerEventKind::Release { button: 0x110, .. }
            ));
            if owned {
                continue;
            }
            let button_serial = match &event.kind {
                PointerEventKind::Press { serial, .. } => *serial,
                _ => 0,
            };
            if matches!(event.kind, PointerEventKind::Press { button: 0x110, .. })
                && self.gesture_press(&event.surface, event.position, button_serial)
            {
                self.pointer_pressed = false;
                continue;
            }
            if matches!(event.kind, PointerEventKind::Press { .. }) {
                self.panel_pressed(&event.surface);
            }
            if let Some(id) = self.slot_of_surface(&event.surface) {
                self.in_slot(id, |app| app.pointer_event(event));
            } else {
                self.pointer_event(event);
            }
        }
    }
}
impl App {
    fn ready_drag_motion(&mut self, event: &PointerEvent) -> bool {
        if let Some(id) = self.slot_of_surface(&event.surface) {
            return self
                .in_slot(id, |app| app.ready_drag_motion(event))
                .unwrap_or(false);
        }
        if !self.pointer_pressed
            || self.gesture_owns(&event.surface)
            || !self.surfaces.iter().any(|surface| {
                surface.wl_surface() == &event.surface
                    && surface
                        .pointer_visual
                        .as_ref()
                        .is_some_and(|v| v.accepts_motion())
            })
        {
            return false;
        }
        self.pointer_event(event);
        true
    }
    fn pointer_event(&mut self, event: &PointerEvent) {
        if matches!(event.kind, PointerEventKind::Press { .. })
            && let Some(target) = self.scroll_surface_target(&event.surface)
        {
            self.settle_scroll(&target);
            self.scrolls.interrupt(&target);
        }
        bead_core::profile::position(
            "pointer_received",
            event.position.0 as f32,
            event.position.1 as f32,
        );
        bead_core::profile::mark("pointer_received");
        if self.window_surface() == Some(&event.surface) {
            self.window_pointer(event);
            return;
        }
        if self.overlay_surface() == Some(&event.surface) {
            self.overlay_pointer(event);
            return;
        }
        if self.canvas_surface(&event.surface) {
            self.canvas_pointer(event);
            return;
        }
        if let Some(output) = self.catcher_output(&event.surface) {
            if matches!(event.kind, PointerEventKind::Enter { .. }) {
                self.view_event(true, UiEvent::PointerRegion(false));
            }
            if matches!(event.kind, PointerEventKind::Press { button: 0x110, .. }) {
                if self.options.trace_state {
                    println!("DISMISS_INPUT press=true");
                }
                self.desk.pressed = Some(output.clone());
                self.catcher_pressed(&output, event.position);
            } else if matches!(
                event.kind,
                PointerEventKind::Release { button: 0x110, .. } | PointerEventKind::Leave { .. }
            ) && self.desk.pressed.take().is_some()
            {
                // B0531: the press's release came to its catcher: the catchers may change now.
                self.desk.stale = true;
            }
            return;
        }
        if self.edge_pointer(event) {
            return;
        }
        let Some(bar) = self
            .surfaces
            .iter()
            .position(|s| s.wl_surface() == &event.surface)
        else {
            return;
        };
        if !self.surfaces[bar].companion {
            self.edge_bar_pointer(bar, event);
        }
        let surface = &self.surfaces[bar];
        let panel = surface.companion;
        let surface_size = (surface.width, surface.height);
        let offset = surface.offset;
        let input_content_offset = surface.input_content_offset;
        let configured = surface.configured;
        // B0579: no copies per motion; the output's info (5 copies) only on a prepare-region entry.
        let wl_output = surface.output.clone();
        keep_output_name(&mut self.active_input_output, &surface.output_name);
        if panel {
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    self.edge_panel_hover(true);
                    self.view_event(true, UiEvent::PointerRegion(true));
                    self.view_event(false, UiEvent::PointerRegion(true))
                }
                PointerEventKind::Leave { .. } => {
                    self.edge_panel_hover(false);
                    self.view_event(true, UiEvent::PointerRegion(false));
                    self.view_event(false, UiEvent::PointerRegion(false))
                }
                PointerEventKind::Press { .. } => self.edge_panel_pin(),
                _ => {}
            }
        }
        if !panel {
            let source = if self.options.primary_factory.is_some() {
                self.active_input_output
                    .as_ref()
                    .and_then(|name| self.output_sessions.get(name))
                    .and_then(|s| s.source.as_ref())
            } else {
                self.runtime.as_ref()
            };
            let hovered = if matches!(event.kind, PointerEventKind::Leave { .. }) {
                None
            } else {
                source.and_then(|r| prepare_region_at(&**r, event.position))
            };
            // B0586: the hovered target is copied only when it changes.
            let target = hovered
                .as_ref()
                .map(|r| r.prepare_view.as_deref().unwrap_or_default());
            let changed = target != self.panel_hovered.as_deref();
            let entered = target.is_some() && changed;
            if changed {
                self.panel_hovered = target.map(str::to_owned);
            }
            if entered && let Some(region) = hovered.map(std::borrow::Cow::into_owned) {
                let hovered_output = self.output.info(&wl_output).and_then(|i| i.name);
                if let Some(name) = region.prepare_view.as_deref() {
                    self.prepare_named_panel(
                        Some(name),
                        hovered_output.as_deref(),
                        region.prepare_center,
                    );
                } else {
                    self.prepare_panel(hovered_output.as_deref());
                }
            }
        }
        // Some compositors route all pointer events to an exclusive keyboard
        // layer, even outside its bounds. Treat that path like the backdrop.
        if panel
            && matches!(event.kind, PointerEventKind::Press { button: 0x110, .. })
            && self
                .panel
                .runtime
                .as_ref()
                .is_none_or(|r| r.outside_dismiss())
            && (event.position.0 < 0.
                || event.position.1 < 0.
                || event.position.0 >= surface_size.0 as f64
                || event.position.1 >= surface_size.1 as f64)
        {
            self.pointer_pressed = false;
            self.close_panel();
            return;
        }
        let visual_x = event.position.0 as f32 - offset.0;
        let visual_y = event.position.1 as f32 - offset.1;
        if !configured {
            return;
        }
        if panel
            && matches!(event.kind, PointerEventKind::Press { button: 0x110, .. })
            && self
                .panel
                .runtime
                .as_ref()
                .is_some_and(|r| r.dismiss_at(visual_x, visual_y))
        {
            self.close_panel();
            self.view_event(
                true,
                UiEvent::Click {
                    x: visual_x,
                    y: visual_y,
                },
            );
            return;
        }
        // Rendered reveal content moves while Session hit regions stay at their
        // layout positions. Map pointer events back to that layout; keep the
        // fixed contour's dismiss handling above in visual surface coordinates.
        let (x, y) = layout_input_point((visual_x, visual_y), input_content_offset);
        if let PointerEventKind::Enter { serial, .. } = event.kind {
            self.cursor_enter_serial = serial;
        }
        if let Some(device) = &self.cursor_device
            && self.cursor_enter_serial != 0
        {
            let output_name = self.active_input_output.as_deref();
            let source = if panel {
                self.panel.runtime.as_ref()
            } else if self.options.primary_factory.is_some() {
                output_name
                    .and_then(|name| self.output_sessions.get(name))
                    .and_then(|s| s.source.as_ref())
            } else {
                self.runtime.as_ref()
            };
            let shape = match source.map(|r| r.pointer_cursor(x, y)) {
                Some("text") => wp_cursor_shape_device_v1::Shape::Text,
                Some("pointer") => wp_cursor_shape_device_v1::Shape::Pointer,
                _ => wp_cursor_shape_device_v1::Shape::Default,
            };
            if cursor_shape_due(&mut self.cursor_sent, self.cursor_enter_serial, shape) {
                device.set_shape(self.cursor_enter_serial, shape);
            }
        }
        match event.kind {
            PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => {
                if self.pointer_pressed {
                    if self.pointer_visual_motion(bar, x, y) {
                        return;
                    }
                    self.view_event(panel, UiEvent::Drag { x, y });
                } else {
                    self.view_event(panel, UiEvent::Hover { x, y });
                }
            }
            PointerEventKind::Leave { .. } => {
                if self.surfaces[bar].pointer_visual.is_some() {
                    self.pointer_visual_release(bar);
                    self.view_event(panel, UiEvent::Release);
                }
                self.pointer_pressed = false;
                self.view_event(panel, UiEvent::Hover { x: -1., y: -1. });
            }
            PointerEventKind::Press { button: 0x110, .. } => {
                self.pointer_pressed = true;
                self.pointer_visual_begin(bar, x, y);
                self.view_event(panel, UiEvent::Click { x, y });
            }
            PointerEventKind::Release { button: 0x110, .. } => {
                self.pointer_visual_release(bar);
                self.pointer_pressed = false;
                self.view_event(panel, UiEvent::Release);
            }
            PointerEventKind::Press { button: 0x111, .. } => {
                self.view_event(panel, UiEvent::ContextMenu { x, y })
            }
            PointerEventKind::Press { button: 0x112, .. } => {
                self.view_event(panel, UiEvent::SecondaryClick { x, y })
            }
            PointerEventKind::Axis {
                vertical,
                horizontal,
                source,
                ..
            } => {
                let target = self.scroll_target(panel);
                self.axis_scroll(target.clone(), false, (x, y), vertical, source);
                self.axis_scroll(target, true, (x, y), horizontal, source);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod input_coordinate_tests {
    use super::*;

    #[test]
    fn axis_source_applies_across_interleaved_events_but_not_later_frames() {
        let axis = |source| PointerEventKind::Axis {
            time: 1,
            horizontal: Default::default(),
            vertical: Default::default(),
            source,
        };
        let frame = [
            axis(Some(wl_pointer::AxisSource::Finger)),
            PointerEventKind::Motion { time: 1 },
            axis(None),
        ];
        assert_eq!(
            frame_axis_source(frame.iter()),
            Some(wl_pointer::AxisSource::Finger)
        );
        assert_eq!(frame_axis_source([axis(None)].iter()), None);
        let reordered = [axis(None), axis(Some(wl_pointer::AxisSource::Wheel))];
        assert_eq!(
            frame_axis_source(reordered.iter()),
            Some(wl_pointer::AxisSource::Wheel)
        );
    }

    #[test]
    fn pointer_events_follow_revealed_sliding_content() {
        let surface_offset = (32., 32.);
        let content_offset = bead_core::Edge::Bottom.closed_offset(590., 590., 0.25);
        let layout_point = (420., 180.);
        let compositor_point = (
            layout_point.0 + surface_offset.0 + content_offset.0,
            layout_point.1 + surface_offset.1 + content_offset.1,
        );
        let visual_point = (
            compositor_point.0 - surface_offset.0,
            compositor_point.1 - surface_offset.1,
        );
        let point = layout_input_point(visual_point, content_offset);
        assert_eq!(point, layout_point);
    }

    /// B0579: bar motion on one output keeps its name; another output replaces it.
    #[test]
    fn motion_on_the_same_output_keeps_its_name() {
        let mut active = None;
        keep_output_name(&mut active, "DP-1");
        let kept = active.as_ref().map(|name| name.as_ptr());
        keep_output_name(&mut active, "DP-1");
        assert_eq!(active.as_ref().map(|name| name.as_ptr()), kept);
        keep_output_name(&mut active, "HDMI-A-1");
        assert_eq!(active.as_deref(), Some("HDMI-A-1"));
    }
}
impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        if self.options.trace_state {
            println!("INPUT_ENTER surface={}", surface.id().protocol_id());
        }
        self.keyboard_surface = Some(surface.clone());
        self.window_focused(surface); // B0521
        if let Some(bridge) = &mut self.accessibility {
            bridge.adapter.update_window_focus_state(true);
        }
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.stop_key_repeat();
        self.keyboard_surface = None;
        // Modifiers reach only the focused client and come again after every enter (B0539).
        self.modifiers = Modifiers::default();
        if let Some(bridge) = &mut self.accessibility {
            bridge.adapter.update_window_focus_state(false);
        }
    }
    fn press_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.deliver_key(conn, qh, keyboard, serial, event.clone());
        self.start_key_repeat(&event);
    }
    fn repeat_key(
        &mut self,
        c: &Connection,
        qh: &QueueHandle<Self>,
        k: &wl_keyboard::WlKeyboard,
        s: u32,
        event: KeyEvent,
    ) {
        // A panel with `key_repeat` runs its own schedule: system and compositor repeats are dropped.
        if self.key_repeat.is_active() {
            return;
        }
        self.repeating_key = true;
        self.deliver_key(c, qh, k, s, event);
        self.repeating_key = false;
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if self.key_repeat.holds(event.raw_code) {
            self.stop_key_repeat();
        }
    }
    fn update_repeat_info(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        info: RepeatInfo,
    ) {
        // Disabled system repeat leaves a panel's own schedule the X-style defaults.
        self.repeat_info = match info {
            RepeatInfo::Repeat { rate, delay } => (delay, 1000 / rate.get()),
            RepeatInfo::Disable => (600, 40),
        };
    }
    fn update_keymap(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        keymap: Keymap<'_>,
    ) {
        use xkbcommon::xkb;
        // SCTK exposes only the keymap text: read the per-key repeat flag from a private copy.
        let map = xkb::Keymap::new_from_string(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            keymap.as_string(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        );
        let codes = |map: &xkb::Keymap| map.min_keycode().raw()..=map.max_keycode().raw();
        self.non_repeating = (map.as_ref())
            .map(|map| {
                codes(map)
                    .filter(|code| !map.key_repeats(xkb::Keycode::new(*code)))
                    .map(|code| code.saturating_sub(8))
                    .collect()
            })
            .unwrap_or_default();
        self.layout_keysyms = (map.as_ref())
            .map(|map| {
                codes(map)
                    .map(|code| {
                        let key = xkb::Keycode::new(code);
                        let syms: Vec<_> = (0..map.num_layouts_for_key(key))
                            .filter_map(|layout| map.key_get_syms_by_level(key, layout, 0).first())
                            .copied()
                            .collect();
                        (code.saturating_sub(8), syms)
                    })
                    .collect()
            })
            .unwrap_or_default();
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

/// Where keys and IME for a focused surface go (B0539).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum InputTarget {
    Slot(u32),
    Window,
    Panel,
    Bar,
}

/// The surface's group slot wins, then the standalone window, then this panel's own surface
/// (`companion` is the panel, else the bar). A surface no one here owns takes no input.
pub(super) fn input_target(
    slot: Option<u32>,
    window: bool,
    companion: Option<bool>,
) -> Option<InputTarget> {
    Some(match (slot, window, companion) {
        (Some(id), ..) => InputTarget::Slot(id),
        (_, true, _) => InputTarget::Window,
        (.., Some(true)) => InputTarget::Panel,
        (.., Some(false)) => InputTarget::Bar,
        _ => return None,
    })
}

impl App {
    pub(super) fn input_target_of(
        &self,
        surface: Option<&wl_surface::WlSurface>,
    ) -> Option<InputTarget> {
        let surface = surface?;
        input_target(
            self.slot_of_surface(surface),
            self.window_surface() == Some(surface),
            (self.surfaces.iter())
                .find(|s| s.wl_surface() == surface)
                .map(|s| s.companion),
        )
    }
    /// The output of this panel's own surface: a bar's session is picked by it.
    fn own_surface_output(&self, surface: Option<&wl_surface::WlSurface>) -> Option<String> {
        let surface = surface?;
        (self.surfaces.iter())
            .find(|s| s.wl_surface() == surface)
            .map(|s| s.output_name.clone())
    }
    /// IME preedit and commits go where keys on the IME's surface go (B0539).
    fn deliver_ime(&mut self, event: UiEvent) {
        match self.input_target_of(self.ime_surface.as_ref()) {
            Some(InputTarget::Slot(id)) => {
                self.in_slot(id, |app| app.deliver_ime(event));
            }
            Some(InputTarget::Window) => self.window_ui(event),
            Some(target) => {
                // The pointer moves it on every event, as deliver_key resets it for keys.
                self.active_input_output = self.own_surface_output(self.ime_surface.as_ref());
                self.view_event(target == InputTarget::Panel, event)
            }
            None => {}
        }
    }
    fn deliver_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        keyboard: &wl_keyboard::WlKeyboard,
        serial: u32,
        mut event: KeyEvent,
    ) {
        self.last_input_serial = serial;
        if self.modifiers.ctrl {
            let layouts = self.layout_keysyms.get(&event.raw_code);
            event.keysym =
                window::shortcut_keysym(event.keysym, layouts.map_or(&[][..], Vec::as_slice));
        }
        if bead_core::profile::enabled() {
            println!(
                "INPUT_RECEIVED monotonic_ns={} cpu_ns={}",
                bead_core::profile::monotonic_ns(),
                bead_core::profile::process_cpu_ns()
            );
        }
        let input = self.input_target_of(self.keyboard_surface.as_ref());
        if let Some(InputTarget::Slot(id)) = input {
            self.in_slot(id, |app| app.deliver_key(conn, qh, keyboard, serial, event));
            return;
        }
        if self.panel.detached() && self.modifiers.ctrl && event.keysym == Keysym::w {
            self.close_panel();
            return;
        }
        if self.options.trace_state {
            println!(
                "INPUT_KEY sym={:?} focused_surface={}",
                event.keysym,
                self.keyboard_surface.is_some()
            );
        }
        if let Some(target) = self
            .keyboard_surface
            .as_ref()
            .and_then(|surface| self.scroll_surface_target(surface))
        {
            self.settle_scroll(&target);
            self.scrolls.interrupt(&target);
        }
        if input == Some(InputTarget::Window) {
            self.window_key(&event);
            return;
        }
        if input.is_some() {
            self.active_input_output = self.own_surface_output(self.keyboard_surface.as_ref());
            let panel = input == Some(InputTarget::Panel);
            if panel {
                self.edge_panel_pin();
            }
            let command = window::key_command(event.keysym, self.modifiers.ctrl);
            if let Some(command) = command {
                if panel
                    && ((command == "escape"
                        && !self.panel.detached()
                        && !self
                            .panel
                            .runtime
                            .as_ref()
                            .is_some_and(|r| r.focused_cancel()))
                        || (command == "enter"
                            && self
                                .panel
                                .runtime
                                .as_ref()
                                .is_some_and(|r| r.focused_dismiss())))
                {
                    self.close_panel();
                }
                self.view_event(
                    panel,
                    UiEvent::Command {
                        command: command.into(),
                        shift: self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab,
                    },
                );
            } else if !self.modifiers.ctrl
                && !self.modifiers.alt
                && window::key_edits(event.keysym, event.utf8.as_deref())
            {
                self.view_event(
                    panel,
                    UiEvent::Key {
                        text: event.utf8.unwrap_or_default(),
                        backspace: event.keysym == Keysym::BackSpace,
                    },
                );
            }
        }
    }
    /// The `key_repeat` of the panel that owns `surface`, if any (B0322).
    fn surface_key_repeat(
        &self,
        surface: &wl_surface::WlSurface,
    ) -> Option<bead_render::KeyRepeat> {
        if self.surfaces.iter().any(|s| s.wl_surface() == surface) {
            return self.panel.companion.as_ref()?.0.key_repeat;
        }
        self.slots.iter().find(|g| g.owns(surface))?.key_repeat()
    }
    fn stop_key_repeat(&mut self) {
        self.key_repeat.stop();
        if let Some(token) = self.repeat_token.take() {
            self.loop_handle.remove(token);
        }
    }
    /// A repeatable key pressed on a panel with `key_repeat` starts that panel's own timer.
    fn start_key_repeat(&mut self, event: &KeyEvent) {
        let Some(surface) = self.keyboard_surface.clone() else {
            return;
        };
        let Some(spec) = self.surface_key_repeat(&surface) else {
            return;
        };
        if self.non_repeating.contains(&event.raw_code) {
            return;
        }
        self.stop_key_repeat();
        let plan = RepeatPlan::resolve(spec, self.repeat_info);
        let delay = Duration::from_millis(plan.delay.into());
        self.key_repeat.press(event.clone(), plan, Instant::now());
        self.repeat_token = self
            .loop_handle
            .insert_source(Timer::from_duration(delay), |_, _, app| {
                match app.fire_key_repeat() {
                    Some(gap) => TimeoutAction::ToDuration(gap),
                    None => {
                        app.repeat_token = None;
                        TimeoutAction::Drop
                    }
                }
            })
            .ok();
    }
    /// One own repeat: delivered like a press, never after the key, focus or panel is gone.
    fn fire_key_repeat(&mut self) -> Option<Duration> {
        let (event, gap) = self.key_repeat.fire(Instant::now())?;
        // Focus loss stops the run in `leave`; this also covers a surface that died without one.
        let keyboard = self.keyboard.clone().filter(|_| {
            self.keyboard_surface
                .as_ref()
                .is_some_and(|s| s.is_alive() && self.surface_key_repeat(s).is_some())
        });
        let Some(keyboard) = keyboard else {
            self.key_repeat.stop();
            return None;
        };
        let (conn, qh) = (self.conn.clone(), self.qh.clone());
        self.repeating_key = true;
        self.deliver_key(&conn, &qh, &keyboard, self.last_input_serial, event);
        self.repeating_key = false;
        self.key_repeat.is_active().then_some(gap)
    }
}

/// A resolved repeat schedule in ms: unset `key_repeat` fields follow the system repeat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RepeatPlan {
    delay: u32,
    interval: u32,
    min_interval: u32,
    ramp_ms: u32,
}
impl RepeatPlan {
    pub(crate) fn resolve(spec: bead_render::KeyRepeat, (delay, interval): (u32, u32)) -> Self {
        let interval = spec.interval.unwrap_or(interval);
        Self {
            delay: spec.delay.unwrap_or(delay),
            interval,
            min_interval: spec.min_interval.unwrap_or(interval).min(interval),
            ramp_ms: spec.ramp_ms,
        }
    }
    /// The gap before the next repeat once `held_ms` have passed since the press: `interval` at the first repeat
    /// (`delay`), easing linearly to `min_interval` at `ramp_ms` after the press, then flat. A `ramp_ms` not past
    /// `delay` means `min_interval` already.
    pub(crate) fn gap_ms(&self, held_ms: f64) -> f64 {
        let span = f64::from(self.ramp_ms.saturating_sub(self.delay));
        let t = if span == 0. {
            1.
        } else {
            ((held_ms - f64::from(self.delay)) / span).clamp(0., 1.)
        };
        f64::from(self.interval) + (f64::from(self.min_interval) - f64::from(self.interval)) * t
    }
}
struct KeyRun {
    event: KeyEvent,
    plan: RepeatPlan,
    since: Instant,
}
/// The held key a panel's own repeat is running for (B0322); the timer lives in `App`.
#[derive(Default)]
pub(crate) struct KeyRepeatState(Option<KeyRun>);
impl KeyRepeatState {
    fn press(&mut self, event: KeyEvent, plan: RepeatPlan, now: Instant) {
        self.0 = Some(KeyRun {
            event,
            plan,
            since: now,
        });
    }
    pub(crate) fn stop(&mut self) {
        self.0 = None;
    }
    pub(crate) fn is_active(&self) -> bool {
        self.0.is_some()
    }
    pub(crate) fn holds(&self, raw_code: u32) -> bool {
        self.0
            .as_ref()
            .is_some_and(|run| run.event.raw_code == raw_code)
    }
    /// The event to deliver now and the gap to the next one.
    fn fire(&self, now: Instant) -> Option<(KeyEvent, Duration)> {
        let run = self.0.as_ref()?;
        let held = now.saturating_duration_since(run.since);
        let mut event = run.event.clone();
        event.time = event.time.wrapping_add(held.as_millis() as u32);
        let gap = Duration::from_secs_f64(run.plan.gap_ms(held.as_secs_f64() * 1000.) / 1000.);
        Some((event, gap))
    }
}

impl Dispatch<ZwpTextInputV3, ()> for App {
    fn event(
        state: &mut Self,
        input: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                state.active_input_output = state.own_surface_output(Some(&surface));
                state.ime_surface = Some(surface);
                state.sync_ime();
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.ime_surface = None;
                input.disable();
                input.commit();
                state.ime_last = None;
            }
            zwp_text_input_v3::Event::PreeditString { text, .. } => {
                state.ime_pending.0 = text.unwrap_or_default()
            }
            zwp_text_input_v3::Event::CommitString { text } => state.ime_pending.1 = text,
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                state.ime_pending.2 = before_length;
                state.ime_pending.3 = after_length;
            }
            zwp_text_input_v3::Event::Done { .. } => {
                let (preedit, commit, before, after) = std::mem::take(&mut state.ime_pending);
                state.deliver_ime(UiEvent::Ime {
                    preedit,
                    commit,
                    before,
                    after,
                });
            }
            _ => {}
        }
    }
}
wayland_client::delegate_noop!(App:ZwpTextInputManagerV3);

wayland_client::delegate_noop!(App:WpCursorShapeManagerV1);
wayland_client::delegate_noop!(App:WpCursorShapeDeviceV1);

impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, FrameData> for App {
    fn event(
        state: &mut Self,
        proxy: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        data: &FrameData,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(id) = state.slot_of_surface(&data.surface) {
            state.in_slot(id, |app| Self::event(app, proxy, event, data, conn, qh));
            return;
        }
        if matches!(
            &event,
            wayland_client::protocol::wl_callback::Event::Done { .. }
        ) && state.canvas_surface(&data.surface)
        {
            state.canvas_frame(&data.surface, data.epoch, data.source_epoch);
            return;
        }
        #[cfg(feature = "native-gl")]
        if matches!(
            &event,
            wayland_client::protocol::wl_callback::Event::Done { .. }
        ) && state.wallpaper_fade_frame(&data.surface, data.generation)
        {
            return;
        }
        if let wayland_client::protocol::wl_callback::Event::Done { callback_data } = &event {
            let window = state.window.as_mut().is_some_and(|w| {
                w.scroll_surface() == &data.surface
                    && w.epoch() == data.source_epoch
                    && w.callbacks.accept(data.epoch)
            });
            let overlay = state.overlay.as_mut().is_some_and(|o| {
                o.scroll_surface() == &data.surface
                    && o.epoch() == data.source_epoch
                    && o.callbacks.accept(data.epoch)
            });
            if window || overlay {
                CompositorHandler::frame(state, conn, qh, &data.surface, *callback_data);
                return;
            }
        }
        if let wayland_client::protocol::wl_callback::Event::Done { callback_data } = event
            && let Some(surface) = state
                .surfaces
                .iter_mut()
                .find(|s| s.wl_surface() == &data.surface)
            && surface.callbacks.accept(data.epoch)
        {
            if state.presentation.is_none() {
                // Callback acknowledgement is only the persistence fallback; never a
                // substitute for wp_presentation timestamps in performance proofs.
                state.record_first_frame(&data.surface, data.generation, data.source_epoch);
            }
            CompositorHandler::frame(state, conn, qh, &data.surface, callback_data);
        }
    }
}

#[cfg(test)]
mod key_repeat_tests {
    use super::*;

    #[test]
    fn keys_and_ime_go_to_the_surface_owner() {
        use InputTarget as T;
        // A group slot's surface (a pearl, a group, an app window) is that slot's, always.
        assert_eq!(input_target(Some(7), false, None), Some(T::Slot(7)));
        assert_eq!(input_target(Some(7), true, Some(false)), Some(T::Slot(7)));
        // Then the standalone window, then this panel's own surfaces: the panel or the bar.
        assert_eq!(input_target(None, true, Some(false)), Some(T::Window));
        assert_eq!(input_target(None, false, Some(true)), Some(T::Panel));
        assert_eq!(input_target(None, false, Some(false)), Some(T::Bar));
        // A surface no one here owns (the resident panel's, seen from inside a slot) takes nothing.
        assert_eq!(input_target(None, false, None), None);
    }
    fn key(raw_code: u32) -> KeyEvent {
        KeyEvent {
            time: 0,
            raw_code,
            keysym: Keysym::a,
            utf8: None,
        }
    }
    fn plan() -> RepeatPlan {
        let spec = bead_render::KeyRepeat {
            delay: Some(260),
            interval: Some(95),
            min_interval: Some(62),
            ramp_ms: 800,
        };
        RepeatPlan::resolve(spec, (600, 40))
    }
    #[test]
    fn schedule_starts_at_delay_and_eases_to_min_interval() {
        let p = plan();
        assert_eq!(p.delay, 260);
        // Counted from the press: interval at the first repeat, min_interval at press + ramp_ms.
        assert_eq!(p.gap_ms(260.), 95.);
        assert_eq!(p.gap_ms(530.), 78.5);
        assert_eq!(p.gap_ms(800.), 62.);
        assert_eq!(p.gap_ms(5000.), 62.);
        // ramp_ms not past delay: the first gap is already min_interval.
        let spec = bead_render::KeyRepeat {
            delay: Some(260),
            interval: Some(95),
            min_interval: Some(62),
            ramp_ms: 260,
        };
        assert_eq!(RepeatPlan::resolve(spec, (600, 40)).gap_ms(260.), 62.);
    }
    #[test]
    fn unset_fields_follow_the_system_repeat_and_no_ramp_is_flat() {
        let p = RepeatPlan::resolve(Default::default(), (500, 33));
        assert_eq!(
            (p.delay, p.interval, p.min_interval, p.ramp_ms),
            (500, 33, 33, 0)
        );
        assert_eq!(p.gap_ms(0.), 33.);
        assert_eq!(p.gap_ms(9999.), 33.);
        // A min_interval above the interval is clamped; one without a ramp applies at once.
        let spec = bead_render::KeyRepeat {
            min_interval: Some(20),
            ..Default::default()
        };
        assert_eq!(RepeatPlan::resolve(spec, (500, 33)).gap_ms(0.), 20.);
        let spec = bead_render::KeyRepeat {
            min_interval: Some(90),
            ..Default::default()
        };
        assert_eq!(RepeatPlan::resolve(spec, (500, 33)).min_interval, 33);
    }
    #[test]
    fn run_follows_press_release_restart_and_stop() {
        let t0 = Instant::now();
        let mut run = KeyRepeatState::default();
        // No schedule: system and compositor repeats pass.
        assert!(!run.is_active());
        run.press(key(30), plan(), t0);
        // While it runs, system repeats are dropped (`repeat_key` checks is_active).
        assert!(run.is_active() && run.holds(30) && !run.holds(31));
        let (event, gap) = run.fire(t0 + Duration::from_millis(260)).unwrap();
        assert_eq!((event.raw_code, event.time), (30, 260));
        assert_eq!(gap, Duration::from_millis(95));
        let (_, gap) = run.fire(t0 + Duration::from_millis(530)).unwrap();
        assert!((gap.as_secs_f64() - 0.0785).abs() < 1e-9);
        let (_, gap) = run.fire(t0 + Duration::from_millis(800)).unwrap();
        assert_eq!(gap, Duration::from_millis(62));
        // Another key restarts the schedule for the new key.
        run.press(key(31), plan(), t0 + Duration::from_millis(400));
        assert!(run.holds(31) && !run.holds(30));
        let (_, gap) = run.fire(t0 + Duration::from_millis(660)).unwrap();
        assert_eq!(gap, Duration::from_millis(95));
        // Focus loss or release stops it: nothing fires afterwards.
        run.stop();
        assert!(!run.is_active() && run.fire(t0 + Duration::from_secs(2)).is_none());
    }
}
