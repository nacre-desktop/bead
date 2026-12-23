// SPDX-License-Identifier: MIT
//! Validated worker candidates and IME synchronization.
use super::protocols::InputTarget;
use super::*;
/// A transaction's bake scales from tiers of scale120 values: the first tier that has any, else 1.
/// B0451: a closed or reopening panel without a bar has only its last surface scale; at 1 its scene
/// had no frame for the scale it draws at (a reopen gated forever, a slide prepared on main).
fn bake_scales(tiers: [Vec<u32>; 3]) -> Vec<f32> {
    let tier = tiers.into_iter().find(|tier| !tier.is_empty());
    let mut scales: Vec<f32> =
        tier.map_or(vec![1.], |t| t.iter().map(|s| *s as f32 / 120.).collect());
    scales.sort_by(f32::total_cmp);
    scales.dedup();
    scales
}
/// B0469: a fresh app process has no surface scale yet; the host's seed stands in until a configure.
pub(super) fn seeded_panel_scale<O: Clone>(
    last: Option<(O, u32)>,
    seed: Option<u32>,
    output: &O,
) -> Option<(O, u32)> {
    last.or_else(|| seed.map(|s| (output.clone(), s)))
}
fn panel_event_belongs_to_host(event: &UiEvent) -> bool {
    matches!(
        event,
        UiEvent::CompanionSelect { .. }
            | UiEvent::CompanionSelectAt { .. }
            | UiEvent::PanelNavigated(_)
            | UiEvent::CompanionOffer { .. }
            | UiEvent::HostModel(_)
            | UiEvent::CompanionAction { .. }
            | UiEvent::CompanionMotionAction { .. }
            | UiEvent::CanvasPrepare { .. }
            | UiEvent::CanvasOffer { .. }
            | UiEvent::CanvasModel { .. }
            | UiEvent::CanvasTranslate { .. }
            | UiEvent::CompanionVisibility(true)
            | UiEvent::ShellHidden(_)
            | UiEvent::LivePalette(_)
            | UiEvent::ControlChanged
    )
}

// A panel worker is not wrapped in a primary output session. Named selections inherit
// its current output, including after a retained worker moves between outputs.
fn inherit_panel_output(event: &mut UiEvent, panel_output: Option<String>) {
    if let UiEvent::CompanionSelect { output, .. } | UiEvent::CompanionSelectAt { output, .. } =
        event
        && output.is_none()
    {
        *output = panel_output;
    }
}

#[cfg(feature = "native-gl")]
fn layer_motion_gl_surface_can_be_deferred(
    renderer: RendererKind,
    reveal: bool,
    has_slide: bool,
    controller: bool,
    contour: bool,
    effects_blocked: bool,
) -> bool {
    renderer == RendererKind::FemtovgGl
        && reveal
        && !has_slide
        && controller
        && contour
        && !effects_blocked
}

/// B0586: the `ui:` busy label, static for the events a pointer motion and its packets bring.
pub(crate) fn ui_label(event: &UiEvent) -> std::borrow::Cow<'static, str> {
    match event {
        UiEvent::Output(..) => "ui:Output".into(),
        UiEvent::Panel(..) => "ui:Panel".into(),
        UiEvent::Window(..) => "ui:Window".into(),
        UiEvent::Hover { .. } => "ui:Hover".into(),
        UiEvent::Drag { .. } => "ui:Drag".into(),
        UiEvent::Worker(_) => "ui:Worker".into(),
        UiEvent::Model(_) => "ui:Model".into(),
        _ => format!("ui:{}", bead_core::profile::variant_name(event)).into(),
    }
}

impl App {
    pub(super) fn ui(&mut self, event: UiEvent) {
        self.source_transaction(event, Self::process_ui);
    }
    pub(super) fn source_transaction(&mut self, event: UiEvent, process: fn(&mut Self, UiEvent)) {
        self.scrolls.ui_depth += 1;
        process(self, event);
        self.scrolls.ui_depth -= 1;
        if self.scrolls.ui_depth == 0 {
            self.schedule_source_frames();
        }
    }
    fn process_ui(&mut self, event: UiEvent) {
        let _busy = bead_core::profile::Busy::named(|| ui_label(&event));
        // B0571: an assistive client turned on. Each bar, the panel and the window get a host
        // wakeup, whose mirror read builds their tree; the first one read reaches the bridge.
        if crate::accessibility::refresh_request(&event) {
            let wake = || Box::new(UiEvent::Model(Default::default()));
            let outputs: Vec<_> = self
                .output_sessions
                .iter()
                .map(|(id, session)| (session.epoch, id.clone()))
                .collect();
            for (epoch, id) in outputs {
                self.ui(UiEvent::Output(epoch, id, wake()));
            }
            if self.runtime.is_some() {
                self.ui(*wake());
            }
            if self.panel.runtime.is_some() {
                self.ui(UiEvent::Panel(self.panel.epoch, wake()));
            }
            if let Some(epoch) = self.window.as_ref().map(|window| window.epoch()) {
                self.ui(UiEvent::Window(epoch, wake()));
            }
            return;
        }
        if let UiEvent::NativePearlPlaced {
            id,
            epoch,
            rect,
            success,
        } = event
        {
            self.in_slot(id, |app| app.native_pearl_placed(epoch, rect, success));
            return;
        }
        if let UiEvent::NativePearlPrewarmed {
            id,
            epoch,
            generation,
            rect,
            anchor,
        } = event
        {
            if self.panel.reserved_pearl_id == Some(id) {
                self.native_pearl_prewarmed(id, epoch, generation, rect, anchor);
            } else {
                self.in_slot(id, |app| {
                    app.native_pearl_prewarmed(id, epoch, generation, rect, anchor)
                });
            }
            return;
        }
        if let UiEvent::NativePearlMotion(motion) = event {
            self.native_pearl_motion(motion);
            return;
        }
        if self.options.primary_factory.is_some()
            && self.active_output.is_none()
            && matches!(&event, UiEvent::Remote(_) | UiEvent::Accessibility { .. })
        {
            let requested_output = if let UiEvent::Remote(request) = &event {
                request.call.output.as_deref()
            } else {
                None
            };
            if let Some(id) = requested_output
                && !self.output_sessions.contains_key(id)
                && let UiEvent::Remote(request) = &event
            {
                let _ = request.reply.send(bead_services::ipc::Reply::error(
                    request.call.id,
                    "output",
                    "unknown output session",
                ));
                return;
            }
            // Keyboard/IPC: the focused output; else the last pointer or keyboard surface.
            let keyboard = self.keyboard_surface.as_ref().and_then(|surface| {
                self.surfaces
                    .iter()
                    .find(|s| s.wl_surface() == surface)
                    .map(|s| s.output_name.clone())
            });
            let focused = self.options.focused_output.as_ref().and_then(|f| f());
            let known: Vec<String> = self.output_sessions.keys().cloned().collect();
            let output = panels::invocation_output(
                &known,
                requested_output,
                None,
                focused.as_deref(),
                keyboard.as_deref().or(self.active_input_output.as_deref()),
            )
            .or_else(|| known.first().cloned());
            let output = output.as_deref();
            if let Some(output) = output
                && let Some(session) = self.output_sessions.get(output)
            {
                return self.ui(UiEvent::Output(
                    session.epoch,
                    output.to_owned(),
                    Box::new(event),
                ));
            }
        }
        let event = match event {
            UiEvent::Output(epoch, id, inner) => {
                // Callback closures retain the announcement-time name. The
                // lifetime epoch remains authoritative when a late name arrives.
                let id = if self
                    .output_sessions
                    .get(&id)
                    .is_some_and(|s| s.epoch == epoch)
                {
                    id
                } else if let Some((current, _)) =
                    self.output_sessions.iter().find(|(_, s)| s.epoch == epoch)
                {
                    current.clone()
                } else {
                    return;
                };
                let Some(mut session) = self.output_sessions.remove(&id) else {
                    return;
                };
                if !output_event_is_current(Some(session.epoch), epoch) {
                    self.output_sessions.insert(id, session);
                    return;
                }
                if matches!(*inner, UiEvent::Reload)
                    && let Some(arm) = session.defer_reload()
                {
                    self.output_sessions.insert(id, session);
                    if arm
                        && let Err(error) = self.loop_handle.insert_source(
                            Timer::from_duration(Duration::from_millis(50)),
                            move |_, _, app| {
                                if let Some(session) =
                                    app.output_sessions.values_mut().find(|s| s.epoch == epoch)
                                {
                                    session.reload_fired();
                                    let id = session.id.clone();
                                    app.ui(UiEvent::Output(epoch, id, Box::new(UiEvent::Reload)));
                                }
                                TimeoutAction::Drop
                            },
                        )
                    {
                        self.fail(error);
                    }
                    return;
                }
                let previous_output = self.active_output.replace(id.clone());
                let previous_epoch = self.active_output_epoch.replace(epoch);
                std::mem::swap(&mut self.runtime, &mut session.source);
                std::mem::swap(&mut self.scene, &mut session.scene);
                std::mem::swap(&mut self.animations, &mut session.animations);
                let previous_serial = std::mem::replace(&mut self.ui_serial, session.ui_serial);
                let previous_primary_serial =
                    std::mem::replace(&mut self.primary_ui_serial, session.ui_serial);
                let previous_initialized =
                    std::mem::replace(&mut self.ui_initialized, session.initialized);
                let was_reload = matches!(&*inner, UiEvent::Reload);
                let wallpaper_palette = match &*inner {
                    UiEvent::WallpaperPalette(palette) => Some(palette.clone()),
                    _ => None,
                };
                self.ui(*inner);
                if let Some(palette) = wallpaper_palette
                    && !self
                        .runtime
                        .as_ref()
                        .is_some_and(|source| source.wallpaper_palette_pending())
                {
                    self.wallpaper_palette_settled(&palette, true);
                }
                session.initialized =
                    std::mem::replace(&mut self.ui_initialized, previous_initialized) || was_reload;
                session.ui_serial = std::mem::replace(&mut self.ui_serial, previous_serial);
                self.primary_ui_serial = previous_primary_serial;
                std::mem::swap(&mut self.animations, &mut session.animations);
                std::mem::swap(&mut self.scene, &mut session.scene);
                std::mem::swap(&mut self.runtime, &mut session.source);
                self.active_output = previous_output;
                self.active_output_epoch = previous_epoch;
                self.output_sessions.insert(id, session);
                return;
            }
            event => event,
        };
        let mut event = event;
        event = match event {
            UiEvent::WallpaperRefresh => {
                self.refresh_wallpapers();
                return;
            }
            UiEvent::WallpaperFrame(frame) => {
                match frame {
                    crate::WallpaperFrameEvent::Ready(frame) => {
                        if let Ok(frame) = std::sync::Arc::try_unwrap(frame) {
                            self.complete_wallpaper(frame);
                        }
                    }
                    crate::WallpaperFrameEvent::Staged(frame) => {
                        if let Ok(frame) = std::sync::Arc::try_unwrap(frame) {
                            self.stage_wallpaper_frame(frame);
                        }
                    }
                    crate::WallpaperFrameEvent::Confirmation(confirmation) => {
                        self.confirm_staged_wallpaper(confirmation);
                    }
                }
                return;
            }
            UiEvent::WallpaperFailed(output) => {
                self.wallpaper_failed(&output);
                return;
            }
            UiEvent::WallpaperTick(output) => {
                self.wallpaper_tick(&output);
                return;
            }
            other => other,
        };
        if let UiEvent::LivePalette(palette) = event {
            if self.wallpaper_palette.as_ref() != Some(&palette) {
                // An open panel follows through `set_wallpaper_palette`; a window gets it here.
                self.set_wallpaper_palette(palette.clone());
                self.window_ui(UiEvent::WallpaperPalette(palette));
            }
            return;
        }
        if matches!(event, UiEvent::ControlChanged) {
            self.apply_control();
            return;
        }
        if let UiEvent::ShellHidden(state) = event {
            self.set_hidden(state.unwrap_or(!self.hidden));
            return;
        }
        if let UiEvent::CompanionSelectAt {
            view,
            output,
            anchor,
        } = event
        {
            if self.hidden {
                return;
            }
            let output = output.or_else(|| self.active_output.clone());
            if let Err(error) = self.request_panel_anchored(
                Some(&view),
                output.as_deref(),
                true,
                None,
                Some(anchor),
            ) {
                eprintln!("COMPANION_ERROR {error}");
            }
            return;
        }
        if let UiEvent::CompanionSelect {
            view,
            output,
            toggle,
            center,
            origin,
        } = event
        {
            if view == "wallpaper" {
                eprintln!(
                    "WALLPAPER_OPEN_COMPANION_SELECT monotonic_ns={}",
                    monotonic_ns()
                );
            }
            // B0518: an app's view leaves the resident (and its canvas owner) alone.
            if self.view_app(Some(&view)).is_none()
                && let Some(epoch) = self.panel.canvas_owner.take()
                && let Some(sender) = &self.event_sender
            {
                let _ = sender.send(UiEvent::Canvas(epoch, Box::new(UiEvent::PanelDismissed)));
            }
            // Automatic peeks stay suppressed while hidden; explicit opens clear it first.
            if self.hidden {
                return;
            }
            let output = output.or_else(|| self.active_output.clone());
            if self.options.panels.is_none() {
                eprintln!("COMPANION_ERROR named panels are not configured");
                return;
            }
            // B0518: the toggle reads the panel that serves the view (its app's group).
            self.in_view(Some(&view), true, |app| {
                let result = app
                    .requested_panel_differs(Some(&view))
                    .and_then(|changed| {
                        let output_changed = output.as_deref().is_some_and(|target| {
                            app.panel
                                .output
                                .as_ref()
                                .is_none_or(|current| app.output_id(current) != target)
                        });
                        if toggle && app.panel.target && !changed && !output_changed {
                            app.close_panel();
                            Ok(())
                        } else {
                            app.request_panel_at(Some(&view), output.as_deref(), true, center)
                        }
                    });
                if let Err(error) = result {
                    eprintln!("COMPANION_ERROR {error}");
                } else if origin.is_some() {
                    app.panel.origin = origin;
                }
            });
            return;
        }
        if let UiEvent::CanvasModel {
            view,
            output,
            values,
        } = event
        {
            let keys: Vec<_> = self
                .canvases
                .keys()
                .filter(|(name, id)| {
                    id == &view && output.as_ref().is_none_or(|output| output == name)
                })
                .cloned()
                .collect();
            for key in keys {
                self.canvas_ui(&key, UiEvent::Model(values.clone()));
            }
            return;
        }
        if let UiEvent::CanvasTranslate { view, output, x, y } = event {
            self.canvas_translate(&view, output.as_deref(), (x, y));
            return;
        }
        if let UiEvent::CanvasOffer {
            view,
            output,
            open,
            values,
        } = event
        {
            self.canvas_offer(&view, output.as_deref(), open, values);
            return;
        }
        if let UiEvent::CanvasPrepare {
            view,
            output,
            values,
            initial_bounds,
        } = event
        {
            self.canvas_prepare(&view, output.as_deref(), values, initial_bounds);
            return;
        }
        if let UiEvent::CompanionOffer { view, output, open } = event {
            if self.is_overlay_view(&view) {
                self.overlay_offer(&view, output.as_deref(), open);
                return;
            }
            if !open {
                // B0547: a withdrawn offer closes, while hidden too, the group it opened.
                drop((self.hide_closed).take(|c| pearls::groups::offer_withdrawn(c, &view)));
            }
            let output = output.or_else(|| self.active_output.clone());
            // B0518: an offered app view is judged against its own group.
            self.in_view(Some(&view), open, |app| {
                let shown = app.panel.target && app.panel.name.as_deref() == Some(view.as_str());
                if open {
                    if app.hidden || (app.panel.target && !app.panel.ambient && !shown) {
                        return;
                    }
                    match app.request_panel_at(Some(&view), output.as_deref(), true, None) {
                        Ok(()) => app.panel.ambient = true,
                        Err(error) => eprintln!("COMPANION_ERROR {error}"),
                    }
                } else if shown && app.panel.ambient {
                    app.close_panel();
                }
            });
            return;
        }
        if let UiEvent::HostModel(values) = event {
            self.notify_panel_owner(UiEvent::Model(values));
            return;
        }
        if let UiEvent::CompanionAction { name, argument } = event {
            self.panel_ui(UiEvent::Action { name, argument });
            return;
        }
        if let UiEvent::CompanionMotionAction { name, argument } = event {
            self.panel_ui(UiEvent::MotionAction { name, argument });
            return;
        }
        if let UiEvent::CompanionModel(values) = event {
            if self.panel.runtime.is_some() {
                self.panel_ui(UiEvent::Model(values));
            }
            return;
        }
        if let UiEvent::CompanionView { view, event } = event {
            let open = matches!(*event, UiEvent::CompanionVisibility(true));
            if open && self.hidden {
                return;
            }
            if matches!(*event, UiEvent::CompanionVisibility(false)) {
                drop(self.hold_closed(Some(&view))); // B0547: a host's close while hidden stands
            }
            let output = self
                .active_output
                .clone()
                .or_else(|| self.invocation_output(None));
            // B0518: only the panel that serves `view` hears it; the resident only while it shows it.
            self.in_view(Some(&view), open, |app| match *event {
                UiEvent::CompanionVisibility(true) => {
                    if let Err(error) = app.request_panel(Some(&view), output.as_deref(), true) {
                        eprintln!("COMPANION_ERROR {error}");
                    }
                }
                // B0534: any form of the app's group hears it, a window as the docked group does.
                _ if !pearls::groups::hears_view(&app.panel, &view) => {}
                UiEvent::CompanionVisibility(false) => {
                    if app.panel.target {
                        app.close_panel();
                    }
                }
                event => app.process_ui(event),
            });
            return;
        }

        if let UiEvent::CompanionVisibility(open) = event {
            // Feedback surfaces stay suppressed while hidden; explicit opens clear it first.
            if open && self.hidden {
                return;
            }
            if open {
                let default_changed = self.options.panels.as_ref().is_some_and(|panels| {
                    self.panel.name.as_deref() != Some(panels.default_name())
                });
                if !self.panel.target || default_changed {
                    let result = if let Some(output) = self.active_output.clone() {
                        self.request_panel(None, Some(&output), true)
                    } else {
                        let output = self.invocation_output(None);
                        self.open_panel(output.as_deref())
                    };
                    if let Err(e) = result {
                        eprintln!("COMPANION_ERROR {e}");
                    }
                }
            } else if self.panel.target {
                if let (Some(owner), Some(panel_output)) = (
                    self.active_output.as_deref(),
                    self.panel
                        .output
                        .as_ref()
                        .map(|output| self.output_id(output)),
                ) && owner != panel_output.as_str()
                {
                    return;
                }
                self.close_panel();
            }
            return;
        }
        if let UiEvent::Overlay(epoch, event) = event {
            if self.warm_sources.handle_event(true, epoch, &event) {
                return;
            }
            if self.overlay.as_ref().is_some_and(|o| o.epoch() == epoch) {
                // A view retires itself when its content vanishes.
                if matches!(&*event, UiEvent::CompanionVisibility(false)) {
                    self.overlay_close();
                } else {
                    self.overlay_ui(*event);
                }
            }
            return;
        }
        if let UiEvent::Canvas(epoch, event) = event {
            self.canvas_event(epoch, *event);
            return;
        }
        if let UiEvent::Window(epoch, event) = event {
            if self.window.as_ref().is_some_and(|w| w.epoch() == epoch) {
                // A window's view can retire itself (a Done button, Escape), as a panel's does.
                if matches!(&*event, UiEvent::CompanionVisibility(false)) {
                    self.close_window();
                } else {
                    self.window_ui(*event);
                }
            }
            return;
        }
        if let UiEvent::Remote(request) = &event
            && self.window_command(request.clone())
        {
            return;
        }
        if let UiEvent::Panel(epoch, event) = event {
            if self.warm_sources.handle_event(false, epoch, &event) {
                return;
            }
            if epoch != self.panel.epoch || self.panel.runtime.is_none() {
                // B0518: a docked group's opens, offers and hides run at the top level, where
                // every panel is in reach; its navigation and actions stay in its group.
                if matches!(
                    &*event,
                    UiEvent::CompanionSelect { .. }
                        | UiEvent::CompanionSelectAt { .. }
                        | UiEvent::CompanionOffer { .. }
                        | UiEvent::CompanionVisibility(true)
                        | UiEvent::ShellHidden(_)
                ) && let Some(output) = self.docked_epoch_output(epoch)
                {
                    let mut event = *event;
                    inherit_panel_output(&mut event, output);
                    self.ui(event);
                    return;
                }
                // A detached pearl's worker keeps its own epoch.
                self.with_epoch(epoch, |app| app.ui(UiEvent::Panel(epoch, event)));
                return;
            }
            if epoch == self.panel.epoch && self.panel.runtime.is_some() {
                // A service-backed view can retire itself when its item vanishes.
                // The epoch prevents an old worker from closing its replacement.
                if matches!(&*event, UiEvent::CompanionVisibility(false)) {
                    // B0547: a group's view that retired itself stays closed on show.
                    if pearls::groups::retire_decides(&self.panel) {
                        let view = self.panel.name.clone();
                        drop((self.hide_closed).take(|c| Some(&c.view) == view.as_ref()));
                    }
                    self.close_panel();
                    return;
                }
                if panel_event_belongs_to_host(&event) {
                    // Panel Runtime emits host commands through its wakeup sender.
                    // After the epoch check, dispatch those commands at the App
                    // level instead of feeding them back into the panel script.
                    if let UiEvent::PanelNavigated(view) = &*event {
                        self.panel_navigated(view.clone());
                        return;
                    }
                    let mut event = *event;
                    inherit_panel_output(
                        &mut event,
                        self.panel.output.as_ref().map(|o| self.output_id(o)),
                    );
                    self.ui(event);
                    return;
                }
                if matches!(&*event, UiEvent::Reload) {
                    if !self.panel.reload_pending {
                        self.panel.reload_pending = true;
                        if let Err(error) = self.loop_handle.insert_source(
                            Timer::from_duration(Duration::from_millis(50)),
                            move |_, _, app| {
                                app.with_epoch(epoch, |app| {
                                    app.panel.reload_pending = false;
                                    app.panel_ui(UiEvent::Reload);
                                });
                                TimeoutAction::Drop
                            },
                        ) {
                            self.fail(error);
                        }
                    }
                } else {
                    let palette_settled = if let UiEvent::Worker(packet) = &*event {
                        packet
                            .wallpaper_palette()
                            .filter(|_| {
                                packet.is_accepted() || packet.is_settled() || packet.is_failed()
                            })
                            .map(|_| {
                                (
                                    packet.wallpaper_palettes().to_vec(),
                                    !packet.is_failed() && !packet.has_error(),
                                )
                            })
                    } else {
                        None
                    };
                    self.panel_ui(*event);
                    if let Some((palettes, accepted)) = palette_settled {
                        for palette in &palettes {
                            self.wallpaper_panel_palette_settled(epoch, palette, accepted);
                        }
                    }
                    if self.panel.pearl.is_some_and(|info| info.kind.stored()) {
                        self.schedule_pearl_save();
                    }
                }
            }
            return;
        }
        if let UiEvent::Remote(request) = &event
            && self.panel_command(request.clone())
        {
            return;
        }
        if let UiEvent::Remote(request) = &event {
            event = UiEvent::Remote(std::sync::Arc::new(Remote {
                call: request.call.clone(),
                reply: request.reply.clone(),
                context: CommandContext {
                    panel_open: self.panel.target,
                    panel_configured: self.panel.spec.is_some(),
                    panel_view: self.panel.name.clone(),
                    hidden: self.hidden,
                },
            }));
        }
        let palette_packet = if let UiEvent::Worker(packet) = &event {
            packet.wallpaper_palette().map(|_| {
                (
                    packet.wallpaper_palettes().to_vec(),
                    packet.is_accepted(),
                    packet.is_settled(),
                    packet.is_failed(),
                    packet.has_error(),
                )
            })
        } else {
            None
        };
        let accepted = self.ui_inner(event);
        if let Some((palettes, is_accepted, is_settled, is_failed, has_error)) = palette_packet
            && (is_settled || is_failed || is_accepted)
        {
            for palette in &palettes {
                self.wallpaper_palette_settled(
                    palette,
                    is_settled || (is_accepted && accepted && !has_error),
                );
            }
        }
    }
    pub(super) fn ui_inner(&mut self, event: UiEvent) -> bool {
        if let UiEvent::RetireResources(request) = event {
            let result = (|| -> Result<(), Box<dyn Error>> {
                #[cfg(feature = "native-gl")]
                if self.renderer.wants_gpu()
                    && let Some(surface) = self.surfaces.iter().find(|surface| {
                        surface.companion == self.processing_panel
                            && output_scope_matches(
                                self.active_output.as_deref(),
                                &surface.output_name,
                            )
                            && surface.gl.is_some()
                    })
                {
                    let (w, h, _, _) =
                        buffer_dimensions(surface.width, surface.height, surface.scale120)?;
                    self.gl
                        .as_ref()
                        .ok_or("resource retirement GL context missing")?
                        .activate(surface.gl.as_ref().unwrap(), w as u32, h as u32)?;
                }
                self.renderer.release_gpu_resources(false);
                for surface in self.surfaces.iter_mut().filter(|surface| {
                    surface.companion == self.processing_panel
                        && output_scope_matches(self.active_output.as_deref(), &surface.output_name)
                }) {
                    surface.visual_damage = Default::default();
                }
                Ok(())
            })();
            request.finish(result.map_err(|error| error.to_string()));
            return false;
        }
        if let UiEvent::ResourcesPrepared(result) = &event
            && !self
                .runtime
                .as_ref()
                .is_some_and(|source| source.preparation_retry_pending())
        {
            if let Err(error) = result {
                // B0545: a budget refusal is retried by the draw that meets it; no error to report.
                if !worker::budget_refusal(error) {
                    eprintln!("UI_ERROR resource preparation: {error}");
                }
            } else if !self.processing_panel {
                let qh = self.qh.clone();
                for index in 0..self.surfaces.len() {
                    if !self.surfaces[index].companion
                        && output_scope_matches(
                            self.active_output.as_deref(),
                            &self.surfaces[index].output_name,
                        )
                    {
                        self.draw(index, &qh);
                    }
                }
            }
            return false;
        }
        let palette_commit = match &event {
            UiEvent::WallpaperPalette(_) => true,
            UiEvent::Worker(packet) => packet.wallpaper_palette().is_some(),
            _ => false,
        };
        if matches!(&event, UiEvent::Remote(_)) {
            bead_core::profile::mark("dispatch_received");
        }
        match &event {
            UiEvent::ClipboardSet(text) => {
                if let Err(error) =
                    self.clipboard
                        .set(text.clone(), self.last_input_serial, &self.qh)
                {
                    eprintln!("CLIPBOARD_ERROR {error}");
                }
                return false;
            }
            UiEvent::ClipboardRead => {
                let panel = self.processing_panel;
                let epoch = self.panel.epoch;
                let output = self
                    .active_output
                    .as_ref()
                    .zip(self.active_output_epoch)
                    .map(|(id, epoch)| (epoch, id.clone()));
                if let Some(sender) = self.event_sender.clone()
                    && let Err(error) = self.clipboard.get(move |result| match result {
                        Ok(text) => {
                            let event = UiEvent::ClipboardText(text);
                            let _ = sender.send(if panel {
                                UiEvent::Panel(epoch, Box::new(event))
                            } else if let Some((epoch, id)) = output {
                                UiEvent::Output(epoch, id, Box::new(event))
                            } else {
                                event
                            });
                        }
                        Err(e) => eprintln!("CLIPBOARD_ERROR {e}"),
                    })
                {
                    eprintln!("CLIPBOARD_ERROR {error}");
                }
                return false;
            }
            _ => {}
        }

        if let UiEvent::Remote(request) = &event
            && request.call.target == "bead"
        {
            if request.call.method == "clipboard-set" {
                let result = request
                    .call
                    .args
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or("clipboard-set needs text")
                    .and_then(|text| {
                        self.clipboard
                            .set(text.into(), self.last_input_serial, &self.qh)
                            .map_err(|_| "native clipboard set unavailable")
                    });
                let reply = match result {
                    Ok(()) => {
                        bead_services::ipc::Reply::ok(request.call.id, serde_json::Value::Null)
                    }
                    Err(e) => bead_services::ipc::Reply::error(request.call.id, "clipboard", e),
                };
                let _ = request.reply.send(reply);
                return false;
            }
            if request.call.method == "clipboard-get" {
                let copy = request.clone();
                let result = self.clipboard.get(move |result| {
                    let reply = match result {
                        Ok(text) => bead_services::ipc::Reply::ok(
                            copy.call.id,
                            serde_json::Value::String(text),
                        ),
                        Err(e) => bead_services::ipc::Reply::error(copy.call.id, "clipboard", e),
                    };
                    let _ = copy.reply.send(reply);
                });
                if let Err(e) = result {
                    let _ = request.reply.send(bead_services::ipc::Reply::error(
                        request.call.id,
                        "clipboard",
                        e,
                    ));
                }
                return false;
            }
            let reply = match request.call.method.as_str() {
                "ping" => {
                    bead_services::ipc::Reply::ok(request.call.id, serde_json::json!({"version":1}))
                }
                "regions" if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() => {
                    bead_services::ipc::Reply::ok(
                        request.call.id,
                        serde_json::json!({
                            "regions":self.runtime.as_ref().map(|r|r.input_regions().into_iter().map(|r|serde_json::json!({"id":r.id,"rect":[r.rect.x,r.rect.y,r.rect.w,r.rect.h],"cursor":r.cursor})).collect::<Vec<_>>()).unwrap_or_default(),
                            "offset":[self.scene.offset.0,self.scene.offset.1],"size":[self.scene.bounds.w,self.scene.bounds.h]
                        }),
                    )
                }
                "canvas-regions" if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() => {
                    bead_services::ipc::Reply::ok(
                        request.call.id,
                        serde_json::json!({
                            "canvases":self.canvases.iter().map(|((output,view),canvas)|serde_json::json!({
                                "output":output,"view":view,"interactive":canvas.interactive,
                                "offset":[canvas.source_offset.0,canvas.source_offset.1],
                                "regions":canvas.source.input_regions().into_iter().map(|region|{
                                    let rect=region.clip.map_or(region.rect,|clip|region.rect.intersect(clip));
                                    serde_json::json!({"id":region.id,"rect":[rect.x,rect.y,rect.w,rect.h],"cursor":region.cursor})
                                }).collect::<Vec<_>>()
                            })).collect::<Vec<_>>()
                        }),
                    )
                }
                "panel-regions" if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() => {
                    bead_services::ipc::Reply::ok(
                        request.call.id,
                        serde_json::json!({
                            "regions":self.panel.runtime.as_ref().map(|r|r.input_regions().into_iter().map(|r|serde_json::json!({"id":r.id,"rect":[r.rect.x,r.rect.y,r.rect.w,r.rect.h],"cursor":r.cursor})).collect::<Vec<_>>()).unwrap_or_default(),
                            "offset":self.panel.companion.as_ref().map(|c|[c.0.offset.0,c.0.offset.1]),
                            "size":self.panel.companion.as_ref().map(|c|[c.0.bounds.w,c.0.bounds.h])
                        }),
                    )
                }
                "overlay" => bead_services::ipc::Reply::ok(request.call.id, self.overlay_state()),
                "overlay-regions" if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() => {
                    bead_services::ipc::Reply::ok(request.call.id, self.overlay_regions())
                }
                "canvas-state" if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() => {
                    bead_services::ipc::Reply::ok(
                        request.call.id,
                        serde_json::json!({
                            "canvases": self.canvases.iter().map(|((output, view), canvas)| {
                                serde_json::json!({
                                    "output": output,
                                    "view": view,
                                    "epoch": canvas.epoch,
                                    "interactive": canvas.interactive,
                                    "configured": canvas.configured,
                                    "layer": canvas.layer.is_some(),
                                    "buffer_count": canvas.buffers.len(),
                                    "frame_pending": canvas.frame_pending,
                                    "dirty": canvas.dirty,
                                    "bounds": canvas.bounds.map(|r| [r.x, r.y, r.w, r.h]),
                                    "mapped_bounds": canvas.mapped_bounds.map(|r| [r.x, r.y, r.w, r.h]),
                                    "render_size": canvas.render_size,
                                    "viewport_size": canvas.viewport_size,
                                    "source_offset": canvas.source_offset,
                                    "scene_offset": canvas.scene.offset,
                                    "scene_bounds": [canvas.scene.bounds.x, canvas.scene.bounds.y, canvas.scene.bounds.w, canvas.scene.bounds.h],
                                    "opacity": canvas.scene.opacity,
                                    "primitive_count": canvas.scene.primitives.len(),
                                    "texts": canvas.scene.primitives.iter().filter_map(|primitive| match primitive {
                                        bead_render::Primitive::Text { text, .. } if !text.is_empty() => Some(text.clone()),
                                        _ => None,
                                    }).take(32).collect::<Vec<_>>(),
                                    "input": canvas.input,
                                    "regions": canvas.source.input_regions().iter().map(|region| serde_json::json!({
                                        "id": region.id,
                                        "rect": [region.rect.x, region.rect.y, region.rect.w, region.rect.h],
                                        "include_in_bounds": region.include_in_bounds,
                                    })).collect::<Vec<_>>(),
                                    "state": canvas.source.state_summary(),
                                })
                            }).collect::<Vec<_>>(),
                        }),
                    )
                }
                "state" => bead_services::ipc::Reply::ok(
                    request.call.id,
                    serde_json::json!({
                        "surfaces":self.surfaces.len(),"panel":self.panel.companion.is_some(),
                        "output_sessions":self.output_sessions.values().map(|session| serde_json::json!({
                            "output":session.id,"epoch":session.epoch,"serial":session.ui_serial,
                            "initialized":session.initialized
                        })).collect::<Vec<_>>()
                    }),
                ),
                _ => bead_services::ipc::Reply::error(
                    request.call.id,
                    "unavailable",
                    "native command not implemented",
                ),
            };
            let _ = request.reply.send(reply);
            return false;
        }

        if let UiEvent::Fatal(error) = event {
            if self.active_output.is_some() {
                eprintln!(
                    "OUTPUT_SESSION_FATAL output={} error={error}",
                    self.active_output.as_deref().unwrap_or("")
                );
                if let Some(runtime) = &mut self.runtime {
                    self.scene = runtime.error_scene(error);
                }
            } else {
                self.fail(error);
            }
            return false;
        }
        if matches!(&event, UiEvent::PanelDismissed) && self.panel.target {
            return false;
        }
        if let UiEvent::PanelSelected(view) = &event
            && self.panel.name.as_deref() != Some(view.as_str())
        {
            return false;
        }
        let Some(mut runtime) = self.runtime.take() else {
            return false;
        };
        let active_output = self.active_output.clone();
        runtime.scales(self.transaction_scales(self.processing_panel));
        let source_error = matches!(&event, UiEvent::Worker(packet) if packet.has_error());
        let reload = matches!(event, UiEvent::Reload)
            || matches!(&event,UiEvent::Worker(packet) if packet.is_reload());
        let started = Instant::now();
        if self.options.trace_state
            && let UiEvent::Backend(snapshot) = &event
        {
            bead_core::vprintln!(
                "UI_EVENT monotonic_ns={} title={}",
                monotonic_ns(),
                snapshot.focused_window().map_or("", |w| w.title.as_str())
            );
        }
        // Only the key's own event is a droppable repeat, not what it triggers (B0332).
        let staged = if self.repeating_key
            && matches!(&event, UiEvent::Command { .. } | UiEvent::Key { .. })
        {
            runtime.stage_repeat(event)
        } else {
            runtime.stage(event)
        };
        let staged = staged.and_then(|scene| {
            if let Some(scene) = &scene {
                let indices: Vec<_> = self
                    .surfaces
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| {
                        s.configured
                            && s.companion == self.processing_panel
                            && output_scope_matches(active_output.as_deref(), &s.output_name)
                    })
                    .map(|(i, _)| i)
                    .collect();
                for i in indices {
                    #[cfg(feature = "native-gl")]
                    let defer_gpu_for_reveal = {
                        let surface = &self.surfaces[i];
                        layer_motion_gl_surface_can_be_deferred(
                            self.options.renderer,
                            scene.motion.as_ref().is_some_and(|motion| motion.reveal),
                            scene.slide.is_some(),
                            surface.layer_motion.is_some()
                                && surface.native.is_none()
                                && !surface.layer_promoted,
                            super::rendering::reveal_contour_capable(
                                scene,
                                self.layer_motion_manager.as_ref(),
                            ),
                            self.options.background_blur || bead_core::animation::reduced_motion(),
                        )
                    };
                    #[cfg(all(feature = "wgpu", not(feature = "native-gl")))]
                    let defer_gpu_for_reveal = false;
                    #[cfg(any(feature = "native-gl", feature = "wgpu"))]
                    if !self.processing_panel
                        && self.renderer.wants_gpu()
                        && !defer_gpu_for_reveal
                        && let Err(error) = self.ensure_gpu(i)
                    {
                        if !self.options.auto_fallback {
                            return Err(error);
                        }
                        eprintln!("FALLBACK GPU unavailable during staging: {error}");
                        self.renderer = bead_render::renderer(RendererKind::Cpu)?;
                        for surface in &mut self.surfaces {
                            #[cfg(feature = "native-gl")]
                            {
                                drop(surface.gl.take());
                                surface.gl_prepared = false;
                                surface.gl_prepare_pending = false;
                            }
                            #[cfg(feature = "wgpu")]
                            drop(surface.gpu.take());
                        }
                        #[cfg(feature = "native-gl")]
                        {
                            self.release_all_wallpaper_runs();
                            self.gl = None;
                        }
                        #[cfg(feature = "wgpu")]
                        {
                            self.gpu = None;
                        }
                        self.options.renderer = RendererKind::Cpu;
                    }
                    if self.processing_panel
                        && self.panel.option_companion.as_ref().map(|(_, kind)| *kind)
                            == Some(RendererKind::FemtovgGl)
                        && !self.renderer.wants_gpu()
                    {
                        // Native content is accepted by the source actor; the
                        // temporary CPU renderer may only reuse an exact snapshot.
                        continue;
                    }
                    let surface = &self.surfaces[i];
                    let stages = install_stages(self.processing_panel);
                    let prepare = bead_core::profile::Busy::new(stages[0]);
                    self.renderer
                        .prepare_on_ui(scene, surface.scale120 as f32 / 120.)?;
                    drop(prepare);
                    #[cfg(feature = "native-gl")]
                    if let Some(gl) = &surface.gl {
                        let _upload = bead_core::profile::Busy::new(stages[1]);
                        let transport = self.gl.as_ref().ok_or("missing shared GL context")?;
                        let (w, h, _, _) =
                            buffer_dimensions(surface.width, surface.height, surface.scale120)?;
                        transport.activate(gl, w as u32, h as u32)?;
                        self.renderer
                            .stage_resources(bead_render::ResourceTarget::Gl {
                                display: &transport.display,
                                warm: &transport.warm,
                            })?;
                    }
                    #[cfg(feature = "wgpu")]
                    if let Some(gpu) = &surface.gpu {
                        let _upload = bead_core::profile::Busy::new(stages[1]);
                        let device = &self
                            .gpu
                            .as_ref()
                            .ok_or("missing shared GPU device")?
                            .context
                            .devices[gpu.dev_id];
                        self.renderer
                            .stage_resources(bead_render::ResourceTarget::Wgpu {
                                device: &device.device,
                                queue: &device.queue,
                            })?;
                    }
                }
            }
            runtime.validate()?;
            Ok(scene)
        });
        match staged {
            Ok(Some(scene)) => {
                if !runtime.commit() {
                    self.runtime = Some(runtime);
                    return false;
                }
                if self.processing_panel {
                    // Drawing owns interactivity, including its cached protocol
                    // state. A warm worker can commit while its panel is closed;
                    // a model publication must never reacquire keyboard focus.
                    // A text input makes an open panel outside-dismissable too.
                    if runtime.outside_dismiss()
                        && self.panel.dismiss.is_none()
                        && self.panel.target
                        && !self.panel.detached()
                        && self.panel.spec.as_ref().is_some_and(|spec| {
                            spec.keyboard_focus || runtime.surrounding_text().is_some()
                        })
                        && let Some(output) = self.panel.output.clone()
                    {
                        self.create_dismiss(&output);
                    }
                }
                if let Some(bridge) = &mut self.accessibility
                    && let Some(tree) = runtime.accessibility_tree()
                {
                    bridge.update(tree);
                }
                if self.options.trace_state {
                    bead_core::vprintln!("UI_STATE {}", runtime.state_summary());
                }
                self.ui_serial += 1;
                if self.processing_panel {
                    self.panel.ui_serial = self.ui_serial;
                    if let Some(open) = &mut self.panel.open
                        && !open.content
                    {
                        // B0415: the wait for fresh content, apart from drawing and presenting it.
                        open.resume_ms = open.requested.elapsed().as_secs_f64() * 1000.;
                        open.content = true;
                    }
                } else {
                    self.primary_ui_serial = self.ui_serial;
                }
                for surface in self.surfaces.iter_mut().filter(|s| {
                    s.companion == self.processing_panel
                        && output_scope_matches(active_output.as_deref(), &s.output_name)
                }) {
                    surface.ui_serial = self.ui_serial;
                }
                let reopening = self.scene.motion.as_ref().is_some_and(|m| !m.open)
                    && scene.motion.as_ref().is_some_and(|m| m.open);
                if reopening {
                    for surface in self.surfaces.iter_mut().filter(|s| {
                        s.companion == self.processing_panel
                            && output_scope_matches(active_output.as_deref(), &s.output_name)
                    }) {
                        surface.callbacks.invalidate();
                    }
                }
                self.scene = scene;
                if self.processing_panel && !self.panel.ready && !self.panel.resuming {
                    self.panel_content_ready();
                }
                if self.options.panel && (self.processing_panel || self.scene.motion.is_some()) {
                    let anchor = self
                        .scene
                        .motion
                        .as_ref()
                        .map(|motion| panels::content_anchor(motion.edge));
                    for surface in self.surfaces.iter().filter(|s| {
                        s.native.is_none()
                            && s.companion == self.processing_panel
                            && output_scope_matches(active_output.as_deref(), &s.output_name)
                    }) {
                        let placement_changed = if self.processing_panel {
                            self.position_panel_surface_with_origin(
                                &surface.layer,
                                &surface.output,
                                &self.scene,
                                runtime.tracks_origin(),
                            )
                        } else {
                            // Bar surfaces keep their own edge anchors; a sliding
                            // panel anchors to its edge at its content size.
                            anchor.filter(|_| !self.options.bar).is_some_and(|anchor| {
                                surface.layer.set(layer_role::LayerState {
                                    anchor,
                                    size: panels::content_extent(&self.scene),
                                    ..surface.layer.state()
                                })
                            })
                        };
                        if placement_changed {
                            surface.layer.commit();
                        }
                    }
                }
                if self.options.content_size {
                    let (width, height) = panels::content_extent(&self.scene);
                    if self.processing_panel {
                        self.panel.open_extent =
                            panels::open_extent(&self.scene, self.panel.open_extent);
                    }
                    for surface in self.surfaces.iter().filter(|s| {
                        s.native.is_none()
                            && s.companion == self.processing_panel
                            && output_scope_matches(active_output.as_deref(), &s.output_name)
                    }) {
                        if surface.layer.set_size(width, height) {
                            surface.layer.commit();
                        }
                    }
                }
                bead_core::vprintln!(
                    "UI_PLATFORM a11y_adapters={} ime_objects={} ui_channels={}",
                    usize::from(self.accessibility.is_some()),
                    usize::from(self.text_input.is_some()),
                    if self.accessibility.is_some() { 2 } else { 1 }
                );
                let (layers, images) = self.renderer.resource_counts();
                bead_core::vprintln!(
                    "UI_RESOURCES {} layers={} gpu_images={} surfaces={} output={}",
                    runtime.resource_counts(),
                    layers,
                    images,
                    self.surfaces.len(),
                    active_output.as_deref().unwrap_or("shared")
                );
                bead_core::vprintln!(
                    "UI_COMMIT generation={} reload={} prepare_ms={:.3} monotonic_ns={} update={} companion={} source_error={} output={} wallpaper_palette={}",
                    self.scene.resource_revision,
                    reload,
                    started.elapsed().as_secs_f64() * 1000.,
                    monotonic_ns(),
                    self.ui_serial,
                    self.processing_panel,
                    source_error,
                    self.active_output.as_deref().unwrap_or("shared"),
                    palette_commit
                );
            }
            Ok(None) => {
                if let Some(bridge) = &mut self.accessibility {
                    bridge.first(|| runtime.accessibility_tree());
                }
                self.runtime = Some(runtime);
                return false;
            }
            Err(error) => {
                if super::rendering::prepare_pending_images(error.as_ref(), runtime.as_mut())
                    .unwrap_or(false)
                {
                    self.runtime = Some(runtime);
                    return false;
                }
                eprintln!("UI_ERROR {error}");
                self.scene = runtime.error_scene(error.to_string());
            }
        }
        if let Some(motion) = &self.scene.motion {
            runtime.set_idle(!motion.open);
        }
        self.runtime = Some(runtime);
        if !self.processing_panel
            && self.scene.resource_revision > 0
            && self.panel.spec.as_ref().is_some_and(|s| s.initial_open)
        {
            if let Some(spec) = &mut self.panel.spec {
                spec.initial_open = false;
            }
            let output = self.invocation_output(None);
            if let Err(error) = self.open_panel(output.as_deref()) {
                eprintln!("PANEL_RESTORE_ERROR {error}");
            }
        }
        self.sync_ime();
        let qh = self.qh.clone();
        if !self.processing_panel {
            for i in 0..self.surfaces.len() {
                if output_scope_matches(active_output.as_deref(), &self.surfaces[i].output_name)
                    && (!self.surfaces[i].companion || self.panel.spec.is_none())
                {
                    self.draw(i, &qh);
                }
            }
        }
        true
    }
    /// The scales a transaction bakes for: the view's configured surfaces, or for a panel whose
    /// surface is not configured yet, its output's (B0390: its off-main fallback bakes the same),
    /// else (B0451) the scale its surface last had there.
    pub(super) fn transaction_scales(&self, panel: bool) -> Vec<f32> {
        let own = self.surfaces.iter().filter(|s| {
            s.configured
                && s.companion == panel
                && output_scope_matches(self.active_output.as_deref(), &s.output_name)
        });
        let on_panel_output =
            |output: &wl_output::WlOutput| panel && self.panel.output.as_ref() == Some(output);
        let bar = self
            .surfaces
            .iter()
            .filter(|s| !s.companion && on_panel_output(&s.output));
        let last = self
            .panel
            .scale
            .iter()
            .filter(|(output, _)| on_panel_output(output));
        bake_scales([
            own.map(|s| s.scale120).collect(),
            bar.map(|s| s.scale120).collect(),
            last.map(|(_, scale120)| *scale120).collect(),
        ])
    }

    pub(super) fn sync_ime(&mut self) {
        let Some(input) = &self.text_input else {
            return;
        };
        // The source keys on the IME's surface reach (B0539). A panel commit holds the bar's
        // runtime aside, and a slot can't see the resident panel (swap_panel moves only the
        // panel's surfaces): that target's own commit syncs it then.
        let source = match self.input_target_of(self.ime_surface.as_ref()) {
            None => return,
            Some(InputTarget::Slot(id)) => (self.slots.iter())
                .find(|g| g.id() == Some(id))
                .and_then(|g| g.source()),
            Some(InputTarget::Window) => self.window.as_ref().map(|w| w.source()),
            Some(InputTarget::Panel) if self.processing_panel => self.runtime.as_deref(),
            Some(InputTarget::Panel) => self.panel.runtime.as_deref(),
            Some(InputTarget::Bar) if self.processing_panel => return,
            Some(InputTarget::Bar) if self.options.primary_factory.is_some() => {
                let output = self.ime_surface.as_ref().and_then(|surface| {
                    self.surfaces
                        .iter()
                        .find(|s| s.wl_surface() == surface)
                        .map(|s| s.output_name.as_str())
                });
                if output == self.active_output.as_deref() {
                    self.runtime.as_deref()
                } else {
                    output
                        .and_then(|output| self.output_sessions.get(output))
                        .and_then(|session| session.source.as_deref())
                }
            }
            Some(InputTarget::Bar) => self.runtime.as_deref(),
        };
        let current = source.and_then(|r| r.surrounding_text());
        let sensitive = source.is_some_and(|r| r.sensitive_input());
        if current == self.ime_last && sensitive == self.ime_sensitive {
            return;
        }
        if let Some((text, cursor, anchor)) = &current {
            input.enable();
            if sensitive {
                input.set_content_type(
                    zwp_text_input_v3::ContentHint::SensitiveData
                        | zwp_text_input_v3::ContentHint::HiddenText,
                    zwp_text_input_v3::ContentPurpose::Password,
                );
            } else {
                input.set_content_type(
                    zwp_text_input_v3::ContentHint::None,
                    zwp_text_input_v3::ContentPurpose::Normal,
                );
            }
            let mut start = (*cursor as usize).saturating_sub(2000);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            let mut end = (start + 4000).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let cursor = (*cursor as usize).clamp(start, end) - start;
            let mut anchor = (*anchor as usize).clamp(start, end);
            while !text.is_char_boundary(anchor) {
                anchor -= 1;
            }
            input.set_surrounding_text(
                text[start..end].to_owned(),
                cursor as i32,
                (anchor - start) as i32,
            );
            input.set_cursor_rectangle(32, 32, 1, 24);
            input.commit();
        } else {
            input.disable();
            input.commit();
        }
        self.ime_last = current;
        self.ime_sensitive = sensitive;
    }
}

/// B0474: `MAIN_BUSY` names for installing a staged scene on the main thread: the renderer's
/// prepare (adopt the worker's frame, or build it here), then its GPU upload.
fn install_stages(panel: bool) -> [&'static str; 2] {
    if panel {
        ["panel_prepare", "panel_upload"]
    } else {
        ["ui_prepare", "ui_upload"]
    }
}

#[cfg(test)]
mod panel_event_routing_tests {
    use super::*;

    #[test]
    fn a_scene_install_names_its_prepare_and_upload_in_main_busy() {
        // B0474: a panel's install splits out of `panel_ui:<event>`, a bar's out of `ui:<event>`.
        assert_eq!(install_stages(true), ["panel_prepare", "panel_upload"]);
        assert_eq!(install_stages(false), ["ui_prepare", "ui_upload"]);
    }
    use std::collections::BTreeMap;

    #[test]
    fn a_panel_without_a_configured_surface_or_bar_bakes_at_its_last_surface_scale() {
        // B0451: closed, parked or reopening before its configure, the panel's scene still gets a
        // frame for the scale it draws at; a configured surface or a bar on its output comes first.
        assert_eq!(bake_scales([vec![], vec![], vec![180]]), [1.5]);
        assert_eq!(bake_scales([vec![], vec![240], vec![180]]), [2.]);
        assert_eq!(
            bake_scales([vec![180, 120, 180], vec![240], vec![]]),
            [1., 1.5]
        );
        assert_eq!(bake_scales([vec![], vec![], vec![]]), [1.]);
    }

    #[test]
    fn a_host_seed_bakes_a_fresh_panel_at_its_scale_until_a_configure_sets_one() {
        let bake = |last| {
            let tier = seeded_panel_scale(last, Some(180), &0u8)
                .map(|(_, s)| s)
                .into_iter()
                .collect();
            bake_scales([vec![], vec![], tier])
        };
        assert_eq!(bake(None), [1.5]);
        assert_eq!(bake(Some((0, 240))), [2.]);
        assert_eq!(seeded_panel_scale(None, None, &0u8), None);
    }

    #[test]
    fn panel_selection_keeps_its_output_unless_explicitly_overridden() {
        for (requested, expected) in [(None, "second"), (Some("first"), "first")] {
            let mut event = UiEvent::CompanionSelect {
                view: "calendar".into(),
                output: requested.map(str::to_owned),
                toggle: false,
                center: None,
                origin: None,
            };
            inherit_panel_output(&mut event, Some("second".into()));
            assert!(
                matches!(event, UiEvent::CompanionSelect { output: Some(ref name), .. } if name == expected)
            );
        }
    }

    #[test]
    fn companion_selection_from_panel_is_dispatched_by_the_host() {
        let event = UiEvent::CompanionSelect {
            view: "dashboard-media".into(),
            output: Some("fixture-output".into()),
            toggle: false,
            center: None,
            origin: None,
        };
        assert!(panel_event_belongs_to_host(&event));
        assert!(panel_event_belongs_to_host(&UiEvent::CanvasPrepare {
            view: "widgets-drag".into(),
            output: Some("fixture-output".into()),
            values: BTreeMap::new(),
            initial_bounds: None,
        }));
        assert!(panel_event_belongs_to_host(&UiEvent::PanelNavigated(
            "dashboard-weather".into()
        )));
        assert!(panel_event_belongs_to_host(&UiEvent::CompanionVisibility(
            true
        )));
        assert!(!panel_event_belongs_to_host(&UiEvent::CompanionVisibility(
            false
        )));
        assert!(!panel_event_belongs_to_host(&UiEvent::Reload));
        assert!(!panel_event_belongs_to_host(&UiEvent::Model(
            BTreeMap::new()
        )));
    }

    #[test]
    #[cfg(feature = "native-gl")]
    fn gl_surface_setup_is_deferred_only_for_supported_reveal_handoffs() {
        assert!(layer_motion_gl_surface_can_be_deferred(
            RendererKind::FemtovgGl,
            true,
            false,
            true,
            true,
            false,
        ));
        assert!(!layer_motion_gl_surface_can_be_deferred(
            RendererKind::Cpu,
            true,
            false,
            true,
            true,
            false,
        ));
        assert!(!layer_motion_gl_surface_can_be_deferred(
            RendererKind::FemtovgGl,
            true,
            true,
            true,
            true,
            false,
        ));
        assert!(!layer_motion_gl_surface_can_be_deferred(
            RendererKind::FemtovgGl,
            true,
            false,
            false,
            true,
            false,
        ));
        assert!(!layer_motion_gl_surface_can_be_deferred(
            RendererKind::FemtovgGl,
            true,
            false,
            true,
            false,
            false,
        ));
        assert!(!layer_motion_gl_surface_can_be_deferred(
            RendererKind::FemtovgGl,
            true,
            false,
            true,
            true,
            true,
        ));
    }
}
