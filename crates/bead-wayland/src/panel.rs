// SPDX-License-Identifier: MIT
//! Dynamic view ownership: only small durable state survives a closed/idle view.
use super::*;
/// A closed panel stays built for this long, so reopening it shows prepared content on its first frame.
const PANEL_KEEP_ALIVE: Duration = Duration::from_secs(120);
/// B0392: with a warm budget, a closed panel parks this long after its close settles, so a quick
/// reopen still takes the live path.
const PANEL_PARK_GRACE: Duration = Duration::from_secs(2);
/// B0518: a request that names a view outside the group in place.
const OUTSIDE_GROUP: &str = "panel view is outside this group";
fn panel_surface_missing_for_open(
    open: bool,
    mut mapped_companions: impl Iterator<Item = bool>,
) -> bool {
    open && !mapped_companions.any(|mapped| mapped)
}
/// B0517 (B0515): the 16 ms open kick redraws a panel surface only while this open has committed no
/// frame (`fresh`). One that has keeps its pending frame callback: the recommit dropped it for a
/// frame with no change.
/// B0528/B0535: whether a close does anything: a live panel that parks (a window, a lifted group), a
/// pearl, or a docked panel still open. A second close of a closing docked panel is a no-op.
fn close_acts(live: bool, parks: bool, detached: bool, target: bool) -> bool {
    live && (parks || detached || target)
}
/// B0581: SCTK acks each layer configure as it arrives, and a null attach makes the compositor
/// forget the ones it sent, so a configure still in flight (a close's keyboard release and catcher
/// teardown reconfigure every layer on the output) was acked against the reset role: a fatal
/// "wrong configure serial". A closed panel's surface first asks for a sync (`Some(false)`) and
/// unmaps on its answer (`Some(true)`), which follows them all; nothing once its close no longer
/// `stands` (reopened, closed again or already unmapped).
fn unmaps_now(answered: bool, stands: bool) -> Option<bool> {
    stands.then_some(answered)
}
/// B0581: a close undone before that answer replaces the idle controller a motion close kept at
/// its closed pose (`motion_end_drops_controller`), or a reopen drawn on the CPU would stay hidden
/// under it; one driving a motion again stays, and an unmapped surface's goes with the surface.
fn replaces_kept_controller(mapped: bool, idle: bool) -> bool {
    mapped && idle
}
fn open_kick(companion: bool, fresh: bool, callbacks: &mut policy::Callbacks) -> bool {
    let kick = companion && fresh;
    if kick {
        callbacks.invalidate();
    }
    kick
}
/// B0392: only with a warm budget may a closed docked panel's worker leave before its keep-alive
/// (to park); retained panels, pearls and app mode keep today's lifetimes.
fn parks_early(budget: usize, closed: bool, pearl: bool, app_mode: bool, retained: bool) -> bool {
    budget > 0 && closed && !pearl && !app_mode && !retained
}
fn should_stop_app_after_panel_release(
    app_mode: bool,
    parked: bool,
    pending: bool,
    another_panel_open: bool,
    lifetime_deferred: bool,
) -> bool {
    app_mode && !parked && !pending && !another_panel_open && !lifetime_deferred
}
/// B0390: an off-main fallback bake (panel epoch, close epoch) is shown only by the open that
/// started it, while that panel is targeted and before its worker's first scene, which wins.
pub(super) fn baked_fallback_current(
    started: (u64, u64),
    now: (u64, u64),
    target: bool,
    ready: bool,
) -> bool {
    started == now && target && !ready
}
/// A resuming panel or overlay that hears this restarts cold. B0553: an image budget refusal is
/// no failure: the resumed source keeps its warm state and the draw asks for the image again.
pub(super) fn rejects_resume(event: &UiEvent) -> bool {
    match event {
        UiEvent::Worker(packet) => packet.has_error() || packet.resume_failed(),
        UiEvent::Fatal(_) | UiEvent::WatchError(_) => true,
        UiEvent::ResourcesPrepared(Err(error)) => !worker::budget_refusal(error),
        _ => false,
    }
}
/// B0404: how much longer a baked fallback waits for the worker's first scene; `None` shows it now.
fn fallback_wait(delay_ms: Option<u32>, since_open: Duration) -> Option<Duration> {
    let wait = Duration::from_millis(delay_ms?.into()).checked_sub(since_open)?;
    (!wait.is_zero()).then_some(wait)
}

impl App {
    pub(super) fn notify_panel_owner(&self, event: UiEvent) {
        let Some(sender) = &self.event_sender else {
            return;
        };
        if let Some(epoch) = self.panel.canvas_owner {
            let notification = match &event {
                UiEvent::PanelSelected(view) => Some(UiEvent::PanelSelected(view.clone())),
                UiEvent::PanelDismissed => Some(UiEvent::PanelDismissed),
                UiEvent::PointerRegion(inside) => Some(UiEvent::PointerRegion(*inside)),
                _ => None,
            };
            if let Some(notification) = notification {
                let _ = sender.send(UiEvent::Canvas(epoch, Box::new(notification)));
            }
        }
        let event = if self.options.primary_factory.is_some() {
            let Some(output) = self
                .panel
                .output
                .as_ref()
                .map(|o| self.output_id(o))
                .or_else(|| self.active_output.clone())
            else {
                return;
            };
            let epoch = if self.active_output.as_ref() == Some(&output) {
                self.active_output_epoch
            } else {
                self.output_sessions.get(&output).map(|s| s.epoch)
            };
            let Some(epoch) = epoch else { return };
            UiEvent::Output(epoch, output, Box::new(event))
        } else {
            event
        };
        let _ = sender.send(event);
    }

    pub(super) fn primary_idle(&mut self, output: &wl_output::WlOutput, idle: bool) {
        let id = self.output_id(output);
        let source =
            if self.options.primary_factory.is_none() || self.active_output.as_ref() == Some(&id) {
                self.runtime.as_mut()
            } else {
                self.output_sessions
                    .get_mut(&id)
                    .and_then(|s| s.source.as_mut())
            };
        if let Some(source) = source {
            source.set_idle(idle);
        }
    }
    pub(super) fn view_event(&mut self, panel: bool, event: UiEvent) {
        self.flush_planes();
        if panel && self.panel.runtime.is_some() {
            self.panel_ui(event);
        } else if !panel && self.options.primary_factory.is_some() {
            let output = self.active_input_output.clone().or_else(|| {
                self.keyboard_surface.as_ref().and_then(|surface| {
                    self.surfaces
                        .iter()
                        .find(|s| s.wl_surface() == surface)
                        .map(|s| s.output_name.clone())
                })
            });
            if let Some(output) = output
                && let Some(session) = self.output_sessions.get(&output)
            {
                self.ui(UiEvent::Output(session.epoch, output, Box::new(event)));
            }
        } else {
            self.ui(event);
        }
    }
    /// B0194: the output a panel opens on, see [`panels::invocation_output`]. A pointer-driven
    /// `hover-open` has no compositor focus to consult: the pointer's output decides.
    pub(super) fn invocation_output(&self, requested: Option<&str>) -> Option<String> {
        let known: Vec<String> = self.output.outputs().map(|o| self.output_id(&o)).collect();
        let focused = self.options.focused_output.as_ref().and_then(|f| f());
        panels::invocation_output(
            &known,
            requested,
            self.active_output
                .as_deref()
                .or(self.options.panel_output.as_deref()),
            focused.as_deref(),
            self.active_input_output.as_deref(),
        )
    }
    pub(super) fn panel_command(&mut self, request: std::sync::Arc<Remote>) -> bool {
        let call = &request.call;
        if call.target != "bead.panel" {
            return false;
        }
        let result = match call.method.as_str() {
            "state" => {
                let mut value = serde_json::json!({"size":self.surfaces.iter().find(|s|s.companion && s.configured && s.width > 0 && s.height > 0).map(|s|[s.width,s.height]),"target_open":self.panel.target,"resident":self.panel.runtime.is_some(),"prepared":self.panel.ui_serial != 0 && self.panel.companion.as_ref().is_some_and(|c| !c.0.prepared.is_empty()),"surfaces":self.surfaces.iter().filter(|s|s.companion).count(),"keyboard_focus":self.panel.spec.as_ref().is_some_and(|spec| spec.keyboard_focus),"dismiss_active":pearls::desk::dismisses_outside(&self.panel),"hidden":self.hidden});
                if std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() {
                    value["stores"] = self
                        .panel
                        .runtime
                        .as_ref()
                        .and_then(|r| {
                            serde_json::from_str::<serde_json::Value>(&r.state_summary()).ok()
                        })
                        .unwrap_or_default();
                }
                if let Some(name) = &self.panel.name {
                    value["view"] = serde_json::Value::String(name.clone());
                }
                let groups = self.group_listing();
                if !groups.is_empty() {
                    value["groups"] = serde_json::Value::Array(groups);
                }
                if self.options.trace_state {
                    value["cache_bytes"] =
                        serde_json::to_value(bead_core::cache::report()).unwrap_or_default();
                    #[cfg(all(target_os = "linux", target_env = "gnu"))]
                    {
                        // SAFETY: read-only, by-value glibc allocator accounting.
                        let heap = unsafe { libc::mallinfo2() };
                        value["heap_bytes"] = serde_json::json!({
                            "live": heap.uordblks, "free": heap.fordblks,
                            "mapped": heap.hblkhd, "arena": heap.arena
                        });
                    }
                    value["prepare_regions"] = serde_json::json!(
                        self.runtime
                            .as_ref()
                            .map(|r| r
                                .input_regions()
                                .into_iter()
                                .filter(|r| r.prepare_panel)
                                .map(|r| [r.rect.x, r.rect.y, r.rect.w, r.rect.h])
                                .collect::<Vec<_>>())
                            .unwrap_or_default()
                    );
                    value["prepare_views"] = serde_json::json!(self.runtime.as_ref().map(|r| r.input_regions().into_iter().filter(|r| r.prepare_panel).map(|r| serde_json::json!({"id":r.id,"view":r.prepare_view,"center":r.prepare_center,"rect":[r.rect.x,r.rect.y,r.rect.w,r.rect.h]})).collect::<Vec<_>>()).unwrap_or_default());
                }
                if self.options.trace_state
                    || std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some()
                {
                    value["regions"] = serde_json::json!(
                        self.panel
                            .runtime
                            .as_ref()
                            .map(|r| r
                                .input_regions()
                                .iter()
                                .map(|r| [r.rect.x, r.rect.y, r.rect.w, r.rect.h])
                                .collect::<Vec<_>>())
                            .unwrap_or_default()
                    );
                    value["size"] = serde_json::json!(
                        self.surfaces
                            .iter()
                            .find(|s| s.companion && s.configured && s.width > 0 && s.height > 0)
                            .map(|s| [s.width, s.height])
                    );
                    if let Some(output) = self.panel.output.as_ref().or_else(|| {
                        self.surfaces
                            .iter()
                            .find(|surface| !surface.companion)
                            .map(|surface| &surface.output)
                    }) && let Some(size) =
                        self.output.info(output).and_then(|info| info.logical_size)
                    {
                        value["output_size"] = serde_json::json!([size.0, size.1]);
                        value["output"] = serde_json::Value::String(
                            self.output
                                .info(output)
                                .and_then(|info| info.name)
                                .unwrap_or_else(|| format!("output-{}", output.id().protocol_id())),
                        );
                        if let (Some((scene, _, _)), Some(positioner)) = (
                            self.panel.companion.as_ref(),
                            self.panel
                                .spec
                                .as_ref()
                                .and_then(|spec| spec.position.as_ref()),
                        ) {
                            let (x, y) = self.panel.anchor.map_or_else(
                                || positioner(scene, self.panel.center, size),
                                |anchor| panels::anchored_position(scene, anchor, size),
                            );
                            value["origin"] = serde_json::json!([x, y]);
                        }
                    }
                    if let Some((scene, _, _)) = &self.panel.companion
                        && let Some(motion) = &scene.motion
                    {
                        value["edge"] =
                            serde_json::json!(format!("{:?}", motion.edge).to_lowercase());
                    }
                    if let Some((scene, _, _)) = &self.panel.companion {
                        value["scene_bounds"] = serde_json::json!([
                            scene.bounds.x,
                            scene.bounds.y,
                            scene.bounds.w,
                            scene.bounds.h
                        ]);
                        if let Some(rect) = scene
                            .layers
                            .iter()
                            .find(|layer| layer.parent.is_none())
                            .map(|layer| {
                                [
                                    layer.bounds.x,
                                    layer.bounds.y,
                                    layer.bounds.w,
                                    layer.bounds.h,
                                ]
                            })
                        {
                            value["content_frame"] = serde_json::json!(rect);
                        }
                    }
                }
                Ok(value)
            }
            "hide" => {
                self.set_hidden(!self.hidden);
                Ok(serde_json::Value::Null)
            }
            "prepare" | "open" | "hover-open" | "toggle" => {
                let name = call.args.first().and_then(serde_json::Value::as_str);
                // B0547: this request decides for its group, which the show leaves alone.
                let mut held = Vec::new();
                if call.method != "prepare" {
                    held = self.hold_closed(name);
                    self.set_hidden(false);
                }
                let requested = call
                    .output
                    .as_deref()
                    .or_else(|| call.args.get(1).and_then(|v| v.as_str()));
                let pointer = self.active_input_output.clone();
                let resolved = self.invocation_output(
                    requested.or(pointer.as_deref().filter(|_| call.method == "hover-open")),
                );
                let output = resolved.as_deref();
                let center = call.args.get(1).and_then(|v| v.as_f64()).map(|v| v as f32);
                let unnamed =
                    self.options.panels.is_some() && !call.args.is_empty() && name.is_none();
                let result = if unnamed {
                    Err("panel view needs a string".into())
                } else if call.method == "prepare" {
                    self.request_panel_at(name, output, false, center)
                        .map(|()| serde_json::Value::Null)
                } else {
                    // B0518: a toggle reads the panel that serves the view (its app's group).
                    let method = call.method.as_str();
                    self.in_view(name, true, |app| {
                        app.requested_panel_differs(name).and_then(|changed| {
                            panels::validate_center(center)?;
                            if app.panel.windowed() && !changed {
                                return Ok(()); // B0521: the app is a window; its host focuses it
                            }
                            if method == "toggle" && app.panel.target && !changed {
                                app.validate_panel_output(output)?;
                                app.close_panel();
                                Ok(())
                            } else {
                                app.request_panel_at(name, output, true, center)?;
                                app.edge.parent_anchor = method == "hover-open";
                                app.panel_ui(UiEvent::PanelHover {
                                    opened: Some(method == "hover-open"),
                                    anchor: app.edge.anchor(&app.panel),
                                });
                                Ok(())
                            }
                        })
                    })
                    .unwrap_or_else(|| Err(OUTSIDE_GROUP.into()))
                    .map(|()| serde_json::Value::Null)
                };
                if result.is_err() {
                    self.reopen_groups(held); // a failed request decides nothing
                }
                result
            }
            "hover-enter" | "hover-leave" => {
                // The docked tab may hold the anchor too: the parent's leave must not drop it.
                self.edge.parent_anchor = call.method == "hover-enter";
                self.panel_ui(UiEvent::PanelHover {
                    opened: None,
                    anchor: self.edge.anchor(&self.panel),
                });
                Ok(serde_json::Value::Null)
            }
            "close" => {
                // B0518: `close <view>` of an app view closes only its group; anything else closes
                // the resident, as before.
                let view = call.args.first().and_then(serde_json::Value::as_str);
                match view.filter(|view| self.view_app(Some(view)).is_some()) {
                    Some(view) => {
                        drop(self.hold_closed(Some(view))); // B0547: it stays closed on show
                        self.in_view(Some(view), false, |app| app.close_panel());
                    }
                    None => self.close_panel(),
                }
                Ok(serde_json::Value::Null)
            }
            // B0048: detach the open docked panel; list, open, dock or close pearls.
            "detach" => self
                .resident_body_rect()
                .ok_or_else(|| "no open docked panel".to_string())
                .and_then(|rect| self.detach_resident(rect))
                .map(|id| serde_json::json!(id)),
            "pearls" => Ok(self.pearl_listing()),
            "pearls-reset" => {
                self.reset_pearls();
                Ok(serde_json::Value::Null)
            }
            "pearl-open" => {
                let view = call.args.first().and_then(serde_json::Value::as_str);
                let output = call.output.as_deref();
                self.set_hidden(false); // B0547: a layer pearl draws only on a shown shell
                view.ok_or_else(|| "pearl view needs a string".to_string())
                    .and_then(|view| self.open_pearl(view, output, None, None))
                    .map(|id| serde_json::json!(id))
            }
            // B0521: an app group's window form: `window|dock|form-toggle <view> [slide|lift [ms]]`.
            // `dock` with anything but an app view docks a pearl, as before.
            "window" | "form-toggle" | "dock"
                if call.method != "dock"
                    || (call.args.first().and_then(serde_json::Value::as_str))
                        .is_some_and(|view| self.view_app(Some(view)).is_some()) =>
            {
                let view = call.args.first().and_then(serde_json::Value::as_str);
                let held = self.hold_closed(view); // B0547: this request decides for its group
                self.set_hidden(false);
                let view = view.filter(|view| self.view_app(Some(view)).is_some());
                let settle = call.args.get(2).and_then(serde_json::Value::as_u64);
                let style = match call.args.get(1).and_then(serde_json::Value::as_str) {
                    None => Ok(self.options.form_style),
                    Some("slide") => Ok(FormStyle::Slide),
                    Some("lift") => Ok(FormStyle::Lift {
                        settle: Duration::from_millis(settle.unwrap_or(150)),
                    }),
                    Some(_) => Err("form style is slide or lift".to_string()),
                };
                let output = self.invocation_output(call.output.as_deref());
                let (method, create) = (call.method.as_str(), call.method != "dock");
                let result = match (view, style) {
                    (None, _) => Err("panel view has no app".into()),
                    (_, Err(error)) => Err(error),
                    (Some(view), Ok(style)) => self
                        .in_view(Some(view), create, |app| {
                            app.move_form(method, Some(view), output.as_deref(), style)
                        })
                        .unwrap_or_else(|| Err(pearls::groups::NOT_A_WINDOW.into()))
                        .map(|()| serde_json::Value::Null),
                };
                if result.is_err() {
                    self.reopen_groups(held); // a failed request decides nothing
                }
                result
            }
            "dock" | "pearl-close" => {
                let id = call
                    .args
                    .first()
                    .and_then(serde_json::Value::as_u64)
                    .map(|id| id as u32)
                    .or_else(|| self.last_pearl());
                match (id, call.method.as_str()) {
                    (Some(id), "dock") => self
                        .dock_pearl(id, call.output.as_deref())
                        .map(|()| serde_json::Value::Null),
                    (Some(id), _) => self.close_pearl(id).map(|()| serde_json::Value::Null),
                    (None, _) => Err("no pearl".into()),
                }
            }
            _ => Err("unknown panel method".into()),
        };
        let reply = match result {
            Ok(value) => bead_services::ipc::Reply::ok(call.id, value),
            Err(e) => bead_services::ipc::Reply::error(call.id, "panel", e),
        };
        let _ = request.reply.send(reply);
        true
    }
    pub(super) fn requested_panel_differs(&self, name: Option<&str>) -> Result<bool, String> {
        match &self.options.panels {
            Some(panels) => panels
                .resolve(name)
                .map(|(name, _)| self.panel.name.as_deref() != Some(name)),
            None => Ok(false),
        }
    }
    pub(super) fn validate_panel_output(&self, name: Option<&str>) -> Result<(), String> {
        if self.output.outputs().any(|output| {
            name.map_or_else(
                || {
                    self.options.app.is_some()
                        || self
                            .surfaces
                            .iter()
                            .any(|s| !s.companion && s.output == output)
                },
                |name| {
                    self.output
                        .info(&output)
                        .and_then(|info| info.name)
                        .as_deref()
                        == Some(name)
                },
            )
        }) {
            Ok(())
        } else {
            Err("panel output not available".into())
        }
    }
    // Resolve before retirement: an unknown view must leave the current one intact.
    fn select_panel(&mut self, name: Option<&str>) -> Result<Option<warm::Entry>, String> {
        let Some(panels) = &self.options.panels else {
            return Ok(None);
        };
        let (name, spec) = panels.resolve(name)?;
        if self.panel.name.as_deref() == Some(name) {
            return Ok(None);
        }
        if self.panel.announces_selection() {
            self.notify_panel_owner(UiEvent::PanelSelected(name.to_owned()));
        }
        let name = name.to_owned();
        let mut spec = spec.clone();
        spec.initial_open = false;
        // The target leaves the dormant budget before parking the retiring
        // source, so a one-entry budget can alternate two warm views.
        let warm = self.warm_sources.take(false, &name);
        if self.panel.runtime.is_some() {
            // B0392: a view switched away mid-close parks once its close is acknowledged.
            // One that never heard a close hears it in release_panel (B0405).
            if self.panel_parks_early()
                && self.panel.close_heard
                && let Some(retiring) = self.panel.name.clone()
                && let Some(source) = self.panel.runtime.take_if(|s| !s.dormant_ready())
            {
                let epoch = self.panel.epoch;
                let budget = self.options.warm_source_budget;
                self.warm_sources
                    .park_closing(false, retiring, epoch, source, budget);
                self.warm_sources
                    .set_extent(false, epoch, self.panel.open_extent);
                self.expire_closing_panel(epoch);
            }
            // B0409: an open view replaced by another retires as a closed one, so it hears its
            // close and parks once that is acknowledged (B0405) instead of retiring cold.
            self.panel.target = false;
            self.release_panel();
        }
        self.panel.spec = Some(spec);
        self.panel.name = Some(name);
        Ok(warm)
    }

    pub(super) fn panel_navigated(&mut self, name: String) {
        let Some(panels) = &self.options.panels else {
            return;
        };
        let Ok((resolved, spec)) = panels.resolve(Some(&name)) else {
            eprintln!("PANEL_NAVIGATION_ERROR view={name}");
            return;
        };
        let resolved = resolved.to_owned();
        let mut spec = spec.clone();
        spec.initial_open = false;
        self.cancel_prepared_native();
        self.panel.reserved_pearl_id = None;
        self.panel.prewarm_attempted = false;
        self.panel.name = Some(resolved.clone());
        self.panel.spec = Some(spec);
        self.notify_panel_owner(UiEvent::PanelNavigated(resolved));
    }
    pub(super) fn request_panel(
        &mut self,
        name: Option<&str>,
        output: Option<&str>,
        open: bool,
    ) -> Result<(), String> {
        self.request_panel_at(name, output, open, None)
    }
    pub(super) fn request_panel_at(
        &mut self,
        name: Option<&str>,
        output: Option<&str>,
        open: bool,
        center: Option<f32>,
    ) -> Result<(), String> {
        self.request_panel_anchored(name, output, open, center, None)
    }
    pub(super) fn request_panel_anchored(
        &mut self,
        name: Option<&str>,
        output: Option<&str>,
        open: bool,
        center: Option<f32>,
        anchor: Option<PanelAnchor>,
    ) -> Result<(), String> {
        // B0518: a view of an app runs in that app's group; it never replaces the resident.
        if !self.serves_view(name) {
            return self
                .in_view(name, true, |app| {
                    app.request_panel_anchored(name, output, open, center, anchor)
                })
                .unwrap_or_else(|| Err(OUTSIDE_GROUP.into()));
        }
        if anchor.is_some_and(|anchor| {
            ![anchor.rect.x, anchor.rect.y, anchor.rect.w, anchor.rect.h]
                .iter()
                .all(|n| n.is_finite() && n.abs() <= 1_000_000.)
                || anchor.rect.w <= 0.
                || anchor.rect.h <= 0.
        }) {
            return Err("invalid panel anchor".into());
        }
        panels::validate_center(center)?;
        if open
            && let Some((name, control)) = name.zip(self.options.control.as_ref())
            && !control.panel_allowed(name)
        {
            return Err(format!("panel {name} is disabled"));
        }
        if open {
            self.panel.ambient = false;
        }
        // IPC and keybindings use the same live trigger as pointer activation.
        // View names remain application-defined; no shell geometry lives here.
        let region = name.filter(|_| open || center.is_none()).and_then(|name| {
            let source = output
                .and_then(|id| {
                    self.output_sessions
                        .get(id)
                        .and_then(|session| session.source.as_ref())
                })
                .or(self.runtime.as_ref())?;
            source
                .input_regions()
                .into_iter()
                .find(|region| region.prepare_view.as_deref() == Some(name))
        });
        let pressed = center.is_some();
        let center = center.or_else(|| region.as_ref()?.prepare_center);
        let changed = self.requested_panel_differs(name)?;
        // Preparation never replaces a visible view or restarts an already warm one.
        if !open
            && !panels::preparation_allowed(
                self.panel.target,
                self.surfaces.iter().any(|surface| surface.companion),
                self.panel.runtime.is_some(),
                changed,
            )
        {
            return Ok(());
        }
        // B0346: the open is timed from here, before an old panel is released.
        let requested = Instant::now();
        // A missing output must fail before retiring the old worker/surface.
        self.validate_panel_output(output)?;
        let warm = self.select_panel(name)?;
        self.panel.center = center;
        self.panel.anchor = anchor;
        if let Some(panels) = &self.options.panels
            && let Ok((_, original)) = panels.resolve(name)
            && let Some(spec) = &mut self.panel.spec
        {
            spec.engages_decorations = anchor.is_none() && original.engages_decorations;
        }
        let started = self.start_panel_with_source(output, open, warm, requested);
        if open {
            self.panel.origin = self.trigger(region.map(|r| r.rect), pressed);
        }
        started
    }
    pub(super) fn open_panel(&mut self, output: Option<&str>) -> Result<(), String> {
        self.request_panel(None, output, true)
    }
    pub(super) fn prepare_panel(&mut self, output: Option<&str>) {
        self.prepare_named_panel(None, output, None);
    }
    pub(super) fn prepare_named_panel(
        &mut self,
        name: Option<&str>,
        output: Option<&str>,
        center: Option<f32>,
    ) {
        if self.panel.spec.is_none() {
            return;
        }
        if let Err(error) = self.request_panel_at(name, output, false, center) {
            eprintln!("PANEL_PREPARE_ERROR {error}");
        }
    }
    fn notify_panel_origin(&self, scene: &Scene, x: i32, y: i32, tracks_origin: bool) {
        if tracks_origin && let Some(sender) = &self.event_sender {
            let _ = sender.send(UiEvent::Panel(
                self.panel.epoch,
                Box::new(UiEvent::Model(std::collections::BTreeMap::from([
                    (
                        "bead.surface.x".into(),
                        bead_core::Value::Number(x as f64 + scene.offset.0 as f64),
                    ),
                    (
                        "bead.surface.y".into(),
                        bead_core::Value::Number(y as f64 + scene.offset.1 as f64),
                    ),
                ]))),
            ));
        }
    }
    pub(super) fn position_panel_surface(
        &self,
        layer: &layer_role::LayerRole,
        output: &wl_output::WlOutput,
        scene: &Scene,
    ) -> bool {
        if self.surfaces.iter().any(|surface| {
            surface.layer.wl_surface() == layer.wl_surface() && surface.layer_promoted
        }) {
            return false;
        }
        let source = if self.processing_panel {
            self.runtime.as_ref()
        } else {
            self.panel.runtime.as_ref()
        };
        let tracks_origin = source.is_some_and(|source| source.tracks_origin());
        self.position_panel_surface_with_origin(layer, output, scene, tracks_origin)
    }
    pub(super) fn position_panel_surface_with_origin(
        &self,
        layer: &layer_role::LayerRole,
        output: &wl_output::WlOutput,
        scene: &Scene,
        tracks_origin: bool,
    ) -> bool {
        let placement = if let Some(progress) =
            self.dock_transition_progress(self.started.elapsed().as_secs_f64())
            && progress < 1.
            && let Some(transition) = self.panel.dock_transition.as_ref()
        {
            let target = self.dock_target_body(output, scene);
            let rect = pearls::interpolate_dock_rect(transition.from, target, progress);
            let body = rendering::content_input_rect(scene).unwrap_or([0; 4]);
            let origin = self.output_origin(output);
            let output_size = self
                .output
                .info(output)
                .and_then(|info| info.logical_size)
                .unwrap_or((i32::MAX / 2, i32::MAX / 2));
            let (extent, (x, y)) = panels::dock_geometry(
                (body[0], body[1]),
                (
                    scene.bounds.w.ceil().max(1.) as u32,
                    (scene.bounds.y + scene.bounds.h + scene.offset.1)
                        .ceil()
                        .max(1.) as u32,
                ),
                output_size,
                (rect.x - origin.0, rect.y - origin.1),
                (target.x - origin.0, target.y - origin.1),
            );
            if !transition.started {
                layer.set_size(extent.0, extent.1);
            }
            if !transition.started {
                self.notify_panel_origin(scene, x, y, tracks_origin);
            }
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else if let Some(info) = self.panel.pearl.filter(|i| i.kind.floats()) {
            let (x, y) = self.pearl_margins(output, scene, info.rect);
            self.notify_panel_origin(scene, x, y, tracks_origin);
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else if let Some(anchor) = self.panel.anchor
            && let Some(size) = self.output.info(output).and_then(|info| info.logical_size)
        {
            let (x, y) = panels::anchored_position(scene, anchor, size);
            self.notify_panel_origin(scene, x, y, tracks_origin);
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else if let Some(position) = self.panel.spec.as_ref().and_then(|s| s.position.as_ref())
            && let Some(size) = self.output.info(output).and_then(|i| i.logical_size)
        {
            let (x, y) = position(scene, self.panel.center, size);
            self.notify_panel_origin(scene, x, y, tracks_origin);
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else {
            panels::placement(
                scene.motion.as_ref().map_or(self.options.edge, |m| m.edge),
                self.panel.center,
                panels::content_extent(scene),
                self.output.info(output).and_then(|i| i.logical_size),
            )
        };
        layer.set_placement(placement.0, placement.1)
    }

    fn dock_target_body(
        &self,
        output: &wl_output::WlOutput,
        scene: &Scene,
    ) -> bead_core::pearl::Rect {
        let body = rendering::content_input_rect(scene).unwrap_or([0; 4]);
        let output_info = self.output.info(output);
        let output_size = output_info
            .as_ref()
            .and_then(|info| info.logical_size)
            .unwrap_or((i32::MAX / 2, i32::MAX / 2));
        let (anchor, margins) = if let Some(anchor) = self.panel.anchor {
            let (x, y) = panels::anchored_position(scene, anchor, output_size);
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else if let Some((position, size)) = self
            .panel
            .spec
            .as_ref()
            .and_then(|spec| spec.position.as_ref())
            .zip(output_info.and_then(|info| info.logical_size))
        {
            let (x, y) = position(scene, self.panel.center, size);
            (Anchor::TOP | Anchor::LEFT, [y, 0, 0, x])
        } else {
            let width = scene.bounds.w.ceil().max(1.) as u32;
            let height = (scene.bounds.y + scene.bounds.h + scene.offset.1)
                .ceil()
                .max(1.) as u32;
            panels::placement(
                scene
                    .motion
                    .as_ref()
                    .map_or(self.options.edge, |motion| motion.edge),
                self.panel.center,
                (width, height),
                Some(output_size),
            )
        };
        let width = scene.bounds.w.ceil().max(1.) as i32;
        let height = (scene.bounds.y + scene.bounds.h + scene.offset.1)
            .ceil()
            .max(1.) as i32;
        let x = if anchor.contains(Anchor::LEFT) {
            margins[3]
        } else if anchor.contains(Anchor::RIGHT) {
            output_size.0 - width - margins[1]
        } else {
            (output_size.0 - width) / 2
        };
        let y = if anchor.contains(Anchor::TOP) {
            margins[0]
        } else if anchor.contains(Anchor::BOTTOM) {
            output_size.1 - height - margins[2]
        } else {
            (output_size.1 - height) / 2
        };
        let (ox, oy) = self.output_origin(output);
        bead_core::pearl::Rect::new(
            ox + f64::from(x + body[0]),
            oy + f64::from(y + body[1]),
            f64::from(body[2]),
            f64::from(body[3]),
        )
    }
    pub(super) fn start_panel(&mut self, output: Option<&str>, open: bool) -> Result<(), String> {
        self.start_panel_with_source(output, open, None, Instant::now())
    }
    fn start_panel_with_source(
        &mut self,
        output: Option<&str>,
        open: bool,
        warm: Option<warm::Entry>,
        requested: Instant,
    ) -> Result<(), String> {
        bead_core::profile::mark("panel_admission");
        let _busy = bead_core::profile::Busy::new("start_panel");
        let traced = bead_core::profile::frame_trace().then(|| {
            (
                monotonic_ns(),
                bead_core::profile::thread_cpu_ns(),
                self.panel.runtime.is_some(),
            )
        });
        let result = self.start_panel_inner(output, open, warm, requested);
        if result.is_err() {
            pearls::desk::drop_failed_open(&mut self.panel); // B0540
        }
        if let Some((wall, cpu, retained)) = traced {
            bead_core::profile::trace("start_panel", || {
                format!(
                    "name={} open={open} retained={retained} wall_ms={:.3} cpu_ms={:.3} ok={}",
                    self.panel.name.as_deref().unwrap_or("-"),
                    monotonic_ns().saturating_sub(wall) as f64 / 1e6,
                    bead_core::profile::thread_cpu_ns().saturating_sub(cpu) as f64 / 1e6,
                    result.is_ok()
                )
            });
        }
        result
    }
    fn start_panel_inner(
        &mut self,
        output: Option<&str>,
        open: bool,
        warm: Option<warm::Entry>,
        requested: Instant,
    ) -> Result<(), String> {
        if open && self.panel.name.as_deref() == Some("wallpaper") {
            eprintln!(
                "WALLPAPER_OPEN_PANEL_START monotonic_ns={} retained_runtime={}",
                monotonic_ns(),
                self.panel.runtime.is_some()
            );
        }
        let mut spec = self
            .panel
            .spec
            .clone()
            .ok_or("dynamic panel not configured")?;
        let output = self
            .output
            .outputs()
            .find(|o| {
                output.map_or_else(
                    || {
                        self.options.app.is_some()
                            || self.surfaces.iter().any(|s| !s.companion && s.output == *o)
                    },
                    |name| self.output.info(o).and_then(|i| i.name).as_deref() == Some(name),
                )
            })
            .ok_or("panel output not available")?;
        let mut fallback_ready = false;
        if let Some(factory) = &spec.fallback_factory {
            let viewport = self
                .output
                .info(&output)
                .and_then(|info| info.logical_size)
                .filter(|(width, height)| *width > 0 && *height > 0)
                .map(|(width, height)| (width as u32, height as u32))
                .unwrap_or((
                    spec.fallback.bounds.w.ceil() as u32,
                    spec.fallback.bounds.h.ceil() as u32,
                ));
            if let Some(fallback) = factory(viewport) {
                spec.fallback = fallback;
                fallback_ready = true;
                self.panel.spec = Some(spec.clone());
            }
            bead_core::vprintln!(
                "PANEL_FALLBACK ready={} viewport={}x{}",
                fallback_ready,
                viewport.0,
                viewport.1
            );
        }
        self.panel.next_close(&mut self.epoch_seq);
        self.panel.target = open;
        self.panel.handover.request();
        if open && spec.keyboard_focus && !self.panel.detached() {
            let key = self.focus_key();
            self.desk.focus.push(key, output.clone()); // B0519: an opened panel takes the keyboard
        }
        self.panel.frame_until = None;
        self.panel.slide_reported = None;
        self.panel.open = open.then(|| protocols::PanelOpen {
            epoch: self.panel.close_epoch,
            requested,
            cold: self.panel.runtime.is_none() && warm.is_none(),
            name: self.panel.name.clone().unwrap_or_else(|| "-".into()),
            content: false,
            resume_ms: 0.,
            first_frame_seen: false,
            content_committed: false,
        });
        if open {
            self.panel.gpu_suspended = false;
            // B0338: PANEL_GPU_SUSPENDED's gl_texture_peak covers this open.
            if let Some((_, renderer, _)) = self.panel.companion.as_mut() {
                renderer.take_texture_peak();
            }
            #[cfg(feature = "native-gl")]
            self.prepare_panel_gl().map_err(|error| error.to_string())?;
        }
        if let Some(m) = spec.fallback.motion.as_ref().filter(|m| m.reveal) {
            let now = self.started.elapsed().as_secs_f64();
            let (duration, curve) = m.transition(open);
            // The reveal holds its first pose until the first frame that shows it is committed.
            self.panel
                .animations
                .open_to(&m.id, open, now, duration, curve);
            bead_core::profile::mark("reveal_admitted");
        }
        self.edges_panel_changed(false);
        let window = self.panel.windowed();
        if let Some(source) = &mut self.panel.runtime {
            source.panel_center(self.panel.center);
            source.panel_anchor(self.panel.anchor);
            source.panel_form(window); // B0534
        }
        if open {
            self.primary_idle(&output, false);
        }
        if self.panel.runtime.is_some() {
            if self.panel.output.as_ref() != Some(&output)
                || ((spec.keyboard_focus && !self.panel.detached()) != self.panel.dismiss.is_some())
                // A retained panel whose layer role was unmapped at close is
                // still present in `surfaces`, but cannot accept buffers until
                // it receives a new configure. Recreate that role on reopen so
                // the first visible frame is mapped and presented.
                || panel_surface_missing_for_open(
                    open,
                    self.surfaces
                        .iter()
                        .filter(|surface| surface.companion)
                        .map(|surface| !surface.panel_unmapped),
                )
            {
                drop(self.panel.dismiss.take());
                self.lip_tab_detach();
                self.surfaces.retain(|s| !s.companion);
                self.panel.output = Some(output.clone());
                if spec.keyboard_focus && !self.panel.detached() {
                    self.create_dismiss(&output);
                }
                let qh = self.qh.clone();
                self.add_output(&qh, output.clone());
            }
            if let Some((scene, _, _)) = &self.panel.companion {
                for surface in self.surfaces.iter().filter(|s| s.companion) {
                    self.position_panel_surface(&surface.layer, &surface.output, scene);
                    surface.commit();
                }
            }
            self.sync_all_decorations()?;
            if spec.retain_when_closed && open && self.panel.ready {
                for surface in self.surfaces.iter_mut().filter(|surface| surface.companion) {
                    surface.callbacks.invalidate();
                    // Visibility is a new presentation even when cached content keeps its update ID.
                    surface.presented_generation = None;
                }
            }
            let resume = self.options.warm_source_budget > 0
                && self
                    .panel
                    .runtime
                    .as_ref()
                    .is_some_and(|source| source.warm_retained_bytes().is_some());
            if resume {
                self.panel.resuming = true;
                if let Some((width, height)) =
                    self.output.info(&output).and_then(|info| info.logical_size)
                {
                    // B0534: a window lays out for its own size from its first transaction.
                    let size = (width.max(1) as u32, height.max(1) as u32);
                    let (width, height) = pearls::groups::open_viewport(&self.panel, size);
                    self.panel.runtime.as_mut().unwrap().viewport(width, height);
                }
            }
            // A prepared panel opened before its worker's first scene shows its fallback first.
            if open
                && fallback_ready
                && !self.panel.ready
                && !self.panel.fallback_ready
                && !self.panel.resuming
            {
                self.bake_panel_fallback()?;
            }
            self.panel_ui(UiEvent::PanelVisibility(true));
            // A dead source was torn down by that event (B0345).
            if resume && let Some(source) = self.panel.runtime.as_mut() {
                source.resume().map_err(|error| error.to_string())?;
            }
            return Ok(());
        }
        if let Some(m) = &spec.fallback.motion
            && !m.reveal
        {
            self.animations.target(
                &m.id,
                0.,
                self.started.elapsed().as_secs_f64(),
                m.transition(false).0,
                m.transition(false).1,
            );
        }
        self.cancel_scroll(&scroll::Target::Panel(self.panel.epoch));
        let warm = warm.or_else(|| {
            self.panel
                .name
                .as_deref()
                .and_then(|name| self.warm_sources.take(false, name))
        });
        let reused = warm.is_some();
        // B0412: a warm view reopens at its last open size; a cold one at its fallback's.
        self.panel.open_extent = warm.as_ref().and_then(|entry| entry.extent);
        if reused && let Some(open) = &mut self.panel.open {
            open.cold = false;
        }
        self.panel.epoch = warm
            .as_ref()
            .map_or_else(|| self.next_epoch(), |entry| entry.epoch);
        let epoch = self.panel.epoch;
        self.panel.reload_pending = false;
        self.panel.ready = false;
        self.panel.resuming = reused;
        // B0390: a fallback shows once it is baked off the main thread (bake_panel_fallback).
        self.panel.fallback_ready = false;
        #[cfg(feature = "native-gl")]
        {
            self.panel.cpu_cached = false;
        }
        self.panel.output = Some(output.clone());
        self.panel.scale = crate::transactions::seeded_panel_scale(
            self.panel.scale.take(),
            self.options.panel_scale120,
            &output,
        );
        if open && spec.keyboard_focus && !self.panel.detached() {
            self.create_dismiss(&output);
        }
        self.panel.policy = Default::default();
        self.panel.option_companion = Some((spec.fallback.clone(), spec.renderer));
        self.panel.lazy_gl = true;
        let renderer_kind = RendererKind::Cpu;
        self.panel.companion = Some((
            spec.fallback.clone(),
            bead_render::renderer(renderer_kind).map_err(|e| e.to_string())?,
            renderer_kind,
        ));
        if open && fallback_ready && !reused {
            self.bake_panel_fallback()?;
        }
        #[cfg(feature = "native-gl")]
        if open {
            self.prepare_panel_gl().map_err(|error| error.to_string())?;
        }
        self.sync_all_decorations()?;
        let factory = spec.factory.clone();
        let label = format!("panel:{}", self.panel.name.as_deref().unwrap_or("-"));
        let mut source: Box<dyn SceneSource> =
            warm.map(|entry| entry.source).unwrap_or_else(|| {
                Box::new(
                    worker::Source::new(Box::new(move || factory(open)), spec.fallback.clone())
                        .with_label(label)
                        .with_image_policy(
                            if spec.renderer == bead_render::RendererKind::FemtovgGl {
                                bead_render::tree::ImagePolicy::UploadOnly
                            } else {
                                bead_render::tree::ImagePolicy::Dense
                            },
                        ),
                )
            });
        let sender = self
            .event_sender
            .clone()
            .ok_or("UI event channel unavailable")?;
        let notify = sender.clone();
        source.services(Box::new(move |event| {
            let _ = notify.send(UiEvent::Panel(epoch, Box::new(event)));
        }));
        source.frame_interval(self.output_frame_interval(&output));
        source.panel_center(self.panel.center);
        source.panel_anchor(self.panel.anchor);
        source.panel_form(self.panel.windowed()); // B0534
        source
            .watch(Box::new(move |result| {
                let event = match result {
                    Ok(()) => UiEvent::Reload,
                    Err(e) => UiEvent::WatchError(e),
                };
                let _ = sender.send(UiEvent::Panel(epoch, Box::new(event)));
            }))
            .map_err(|e| e.to_string())?;
        // Match the eventual content-sized surface before any Wayland allocation.
        let height = spec.fallback.bounds.y
            + spec.fallback.bounds.h
            + spec
                .fallback
                .slide
                .map_or(spec.fallback.offset.1, |s| s.open_y);
        // Content size is an output of layout, not its available-space input.
        // Reusing the surface size here feeds percentage limits back into layout.
        let viewport = self
            .output
            .info(&output)
            .and_then(|i| i.logical_size)
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map(|(w, h)| (w as u32, h as u32))
            .unwrap_or((
                spec.fallback.bounds.w.ceil() as u32,
                height.ceil().max(1.) as u32,
            ));
        let viewport = pearls::groups::open_viewport(&self.panel, viewport); // B0534
        source.viewport(viewport.0, viewport.1);
        self.panel.ui_serial = 0;
        self.panel.runtime = Some(source);
        self.panel.close_heard = false;
        let qh = self.qh.clone();
        if open {
            self.add_output(&qh, output);
        }
        let palette = if let Some(waiting) = &mut self.wallpaper_palette_outputs {
            // A panel opened/replaced during preparation joins the current fence.
            waiting.join_panel(epoch);
            Some(waiting.palette.clone())
        } else {
            self.wallpaper_palette.clone()
        };
        if let Some(palette) = palette {
            self.panel_ui(UiEvent::WallpaperPalette(palette.clone()));
            if !self
                .panel
                .runtime
                .as_ref()
                .is_some_and(|source| source.wallpaper_palette_pending())
            {
                self.wallpaper_panel_palette_settled(epoch, &palette, true);
            }
        }
        if reused {
            self.panel_ui(UiEvent::PanelVisibility(open));
            // The resume packet alone releases the first-frame fence. Palette
            // and service transactions queued ahead of it stay invisible.
            if let Some(source) = self.panel.runtime.as_mut() {
                source.resume().map_err(|error| error.to_string())?;
            }
        } else {
            self.panel_ui(UiEvent::Reload);
        }
        if !open && self.options.app_parked {
            // B0512: a parked app's prepared panel stays built until it opens; no release timer.
            println!("PANEL_PREPARE epoch={epoch} timeout_ms=0");
            return Ok(());
        }
        if !open {
            self.loop_handle
                .insert_source(
                    Timer::from_duration(Duration::from_secs(2)),
                    move |_, _, app| {
                        app.with_epoch(epoch, |app| {
                            if !app.panel.target {
                                app.release_panel();
                            }
                        });
                        TimeoutAction::Drop
                    },
                )
                .map_err(|e| e.to_string())?;
            println!("PANEL_PREPARE epoch={epoch} timeout_ms=2000");
            return Ok(());
        }
        let frame_epoch = self.panel.epoch;
        let kick = self.qh.clone();
        self.loop_handle
            .insert_source(
                Timer::from_duration(Duration::from_millis(16)),
                move |_, _, app| {
                    app.with_epoch(frame_epoch, |app| {
                        let fresh = app.panel.handover.fresh();
                        let indices: Vec<_> = (app.surfaces.iter_mut().enumerate())
                            .filter_map(|(i, s)| {
                                open_kick(s.companion, fresh, &mut s.callbacks).then_some(i)
                            })
                            .collect();
                        for i in indices {
                            app.draw(i, &kick);
                        }
                    });
                    TimeoutAction::Drop
                },
            )
            .map_err(|e| e.to_string())?;
        println!("PANEL_OPEN epoch={epoch}");
        Ok(())
    }
    pub(super) fn panel_ui(&mut self, event: UiEvent) {
        if self.panel.resuming && rejects_resume(&event) {
            let output = self
                .panel
                .output
                .as_ref()
                .and_then(|output| self.output.info(output))
                .and_then(|info| info.name);
            let open = self.panel.target;
            // A rejected resume must never expose the source's old current scene.
            drop(self.panel.runtime.take());
            self.release_panel();
            if let Err(error) = self.start_panel(output.as_deref(), open) {
                self.fail(error);
            }
            return;
        }
        // B0345: a dead worker never sends another scene or mirror, so its open panel and
        // dismiss catcher would swallow input forever. Tear down without asking it anything.
        if self.panel.runtime.as_ref().is_some_and(|r| !r.alive()) {
            let error = match &event {
                UiEvent::Worker(packet) => packet.error(),
                UiEvent::Fatal(error) => Some(error.as_str()),
                _ => None,
            };
            eprintln!(
                "PANEL_FAILED name={} error={}",
                self.panel.name.as_deref().unwrap_or("-"),
                error.unwrap_or("dead")
            );
            // Taken first, so release_panel cannot park it as a warm source.
            drop(self.panel.runtime.take());
            if self.panel.target && !self.panel.detached() {
                if !self.panel.docked() {
                    self.notify_panel_owner(UiEvent::PanelDismissed);
                }
                self.panel.target = false;
                self.edges_panel_changed(true);
            }
            self.release_panel();
            return;
        }
        if matches!(&event, UiEvent::Worker(packet) if packet.resumed()) {
            self.panel.resuming = false;
        }
        let closing_event = matches!(&event, UiEvent::PanelVisibility(false));
        let _busy = bead_core::profile::Busy::named(|| {
            format!("panel_ui:{}", bead_core::profile::variant_name(&event)).into()
        });
        if self.panel.runtime.is_none() || self.panel.companion.is_none() {
            return;
        }
        if let UiEvent::PanelVisibility(open) = &event {
            self.panel.close_heard = !open;
        }
        let (bar, panel, content, kind, keyboard) = (
            self.options.bar,
            self.options.panel,
            self.options.content_size,
            self.options.renderer,
            self.options.keyboard_focus,
        );
        std::mem::swap(&mut self.runtime, &mut self.panel.runtime);
        {
            let (scene, renderer, effective) = self.panel.companion.as_mut().unwrap();
            std::mem::swap(&mut self.scene, scene);
            std::mem::swap(&mut self.renderer, renderer);
            self.options.renderer = *effective;
        }
        let force_draw = matches!(
            &event,
            UiEvent::Relayout | UiEvent::PanelVisibility(_) | UiEvent::ResourcesPrepared(Ok(()))
        );
        self.processing_panel = true;
        self.options.bar = false;
        self.options.panel = true;
        self.options.content_size = true;
        self.options.keyboard_focus = self.panel.spec.as_ref().is_some_and(|s| s.keyboard_focus);
        let changed = self.ui_inner(event);
        self.options.bar = bar;
        self.options.panel = panel;
        self.options.content_size = content;
        self.options.renderer = kind;
        self.options.keyboard_focus = keyboard;
        self.processing_panel = false;
        std::mem::swap(&mut self.runtime, &mut self.panel.runtime);
        {
            let (scene, renderer, _) = self.panel.companion.as_mut().unwrap();
            std::mem::swap(&mut self.scene, scene);
            std::mem::swap(&mut self.renderer, renderer);
        }
        if !self.panel.detached() {
            self.settle_edge_exit();
        }
        if self.panel.resuming || (!changed && !force_draw) {
            return;
        }
        if changed
            && !closing_event
            && !self.panel.target
            && self
                .panel
                .spec
                .as_ref()
                .is_some_and(|spec| spec.retain_when_closed)
            && self.panel_snapshot_ready()
            && let Err(error) = self.start_panel_snapshot()
        {
            self.fail(error);
        }
        if changed && self.sync_native_pearl_scene() {
            if self.surfaces.iter().any(|s| s.handoff.is_some()) {
                self.place_native_pearl(true);
            }
            self.schedule_pearl_save();
        }
        let qh = self.qh.clone();
        let indices: Vec<_> = self
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.companion)
            .map(|(i, _)| i)
            .collect();
        for i in indices {
            self.draw(i, &qh);
        }
    }
    /// The first real scene of a panel has arrived: its reveal restarts from closed, never from a blank fallback's pose (unless a same-id fallback motion is already drawing).
    pub(super) fn panel_content_ready(&mut self) {
        bead_core::profile::trace("panel_content_ready", String::new);
        self.panel.ready = true;
        let reveal = self
            .panel
            .spec
            .as_ref()
            .and_then(|spec| spec.fallback.motion.as_ref())
            .filter(|m| m.reveal)
            .map(|m| (m.id.clone(), m.transition(self.panel.target)));
        // B0498: a fallback motion with the content's id that has drawn a frame keeps its clock and
        // progress (`open_to` to the same end keeps it): the content continues the slide, no replay.
        let kept = reveal.as_ref().is_some_and(|(id, _)| {
            self.panel.animations.drawn(id)
                && self.scene.motion.as_ref().is_some_and(|m| m.id == *id)
        });
        if !kept {
            self.panel.animations = Default::default();
        }
        if let Some((id, (duration, curve))) = reveal {
            let now = self.started.elapsed().as_secs_f64();
            self.panel
                .animations
                .open_to(&id, self.panel.target, now, duration, curve);
        }
    }
    /// B0390: one short-lived thread bakes the companion's fallback as the panel's worker would
    /// (same scales and presenter policy), so its first draw adopts the rasters instead of
    /// building them on the main thread. The worker's first scene, if sooner, replaces it.
    fn bake_panel_fallback(&self) -> Result<(), String> {
        let Some((scene, _, _)) = &self.panel.companion else {
            return Ok(());
        };
        let scene = scene.clone();
        let scales = self.transaction_scales(true);
        // B0336: a CPU presenter needs Dense rasters. A GL spec whose transport is ready promotes
        // at once (and adopts any frame), so it takes the worker's configured policy.
        #[cfg(feature = "native-gl")]
        let gl = self.gl.is_some()
            && self.panel.option_companion.as_ref().map(|(_, kind)| *kind)
                == Some(RendererKind::FemtovgGl);
        #[cfg(not(feature = "native-gl"))]
        let gl = false;
        let policy = if gl {
            bead_render::tree::ImagePolicy::UploadOnly
        } else {
            bead_render::tree::ImagePolicy::Dense
        };
        let (token, started) = ((self.panel.epoch, self.panel.close_epoch), Instant::now());
        let (sender, receiver) = calloop::channel::channel();
        self.loop_handle
            .insert_source(receiver, move |event, _, app| {
                // B0540: into the panel it was baked for (a group is never in place out here).
                if let calloop::channel::Event::Msg(baked) = event {
                    app.with_epoch(token.0, |app| {
                        app.panel_fallback_baked(token, started, baked)
                    });
                }
            })
            .map_err(|error| error.to_string())?;
        std::thread::Builder::new()
            .name("bead-fallback-bake".into())
            .spawn(move || {
                let _span = bead_core::profile::Span::new("panel_fallback_bake");
                let _ = sender.send(worker::bake_fallback(scene, &scales, policy));
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }
    fn panel_fallback_baked(
        &mut self,
        token: (u64, u64),
        started: Instant,
        baked: Result<
            std::collections::BTreeMap<u32, std::sync::Arc<bead_render::tree::Frame>>,
            String,
        >,
    ) {
        let current = baked_fallback_current(
            token,
            (self.panel.epoch, self.panel.close_epoch),
            self.panel.target,
            self.panel.ready,
        );
        bead_core::vprintln!(
            "PANEL_FALLBACK_BAKED current={current} wall_ms={:.1} error={}",
            started.elapsed().as_secs_f64() * 1e3,
            baked.as_ref().err().map_or("-", String::as_str)
        );
        let (true, Ok(prepared), Some((scene, _, _))) =
            (current, baked, self.panel.companion.as_mut())
        else {
            return;
        };
        scene.prepared = prepared;
        // The bake started at the open. A worker scene that comes within the delay shows instead.
        if let Some(wait) = fallback_wait(self.options.panel_fallback_delay_ms, started.elapsed()) {
            let timer =
                self.loop_handle
                    .insert_source(Timer::from_duration(wait), move |_, _, app| {
                        app.with_epoch(token.0, |app| {
                            let now = (app.panel.epoch, app.panel.close_epoch);
                            if baked_fallback_current(token, now, app.panel.target, app.panel.ready)
                            {
                                app.show_panel_fallback();
                            }
                        });
                        TimeoutAction::Drop
                    });
            if let Err(error) = timer {
                self.fail(error);
            }
            return;
        }
        self.show_panel_fallback();
    }
    fn show_panel_fallback(&mut self) {
        self.panel.fallback_ready = true;
        if let Err(error) = self.sync_all_decorations() {
            self.fail(error);
            return;
        }
        let qh = self.qh.clone();
        let indices: Vec<_> = self
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.companion)
            .map(|(i, _)| i)
            .collect();
        for i in indices {
            self.draw(i, &qh);
        }
    }
    pub(super) fn close_panel(&mut self) {
        let _busy = bead_core::profile::Busy::new("close_panel");
        // B0521: a window or a lifted group parks warm, like a docked close.
        let parks = self.panel.windowed() || self.panel.lifted();
        // B0528: closing a docked panel that is already closing (or was never opened) is a no-op. A
        // second close (the view's own close after the host's, a pointer leave) re-sent its visibility,
        // so the panel redrew out of pace one frame into its close and the first move landed a refresh
        // late. Only a close that acts is traced (B0535).
        let (live, detached) = (self.panel.runtime.is_some(), self.panel.detached());
        if !close_acts(live, parks, detached, self.panel.target) {
            return;
        }
        bead_core::profile::trace("close_panel", || {
            format!("name={}", self.panel.name.as_deref().unwrap_or("-"))
        });
        if parks {
            return self.park_here();
        }
        // A pearl has no edge to slide back to: it simply goes.
        if self.panel.detached() {
            self.release_panel();
            return;
        }
        // Prepared native targets are created only when a docked drag starts;
        // closing the resident panel always retires that target and reservation.
        self.cancel_prepared_native();
        self.panel.reserved_pearl_id = None;
        self.panel.prewarm_attempted = false;
        if !self.panel.docked() {
            self.notify_panel_owner(UiEvent::PanelDismissed);
        }
        self.panel.target = false;
        self.panel.open = None;
        self.edges_panel_changed(true);
        // A retained panel keeps its catcher record: without it a reopen would recreate the
        // panel surface and its buffers.
        if !(self.panel.spec.as_ref()).is_some_and(|spec| spec.retain_when_closed) {
            drop(self.panel.dismiss.take());
        }
        // Release the seat before waiting for a worker/animation frame. Closed
        // workers remain alive and may publish new models during keep-alive.
        for surface in self.surfaces.iter_mut().filter(|s| s.companion) {
            surface
                .layer
                .set_keyboard_interactivity(KeyboardInteractivity::None);
            surface.keyboard_visible = Some(KeyboardInteractivity::None);
            match Region::new(&self.compositor) {
                Ok(empty) => {
                    surface
                        .wl_surface()
                        .set_input_region(Some(empty.wl_region()));
                    surface.input_visible = Some(false);
                }
                Err(error) => {
                    eprintln!("PANEL_INPUT_ERROR {error}");
                    surface.input_visible = None;
                }
            }
            surface.input_rect = None;
            surface.commit();
        }
        if let Err(error) = self.sync_all_decorations() {
            self.fail(error);
        }
        self.panel.next_close(&mut self.epoch_seq);
        let token = self.panel.close_epoch;
        if let Some((scene, _, _)) = &mut self.panel.companion
            && let Some(motion) = &mut scene.motion
        {
            motion.open = false;
        }
        // The panel's planes sync and settle first, so a parked worker's last bake is at rest.
        self.settle_scroll(&scroll::Target::Panel(self.panel.epoch));
        self.panel_ui(UiEvent::PanelVisibility(false));
        if self
            .panel
            .spec
            .as_ref()
            .is_some_and(|spec| spec.retain_when_closed)
        {
            let epoch = self.panel.epoch;
            if let Err(error) = self.loop_handle.insert_source(
                // Finish the retained-panel CPU snapshot before the two-second
                // post-close idle boundary; layer/view release keeps its own timer.
                Timer::from_duration(Duration::from_millis(1500)),
                move |_, _, app| {
                    let snapshot = |app: &mut App| {
                        if app.panel.target || app.panel.close_epoch != token {
                            return TimeoutAction::Drop;
                        }
                        if !app.panel_snapshot_ready() {
                            return TimeoutAction::ToDuration(Duration::from_millis(100));
                        }
                        bead_core::vprintln!(
                            "PANEL_SNAPSHOT_TRIGGER monotonic_ns={} epoch={} close_epoch={}",
                            monotonic_ns(),
                            epoch,
                            token
                        );
                        if let Err(error) = app.start_panel_snapshot() {
                            app.fail(error);
                        }
                        TimeoutAction::Drop
                    };
                    app.with_epoch(epoch, snapshot)
                        .unwrap_or(TimeoutAction::Drop)
                },
            ) {
                self.fail(error);
            }
            return;
        }
        if self.options.app_parked {
            return; // B0512: a parked app keeps its closed panel built, with nothing armed.
        }
        let qh = self.qh.clone();
        let epoch = self.panel.epoch;
        if let Err(e) = self.loop_handle.insert_source(
            Timer::from_duration(PANEL_KEEP_ALIVE),
            move |_, _, app| {
                app.with_epoch(epoch, |app| {
                    if !app.panel.target && app.panel.close_epoch == token {
                        app.release_panel();
                        for i in 0..app.surfaces.len() {
                            app.draw(i, &qh);
                        }
                    }
                });
                TimeoutAction::Drop
            },
        ) {
            self.fail(e);
        }
    }
    /// A closing source not acknowledged within PANEL_PARK_GRACE retires cold; (B0565) a prepare
    /// never shown (it has no surface) waits longer for its first packets.
    fn expire_closing_panel(&mut self, epoch: u64) {
        let shown = self.surfaces.iter().any(|s| s.companion);
        let cache: fn(&mut App) -> &mut warm::Cache = |app| &mut app.warm_sources;
        let handle = &self.loop_handle;
        if let Err(error) =
            warm::Cache::expire_closing(handle, epoch, shown, PANEL_PARK_GRACE, cache)
        {
            self.fail(error);
        }
    }
    fn panel_parks_early(&self) -> bool {
        parks_early(
            self.options.warm_source_budget,
            !self.panel.target,
            self.panel.detached(),
            self.options.app.is_some(),
            self.panel
                .spec
                .as_ref()
                .is_some_and(|spec| spec.retain_when_closed),
        ) && self.panel.name.is_some()
    }
    /// B0392: a settled close (its surface unmapped) parks the panel PANEL_PARK_GRACE later,
    /// once its worker is dormant and fits the budget; until then the keep-alive still applies.
    /// B0456: tell the resident source its slide completed, once per slide.
    pub(super) fn panel_slide_finished(&mut self, open: bool) {
        if let Some(source) = self.panel.runtime.as_deref_mut() {
            report_slide(&mut self.panel.slide_reported, open, |o| {
                source.slide_finished(o)
            });
        }
    }
    /// A closed panel's surface `i` unmaps once its close motion has ended, or at once under a
    /// shell hide, which draws none (B0540): the tab goes first, then the park grace starts.
    /// B0581: the null attach waits for the answer to a sync sent after the tab (`unmaps_now`).
    pub(super) fn unmap_closed_panel(&mut self, i: usize) {
        // The edge lip redraws before the tab goes with its parent.
        self.lip_tab_detach();
        let surface = self.surfaces[i].wl_surface().clone();
        self.unmap_closed_after(&UnmapBarrier(surface, self.panel.close_epoch), false);
    }
    fn unmap_closed_after(&mut self, barrier: &UnmapBarrier, answered: bool) {
        let surface = |s: &Surface| *s.wl_surface() == barrier.0;
        let Some(i) = self.surfaces.iter().position(surface) else {
            return;
        };
        let stands = !self.panel.target && self.panel.close_epoch == barrier.1;
        match unmaps_now(answered, stands && !self.surfaces[i].panel_unmapped) {
            Some(true) => {}
            Some(false) => {
                self.conn.display().sync(&self.qh, barrier.clone());
                return;
            }
            None => {
                let s = &mut self.surfaces[i];
                let kept = s.layer_motion.as_ref();
                let idle = kept.is_some_and(|m| !m.has_active_serial());
                if replaces_kept_controller(!s.panel_unmapped, idle && !s.layer_motion_active) {
                    drop(s.layer_motion.take());
                    let manager = self.layer_motion_manager.as_ref();
                    s.layer_motion = manager.map(|m| m.create(s.layer.wl_surface(), &self.qh));
                }
                return;
            }
        }
        let output = self.surfaces[i].output_name.clone();
        let s = &mut self.surfaces[i];
        s.unmap_layer();
        s.panel_unmapped = true;
        eprintln!(
            "PANEL_SURFACE_UNMAPPED output={output} close_epoch={}",
            self.panel.close_epoch
        );
        self.panel_close_settled();
    }
    pub(super) fn panel_close_settled(&mut self) {
        self.panel_slide_finished(false);
        if !self.panel_parks_early()
            || !self
                .panel
                .runtime
                .as_ref()
                .is_some_and(|source| source.warm_retained_bytes().is_some())
        {
            return;
        }
        let (epoch, token) = (self.panel.epoch, self.panel.close_epoch);
        if let Err(error) = self.loop_handle.insert_source(
            Timer::from_duration(PANEL_PARK_GRACE),
            move |_, _, app| {
                let park = |app: &mut App| {
                    if app.panel.close_epoch != token || !app.panel_parks_early() {
                        return TimeoutAction::Drop;
                    }
                    let budget = app.options.warm_source_budget;
                    if !app
                        .panel
                        .name
                        .as_ref()
                        .zip(app.panel.runtime.as_ref())
                        .is_some_and(|(name, source)| {
                            warm::charge(source.as_ref(), name.len(), budget).is_some()
                        })
                    {
                        // A busy worker retries until it parks or its keep-alive releases it.
                        return TimeoutAction::ToDuration(PANEL_PARK_GRACE);
                    }
                    app.release_panel();
                    let qh = app.qh.clone();
                    for i in 0..app.surfaces.len() {
                        app.draw(i, &qh);
                    }
                    TimeoutAction::Drop
                };
                app.with_epoch(epoch, park).unwrap_or(TimeoutAction::Drop)
            },
        ) {
            self.fail(error);
        }
    }
    pub(super) fn release_panel(&mut self) {
        self.release_panel_inner(true);
    }
    /// A dock is already carrying a live pearl out of `slots`; the caller checks
    /// app lifetime again after the destination panel has been installed.
    pub(super) fn release_panel_for_handoff(&mut self) {
        self.release_panel_inner(false);
    }
    fn release_panel_inner(&mut self, check_app_lifetime: bool) {
        let _busy = bead_core::profile::Busy::new("release_panel");
        let traced = bead_core::profile::frame_trace()
            .then(|| (monotonic_ns(), bead_core::profile::thread_cpu_ns()));
        self.release_panel_body(check_app_lifetime);
        if let Some((wall, cpu)) = traced {
            bead_core::profile::trace("release_panel", || {
                format!(
                    "wall_ms={:.3} cpu_ms={:.3}",
                    monotonic_ns().saturating_sub(wall) as f64 / 1e6,
                    bead_core::profile::thread_cpu_ns().saturating_sub(cpu) as f64 / 1e6
                )
            });
        }
    }
    fn release_panel_body(&mut self, check_app_lifetime: bool) {
        if bead_core::profile::panel_frames() {
            // B0535: a panel that leaves while still shown (replaced by another view, a hide) has no
            // close motion; its last `PANEL_GEOM` would read open. Mark the end.
            let id = (self.panel.companion.as_ref())
                .and_then(|(scene, _, _)| scene.motion.as_ref().map(|m| m.id.clone()))
                .or_else(|| self.panel.name.clone())
                .unwrap_or_else(|| "-".into());
            for s in (self.surfaces.iter()).filter(|s| s.companion && s.shows_buffer()) {
                println!(
                    "PANEL_GEOM monotonic_ns={} surface={}/{id} kind=companion rect=- buffer=0x0 clip=- radius=- offset=- content=- progress=0.0000 dir=retired tab=- serial={} opacity=0.000 layer_motion=false origin=-",
                    monotonic_ns(),
                    s.output_name,
                    s.ui_serial
                );
            }
        }
        let closed = !self.panel.target;
        self.clear_promotion_pending();
        self.panel.cover = None;
        self.panel.dock_transition = None;
        self.cancel_prepared_native();
        self.panel.reserved_pearl_id = None;
        self.panel.prewarm_attempted = false;
        self.panel.gpu_suspended = false;
        self.panel.fallback_ready = false;
        #[cfg(feature = "native-gl")]
        {
            self.panel.gl_prewarm_error = None;
            self.panel.cpu_cached = false;
        }
        // Trace probes are weak: observing retirement must not extend raster lifetime.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let retired_images = self.options.trace_state.then(|| {
            self.panel
                .companion
                .as_ref()
                .into_iter()
                .flat_map(|(scene, _, _)| scene.prepared.values())
                .flat_map(|frame| &frame.items)
                .filter(|item| matches!(item.primitive, bead_render::Primitive::Image { .. }))
                .filter_map(|item| item.raster.as_ref())
                .map(|raster| std::sync::Arc::downgrade(&raster.pixels))
                .collect::<Vec<_>>()
        });
        // B0518: the bar idles once no group is open on the output either (a group's own release
        // is judged in `in_slot`).
        if self.panel.pearl.is_none()
            && let Some(output) = self.panel.output.clone()
            && self.open_groups_on(&output).next().is_none()
        {
            self.primary_idle(&output, true);
        }
        let retired_panel_epoch = self.panel.epoch;
        self.panel.target = false;
        self.panel.open = None;
        self.panel.ambient = false;
        self.panel.center = None;
        self.panel.anchor = None;
        self.cancel_scroll(&scroll::Target::Panel(self.panel.epoch));
        self.panel.epoch = self.next_epoch();
        drop(self.panel.dismiss.take());
        if let Some(source) = self.panel.runtime.take() {
            // Open releases cold-retire: only an acknowledged closed source may preserve
            // interaction state. Worker readiness fences its close (a view switch, B0409,
            // releases its open view as closed).
            // B0405: a prepared panel never shown hears its close first, so its leases drop.
            if check_app_lifetime
                && closed
                && !self.panel.detached()
                && self.options.app.is_none()
                && let Some(name) = self.panel.name.clone()
                && self.warm_sources.park_closed(
                    false,
                    name,
                    retired_panel_epoch,
                    source,
                    self.options.warm_source_budget,
                    self.panel.close_heard,
                )
            {
                self.expire_closing_panel(retired_panel_epoch);
            }
            self.warm_sources
                .set_extent(false, retired_panel_epoch, self.panel.open_extent);
        }
        self.panel.resuming = false;
        #[cfg(feature = "native-gl")]
        if let Err(error) = self.with_kept_gl_context(|app| drop(app.panel.companion.take())) {
            self.fail(error);
        }
        #[cfg(not(feature = "native-gl"))]
        drop(self.panel.companion.take());
        self.panel.animations = Default::default();
        self.panel.option_companion = None;
        if self.options.report.is_some() {
            self.report_surfaces.extend(
                self.surfaces
                    .iter()
                    .filter(|s| s.companion)
                    .map(report::surface),
            );
        }
        self.lip_tab_detach();
        self.surfaces.retain(|s| !s.companion);
        // The last companion update must not remain the active accessibility
        // tree after its worker and surface retire. Restore this output's
        // primary tree even when the bar has no pending visual update.
        let primary_tree = self.panel.output.as_ref().and_then(|output| {
            let id = self.output_id(output);
            let source = if self.options.primary_factory.is_none()
                || self.active_output.as_ref() == Some(&id)
            {
                self.runtime.as_ref()
            } else {
                self.output_sessions
                    .get(&id)
                    .and_then(|session| session.source.as_ref())
            };
            source.and_then(|source| source.accessibility_tree())
        });
        if let (Some(bridge), Some(tree)) = (&mut self.accessibility, primary_tree) {
            if self.options.trace_state {
                println!("PANEL_ACCESSIBILITY_RESTORED nodes={}", tree.nodes.len());
            }
            bridge.update(tree);
        }
        self.panel.output = None;
        self.panel.policy = Default::default();
        self.panel.release_timer = false;
        self.wallpaper_panel_released(retired_panel_epoch);
        self.release_unused_gpu();
        if self.options.primary_factory.is_none()
            && let Some(source) = &mut self.runtime
        {
            source.set_idle(true);
        }
        // Functional closed-idle reclamation, explicitly requested for Gate C; not a diagnostic.
        // B0392: with a warm budget the idle trim below does it; a switch reuses the freed heap.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if self.options.warm_source_budget == 0 {
            unsafe {
                libc::malloc_trim(0);
            }
        }
        // Accepted worker packets already queued on the UI channel may still
        // own retired rasters. Let that queue drain before the final trim.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        {
            // B0518: a released group leaves its slot, so nothing reuses its epoch.
            let (epoch, group) = (self.panel.epoch, self.panel.docked());
            if let Err(error) = self.loop_handle.insert_source(
                Timer::from_duration(Duration::from_millis(100)),
                move |_, _, app| {
                    if group
                        || (app.panel.epoch == epoch
                            && app.panel.runtime.is_none()
                            && !app.panel.target)
                    {
                        unsafe {
                            libc::malloc_trim(0);
                        }
                        println!("PANEL_IDLE_TRIM scheduled_delay_ms=100");
                        if let Some(images) = &retired_images {
                            let retained_bytes: usize = images
                                .iter()
                                .filter_map(std::sync::Weak::upgrade)
                                .map(|pixels| pixels.data().len())
                                .sum();
                            println!(
                                "PANEL_IMAGE_RELEASE image_rasters={} image_bytes={retained_bytes}",
                                images.len()
                            );
                            // A panel parked warm keeps its worker frame and rasters on purpose.
                            if app.options.warm_source_budget == 0 {
                                assert_eq!(retained_bytes, 0, "closed panel retained image pixels");
                            }
                        }
                    }
                    TimeoutAction::Drop
                },
            ) {
                self.fail(error);
            }
        }
        println!("PANEL_IDLE_RELEASED workers=0 rasters=0 shm=0");
        if check_app_lifetime {
            self.stop_app_if_idle();
        }
    }
    /// Shut the shared GL transport and the wgpu device down once no panel uses them.
    pub(super) fn release_unused_gpu(&mut self) {
        #[cfg(feature = "native-gl")]
        if !self.has_gl_surfaces()
            && let Some(gl) = self.gl.take()
            && let Err(e) = unsafe { gl.shutdown_exclusive() }
        {
            self.fail(e);
        }
        #[cfg(feature = "wgpu")]
        if !self.has_gpu_surfaces() {
            self.gpu = None;
        }
    }
    pub(super) fn stop_app_if_idle(&mut self) {
        let another_panel_open =
            self.panel.runtime.is_some() || self.slots.iter().any(|group| group.alive());
        if should_stop_app_after_panel_release(
            self.options.app.is_some(),
            self.options.app_parked,
            self.app_pending.is_some(),
            another_panel_open,
            self.app_lifetime_deferred,
        ) {
            self.signal.stop();
        }
    }
}

/// B0519: a panel that takes the keyboard may be dismissed by an outside press; the output's one
/// shared catcher (`pearls::desk`) acts on it while the panel is open.
pub(super) struct Dismiss {
    pub(super) output: wl_output::WlOutput,
}
impl App {
    pub(super) fn create_dismiss(&mut self, output: &wl_output::WlOutput) {
        let output = output.clone();
        self.panel.dismiss = Some(Dismiss { output });
    }
}

/// B0581: a closed panel's surface and the close epoch its unmap waits for (`unmaps_now`).
#[derive(Clone)]
pub(super) struct UnmapBarrier(wl_surface::WlSurface, u64);
impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, UnmapBarrier> for App {
    fn event(
        app: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        _: wayland_client::protocol::wl_callback::Event,
        barrier: &UnmapBarrier,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(id) = app.slot_of_surface(&barrier.0) {
            app.in_slot(id, |app| app.unmap_closed_after(barrier, true));
        } else {
            app.unmap_closed_after(barrier, true);
        }
    }
}

fn report_slide(reported: &mut Option<bool>, open: bool, report: impl FnOnce(bool)) {
    if reported.replace(open) != Some(open) {
        report(open);
    }
}

#[cfg(test)]
mod slide_finished_tests {
    use super::*;

    #[test]
    fn each_completed_slide_reports_once_and_a_reversal_only_its_last() {
        let (mut reported, mut seen) = (None, Vec::new());
        report_slide(&mut reported, true, |o| seen.push(o));
        report_slide(&mut reported, true, |o| seen.push(o));
        assert_eq!(seen, [true], "open reports once");
        // A close begins (the target flips, clearing the record) and completes.
        reported = None;
        report_slide(&mut reported, false, |o| seen.push(o));
        report_slide(&mut reported, false, |o| seen.push(o));
        assert_eq!(seen, [true, false], "close reports once");
        // An open reversed into a close mid-slide never completes: only the close reports.
        let mut seen = Vec::new();
        reported = None;
        report_slide(&mut reported, false, |o| seen.push(o));
        assert_eq!(seen, [false]);
    }
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    /// B0553: a real failure restarts a resuming panel cold; an image budget refusal keeps it.
    #[test]
    fn an_image_budget_refusal_keeps_a_resuming_panel() {
        let prepared = |error: &str| UiEvent::ResourcesPrepared(Err(error.into()));
        let refusal = prepared("retained cache byte budget exceeded");
        assert!(!rejects_resume(&refusal));
        assert!(rejects_resume(&prepared("invalid image")));
        assert!(rejects_resume(&UiEvent::Fatal("worker gone".into())));
        assert!(!rejects_resume(&UiEvent::ResourcesPrepared(Ok(()))));
    }

    #[test]
    fn app_stops_only_after_the_last_panel_lifetime_ends() {
        assert!(should_stop_app_after_panel_release(
            true, false, false, false, false
        ));
        assert!(!should_stop_app_after_panel_release(
            true, false, false, true, false
        ));
        assert!(!should_stop_app_after_panel_release(
            true, false, false, false, true
        ));
        assert!(!should_stop_app_after_panel_release(
            true, false, true, false, false
        ));
        assert!(!should_stop_app_after_panel_release(
            false, false, false, false, false
        ));
    }
    /// B0512: a parked app stays resident when its panel is released; only SIGTERM or a window close end it.
    #[test]
    fn a_parked_app_never_stops_on_a_panel_release() {
        assert!(!should_stop_app_after_panel_release(
            true, true, false, false, false
        ));
    }

    #[test]
    fn only_a_warm_budget_lets_a_closed_docked_panel_park_before_its_keep_alive() {
        assert!(parks_early(1, true, false, false, false));
        // Budget 0 keeps today's lifetimes: the 120 s keep-alive, and a cold switch.
        assert!(!parks_early(0, true, false, false, false));
        // Open replacements cold-retire; pearls, app mode and retained panels keep their own.
        assert!(!parks_early(1, false, false, false, false));
        assert!(!parks_early(1, true, true, false, false));
        assert!(!parks_early(1, true, false, true, false));
        assert!(!parks_early(1, true, false, false, true));
    }

    #[test]
    fn a_baked_fallback_is_installed_only_for_its_own_targeted_unready_open() {
        assert!(baked_fallback_current((3, 7), (3, 7), true, false));
        // Closed or reopened (close epoch) or replaced (panel epoch) since the bake started.
        assert!(!baked_fallback_current((3, 7), (3, 8), true, false));
        assert!(!baked_fallback_current((3, 7), (4, 7), true, false));
        // No longer targeted.
        assert!(!baked_fallback_current((3, 7), (3, 7), false, false));
        // The worker's first scene arrived first.
        assert!(!baked_fallback_current((3, 7), (3, 7), true, true));
    }

    #[test]
    fn a_fallback_delay_waits_only_for_what_is_left_of_it() {
        let ms = Duration::from_millis;
        assert_eq!(fallback_wait(None, ms(0)), None);
        assert_eq!(fallback_wait(Some(120), ms(30)), Some(ms(90)));
        // The bake took the whole delay: the fallback shows at once.
        assert_eq!(fallback_wait(Some(120), ms(120)), None);
        assert_eq!(fallback_wait(Some(120), ms(150)), None);
        assert_eq!(fallback_wait(Some(0), ms(0)), None);
    }

    #[test]
    fn unmapped_retained_panel_requires_a_fresh_surface_on_reopen() {
        assert!(panel_surface_missing_for_open(true, [false].into_iter()));
        assert!(panel_surface_missing_for_open(true, [].into_iter()));
        assert!(!panel_surface_missing_for_open(true, [true].into_iter()));
        assert!(!panel_surface_missing_for_open(false, [false].into_iter()));
    }
    #[test]
    fn a_second_close_of_a_closing_docked_panel_does_nothing() {
        assert!(
            close_acts(true, false, false, true),
            "an open docked panel closes"
        );
        assert!(
            !close_acts(true, false, false, false),
            "the second close is a no-op"
        );
        assert!(close_acts(true, true, false, false), "a window parks");
        assert!(close_acts(true, false, true, false), "a pearl goes");
        assert!(!close_acts(false, true, true, true), "no live panel");
    }
    /// B0581: every close path (Escape, the view's Close, a toggle, a shell hide) settles through
    /// `unmap_closed_panel`, so each acks the configures its close caused before the null attach.
    #[test]
    fn a_closed_panel_unmaps_only_on_the_answer_to_its_sync() {
        assert_eq!(
            unmaps_now(false, true),
            Some(false),
            "a settled close asks for a sync first: a configure may still be in flight"
        );
        assert_eq!(unmaps_now(true, true), Some(true), "its answer unmaps");
        assert_eq!(
            unmaps_now(true, false),
            None,
            "reopened, closed again or unmapped"
        );
        assert_eq!(unmaps_now(false, false), None);
    }
    /// B0581: a reopen before the sync's answer replaces the controller a motion close kept.
    #[test]
    fn a_reopen_before_the_unmap_answer_replaces_the_kept_controller() {
        assert!(replaces_kept_controller(true, true), "its pose goes");
        assert!(!replaces_kept_controller(true, false), "a motion stays");
        assert!(!replaces_kept_controller(false, true), "unmapped");
    }
    #[test]
    fn the_open_kick_skips_a_panel_that_already_drew_this_open() {
        let mut callbacks = policy::Callbacks::default();
        callbacks.request();
        assert!(!open_kick(true, false, &mut callbacks));
        assert!(
            callbacks.pending,
            "a panel that drew this open keeps its pending frame callback"
        );
        assert!(!open_kick(false, true, &mut callbacks));
        assert!(callbacks.pending);
        assert!(
            open_kick(true, true, &mut callbacks),
            "a panel that has not drawn this open is unstuck"
        );
        assert!(!callbacks.pending);
    }
}
