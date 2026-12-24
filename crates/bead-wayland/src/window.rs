// SPDX-License-Identifier: MIT
//! B0045: one on-demand xdg toplevel window hosting a product `SceneSource`.
//!
//! The framework knows nothing about the window's content: the product supplies a
//! factory (run on the script worker, like a panel), a model mapper for deep-link
//! arguments and the title/app id/size limits. Nothing is resident until the first
//! `bead.window open`; closing drops the source, renderer and every buffer.
use super::*;
use smithay_client_toolkit::shell::xdg::{
    XdgShell,
    window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
};
use std::sync::Arc;

pub type WindowFactory =
    Arc<dyn Fn(&[serde_json::Value]) -> Result<Box<dyn SceneSource>, String> + Send + Sync>;
/// Maps `open` arguments to a store patch, delivered to a window that is already open.
pub type WindowModel = Arc<
    dyn Fn(&[serde_json::Value]) -> std::collections::BTreeMap<String, bead_core::Value>
        + Send
        + Sync,
>;

pub type WindowSizing = Arc<dyn Fn((u32, u32)) -> (u32, u32) + Send + Sync>;
/// Optional product callback when the compositor commits a new logical window size.
pub type WindowResize = Arc<dyn Fn((u32, u32)) + Send + Sync>;

/// Non-exhaustive: build with [`WindowSpec::new`] and assign optional fields.
/// ```compile_fail
/// fn retitle(spec: bead_wayland::WindowSpec) -> bead_wayland::WindowSpec {
///     bead_wayland::WindowSpec { title: "Other".into(), ..spec }
/// }
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct WindowSpec {
    pub app_id: String,
    pub title: String,
    /// Exact product command targets dispatched to this window's source.
    pub command_targets: Vec<String>,
    /// Initial logical size when the compositor does not suggest one.
    pub size: (u32, u32),
    pub min_size: (u32, u32),
    /// Optional product sizing policy, evaluated against the selected logical output.
    pub size_for_output: Option<WindowSizing>,
    /// Optional product callback for remembering a user's resized window.
    pub on_resize: Option<WindowResize>,
    pub fallback: Scene,
    pub factory: WindowFactory,
    pub model: WindowModel,
}
impl WindowSpec {
    /// `fallback` is required so the first frame is never blank. `min_size` starts at `size`;
    /// no command targets, sizing or resize callbacks; `model` maps every `open` to no patch.
    pub fn new(
        app_id: impl Into<String>,
        title: impl Into<String>,
        size: (u32, u32),
        fallback: Scene,
        factory: WindowFactory,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            title: title.into(),
            command_targets: Vec::new(),
            size,
            min_size: size,
            size_for_output: None,
            on_resize: None,
            fallback,
            factory,
            model: Arc::new(|_| Default::default()),
        }
    }
}

pub(super) struct Win {
    window: Window,
    epoch: u64,
    pub(super) source: Box<worker::Source>,
    output_name: Option<String>,
    refresh_ns: u32,
    /// B0599: shared with the source's current scene; the one it replaces drops on the worker.
    scene: Arc<Scene>,
    renderer: Box<dyn Renderer>,
    pool: Option<SlotPool>,
    buffers: Vec<Buffer>,
    damage: crate::buffer_damage::BufferDamage,
    geometry: (i32, i32),
    layout: Layout,
    preferred_size: (u32, u32),
    fractional: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    pressed: bool,
    cursor_serial: u32,
    last_draw: Option<Instant>,
    timer: bool,
    pub(super) callbacks: policy::Callbacks,
    drawn: u64,
    first_frame_texts: Vec<String>,
    ui_serial: u64,
    presented_update: Option<u64>,
}
impl Win {
    pub(super) fn wakeup_at(&self) -> Option<Instant> {
        self.source.wakeup_at()
    }
    pub(super) fn scroll_surface(&self) -> &wl_surface::WlSurface {
        self.window.wl_surface()
    }
    pub(super) fn viewport_size(&self) -> (u32, u32) {
        self.layout.size
    }
    pub(super) fn source(&self) -> &dyn SceneSource {
        &*self.source
    }
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }
    pub(super) fn has_fractional(&self) -> bool {
        self.fractional.is_some()
    }
}
impl Drop for Win {
    fn drop(&mut self) {
        if let Some(f) = self.fractional.take() {
            f.destroy();
        }
        if let Some(v) = self.viewport.take() {
            v.destroy();
        }
    }
}

/// B0631: what a window lays out at. Its scale and configure handlers only mark a relayout due;
/// the first mark queues one idle, which calloop runs after every event source of the dispatch.
/// So a preferred scale and a configure read together (sway sends both on a scale step) post one
/// Relayout at the latest size and scale, and a lone one still posts in the same loop turn. Before,
/// each posted its own, and the first was drawn in full at the old size.
struct Layout {
    size: (u32, u32),
    scale120: u32,
    configured: bool,
    due: bool,
}
/// B0631: the window's host as its [`Layout`] sees it: the App, or a test host with no compositor.
trait LayoutHost: Sized + 'static {
    fn window_layout(&mut self) -> Option<&mut Layout>;
    fn window_relayout(&mut self);
    fn idle_handle(&self) -> &LoopHandle<'static, Self>;
}
impl LayoutHost for App {
    fn window_layout(&mut self) -> Option<&mut Layout> {
        self.window.as_mut().map(|win| &mut win.layout)
    }
    fn window_relayout(&mut self) {
        self.window_ui(UiEvent::Relayout);
    }
    fn idle_handle(&self) -> &LoopHandle<'static, Self> {
        &self.loop_handle
    }
}
impl Layout {
    /// A new scale (preferred or integer) marks the relayout due. True when it changed.
    fn scale<H: LayoutHost>(host: &mut H, scale120: u32) -> bool {
        let Some(layout) = host.window_layout() else {
            return false;
        };
        let changed = std::mem::replace(&mut layout.scale120, scale120) != scale120;
        if changed && !std::mem::replace(&mut layout.due, true) {
            Self::queue(host);
        }
        changed
    }
    /// A new configured size, or the first configure, marks the relayout due. True then.
    fn configure<H: LayoutHost>(host: &mut H, size: (u32, u32)) -> bool {
        let Some(layout) = host.window_layout() else {
            return false;
        };
        let first = !std::mem::replace(&mut layout.configured, true);
        let changed = std::mem::replace(&mut layout.size, size) != size || first;
        if changed && !std::mem::replace(&mut layout.due, true) {
            Self::queue(host);
        }
        changed
    }
    /// The first mark's idle: it posts the relayout still due once the dispatch is handled.
    fn queue<H: LayoutHost>(host: &mut H) {
        let post = |host: &mut H| {
            let Some(layout) = host.window_layout() else {
                return;
            };
            if std::mem::take(&mut layout.due) {
                host.window_relayout();
            }
        };
        host.idle_handle().insert_idle(post);
    }
}

/// Shared by layer surfaces and windows: the editing keys the UI understands.
pub(super) fn key_command(keysym: Keysym, ctrl: bool) -> Option<&'static str> {
    Some(match keysym {
        Keysym::Escape => "escape",
        Keysym::Tab | Keysym::ISO_Left_Tab => "tab",
        Keysym::Return | Keysym::KP_Enter => "enter",
        Keysym::Left => "left",
        Keysym::Right => "right",
        Keysym::Up => "up",
        Keysym::Down => "down",
        Keysym::Page_Up | Keysym::KP_Page_Up => "page-up",
        Keysym::Page_Down | Keysym::KP_Page_Down => "page-down",
        Keysym::Home => "home",
        Keysym::End => "end",
        Keysym::Delete | Keysym::KP_Delete => "delete",
        Keysym::a if ctrl => "select-all",
        Keysym::c if ctrl => "clipboard-copy",
        Keysym::x if ctrl => "clipboard-cut",
        Keysym::v if ctrl => "clipboard-paste",
        Keysym::k if ctrl => "find",
        _ => return None,
    })
}

/// B0539: only text or Backspace edits. Shift, Ctrl's own press (before its modifiers event) or an
/// F-key would replace a selection with nothing: an empty key is a host's cut.
pub(super) fn key_edits(keysym: Keysym, utf8: Option<&str>) -> bool {
    keysym == Keysym::BackSpace || utf8.is_some_and(|text| text.chars().any(|c| !c.is_control()))
}

/// B0539: on a non-Latin layout a shortcut (Ctrl+С on Russian) takes the key's keysym in the first
/// layout that gives it a Latin one, as other toolkits do. `layouts`: its level-one keysym per layout.
pub(super) fn shortcut_keysym(active: Keysym, layouts: &[Keysym]) -> Keysym {
    // A shifted or level-three symbol (Ctrl+Shift+С, AltGr+X as ź on Polish) keeps its own keysym.
    if active.key_char().is_none_or(|c| c.is_ascii()) || !layouts.contains(&active) {
        return active;
    }
    (layouts.iter().copied())
        .find(|sym| sym.key_char().is_some_and(|c| c.is_ascii_graphic()))
        .unwrap_or(active)
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window) {
        if self.cancel_prepared_window(window) {
            return;
        }
        if let Some(id) = self.slot_of_surface(window.wl_surface()) {
            if self
                .in_slot(id, |app| app.cancel_prepared_window(window))
                .unwrap_or(false)
            {
                return;
            }
            if let Err(error) = self.close_pearl(id) {
                eprintln!("PEARL_CLOSE_ERROR id={id} {error}");
            }
            return;
        }
        if self.window.as_ref().is_some_and(|w| &w.window == window) {
            self.close_window();
        }
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if self.surfaces.iter().any(|surface| {
            surface
                .prepared_native
                .as_ref()
                .is_some_and(|prepared| prepared.window.as_ref() == Some(window))
        }) {
            self.native_window_configure(window, configure);
            return;
        }
        if let Some(id) = self.slot_of_surface(window.wl_surface()) {
            self.in_slot(id, |app| app.native_window_configure(window, configure));
            return;
        }
        let Some(win) = self.window.as_ref().filter(|w| &w.window == window) else {
            return;
        };
        let spec = self.options.window.as_ref();
        let fallback = win.preferred_size;
        let min = spec.map_or((1, 1), |s| s.min_size);
        let (width, height) = configured_size(
            configure.new_size,
            configure.suggested_bounds,
            fallback,
            min,
        );
        if !Layout::configure(self, (width, height)) {
            return;
        }
        let spec = self.options.window.as_ref();
        if let Some(on_resize) = spec.and_then(|spec| spec.on_resize.as_ref()) {
            on_resize((width, height));
        }
        if let Some(win) = self.window.as_mut() {
            if let Some(v) = &win.viewport {
                v.set_destination(width as i32, height as i32);
            }
            win.source.viewport(width, height);
        }
    }
}

impl App {
    pub(super) fn window_presentation(
        &mut self,
        data: &PresentationData,
        event: &wp_presentation_feedback::Event,
    ) -> bool {
        let Some(win) = self.window.as_mut().filter(|win| {
            win.epoch == data.source_epoch && win.window.wl_surface() == &data.surface
        }) else {
            return false;
        };
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                ..
            } => {
                crate::scroll::note_refresh(*refresh);
                if *refresh > 0 && win.refresh_ns != *refresh {
                    win.refresh_ns = *refresh;
                    win.source
                        .frame_interval(std::time::Duration::from_nanos(u64::from(*refresh)));
                }
                let monotonic_ns = ((u64::from(*tv_sec_hi) << 32) | u64::from(*tv_sec_lo))
                    * 1_000_000_000
                    + u64::from(*tv_nsec);
                if bead_core::profile::frame_trace() {
                    println!(
                        "WINDOW_PRESENTED monotonic_ns={monotonic_ns} epoch={} update={} generation={} refresh_ns={}",
                        win.epoch, data.update, data.generation, refresh
                    );
                }
                if let Some(revision) = win.damage.presented(data.update) {
                    win.source.presented(revision);
                }
                if win.presented_update.is_none_or(|last| data.update > last) {
                    win.source.presented(data.generation);
                    win.presented_update = Some(data.update);
                }
            }
            wp_presentation_feedback::Event::Discarded => {
                bead_core::vprintln!(
                    "WINDOW_DISCARDED monotonic_ns={} epoch={} update={} generation={}",
                    super::monotonic_ns(),
                    win.epoch,
                    data.update,
                    data.generation
                );
            }
            _ => {}
        }
        true
    }

    pub(super) fn bind_xdg(
        globals: &wayland_client::globals::GlobalList,
        qh: &QueueHandle<Self>,
    ) -> Option<XdgShell> {
        XdgShell::bind(globals, qh).ok()
    }
    pub(super) fn window_surface(&self) -> Option<&wl_surface::WlSurface> {
        self.window.as_ref().map(|w| w.window.wl_surface())
    }
    pub(super) fn window_output_mode_changed(
        &mut self,
        output_name: &str,
        interval: std::time::Duration,
    ) {
        if let Some(window) = self
            .window
            .as_mut()
            .filter(|window| window.output_name.as_deref() == Some(output_name))
        {
            window.refresh_ns = 0;
            window.source.frame_interval(interval);
        }
    }
    pub(super) fn window_command(&mut self, request: std::sync::Arc<Remote>) -> bool {
        let call = &request.call;
        if call.target != "bead.window" {
            let owned = self.options.window.as_ref().is_some_and(|spec| {
                spec.command_targets
                    .iter()
                    .any(|target| target == &call.target)
            });
            if !owned {
                return false;
            }
            if self.window.is_some() {
                self.window_ui(UiEvent::Remote(request));
            } else {
                let _ = request.reply.send(bead_services::ipc::Reply::error(
                    call.id,
                    "window-closed",
                    "command window is closed",
                ));
            }
            return true;
        }
        if call.method == "state" && std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() {
            let reply = bead_services::ipc::Reply::ok(
                call.id,
                serde_json::json!({
                    "size": self.window.as_ref().map(|w| w.layout.size),
                    "drawn": self.window.as_ref().map(|w| w.drawn),
                    "first_frame_texts": self.window.as_ref().map(|w| &w.first_frame_texts),
                    "regions": self.window.as_ref().map(|w| w.source.input_regions().into_iter().map(|r|
                        serde_json::json!({"id":r.id,"rect":[r.rect.x,r.rect.y,r.rect.w,r.rect.h],
                            "clip":r.clip.map(|clip| [clip.x,clip.y,clip.w,clip.h])})).collect::<Vec<_>>()),
                    "scene_texts": self.window.as_ref().map(|w| w.scene.primitives.iter().filter_map(|primitive| {
                        if let bead_render::Primitive::Text { text, rect, .. } = primitive {
                            Some(serde_json::json!({"text":text,"rect":[rect.x,rect.y,rect.w,rect.h]}))
                        } else {
                            None
                        }
                    }).collect::<Vec<_>>()),
                    "stores": self.window.as_ref().and_then(|w| serde_json::from_str::<serde_json::Value>(&w.source.state_summary()).ok())
                }),
            );
            let _ = request.reply.send(reply);
            return true;
        }
        let result = match call.method.as_str() {
            "open" => self.open_window(&call.args),
            "close" => {
                // B0512b: a panel app has no window, so `bead.window close` quits it (a parked one has no
                // other way out besides a signal).
                let quits = window_close_quits(
                    self.options.app.is_some(),
                    self.options.window.is_some(),
                    self.window.is_some(),
                );
                self.close_window();
                if quits {
                    self.signal.stop();
                }
                Ok(())
            }
            _ => Err("unknown window method".into()),
        };
        let reply = match result {
            Ok(()) => bead_services::ipc::Reply::ok(
                call.id,
                serde_json::json!({"open": self.window.is_some()}),
            ),
            Err(e) => bead_services::ipc::Reply::error(call.id, "window", e),
        };
        let _ = request.reply.send(reply);
        true
    }
    fn open_window(&mut self, args: &[serde_json::Value]) -> Result<(), String> {
        let spec = self.options.window.clone().ok_or("window not configured")?;
        if self.window.is_some() {
            let patch = (spec.model)(args);
            if !patch.is_empty() {
                self.window_ui(UiEvent::Model(patch));
            }
            return Ok(());
        }
        let xdg = self.xdg.as_ref().ok_or("compositor has no xdg-shell")?;
        let qh = self.qh.clone();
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
        let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
        window.set_title(spec.title.clone());
        window.set_app_id(spec.app_id.clone());
        window.set_min_size(Some(spec.min_size));
        window.commit();
        self.window_epoch = self.window_epoch.wrapping_add(1);
        let epoch = self.window_epoch;
        let factory = spec.factory.clone();
        let factory_args = args.to_vec();
        let mut source = Box::new(
            worker::Source::new(
                Box::new(move || factory(&factory_args)),
                spec.fallback.clone(),
            )
            .with_label("window"),
        );
        let sender = self
            .event_sender
            .clone()
            .ok_or("UI event channel unavailable")?;
        let notify = sender.clone();
        source.services(Box::new(move |event| {
            let _ = notify.send(UiEvent::Window(epoch, Box::new(event)));
        }));
        source
            .watch(Box::new(move |result| {
                let event = match result {
                    Ok(()) => UiEvent::Reload,
                    Err(e) => UiEvent::WatchError(e),
                };
                let _ = sender.send(UiEvent::Window(epoch, Box::new(event)));
            }))
            .map_err(|e| e.to_string())?;
        let selected_output = self.output.outputs().find(|output| {
            self.options.output.as_ref().is_none_or(|name| {
                self.output.info(output).and_then(|info| info.name).as_ref() == Some(name)
            })
        });
        let output_name = selected_output
            .as_ref()
            .map(|output| self.output_id(output));
        let frame_interval = selected_output.as_ref().map_or_else(
            || std::time::Duration::from_millis(16),
            |output| self.output_frame_interval(output),
        );
        source.frame_interval(frame_interval);
        let output_size = selected_output
            .as_ref()
            .and_then(|output| self.output.info(output).and_then(|info| info.logical_size))
            .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32));
        let size = match (&spec.size_for_output, output_size) {
            (Some(policy), Some(output)) => policy(output),
            _ => spec.size,
        };
        source.viewport(size.0, size.1);
        let renderer = bead_render::renderer(RendererKind::Cpu).map_err(|e| e.to_string())?;
        self.window = Some(Win {
            window,
            epoch,
            source,
            output_name,
            refresh_ns: 0,
            scene: Arc::new(spec.fallback.clone()),
            renderer,
            pool: None,
            buffers: Vec::new(),
            damage: Default::default(),
            geometry: (0, 0),
            layout: Layout {
                size,
                scale120: 120,
                configured: false,
                due: false,
            },
            preferred_size: size,
            fractional,
            viewport,
            pressed: false,
            cursor_serial: 0,
            last_draw: None,
            timer: false,
            callbacks: Default::default(),
            drawn: 0,
            first_frame_texts: Vec::new(),
            ui_serial: 0,
            presented_update: None,
        });
        self.window_ui(UiEvent::Reload);
        if let Some(palette) = self.wallpaper_palette.clone() {
            self.window_ui(UiEvent::WallpaperPalette(palette));
        }
        let patch = (spec.model)(args);
        if !patch.is_empty() {
            self.window_ui(UiEvent::Model(patch));
        }
        println!("WINDOW_OPEN epoch={epoch}");
        Ok(())
    }
    /// App mode start: open the window now, or queue the default panel for the first output.
    pub(super) fn app_start(&mut self) {
        let Some(args) = self.options.app.clone() else {
            return;
        };
        if self.options.window.is_some() {
            if let Err(error) = self.open_window(&args) {
                self.fail(error);
            }
        } else {
            self.app_pending = Some(args);
            self.app_open_pending();
        }
    }
    /// Called on output changes: open the pending app panel on the first output that can place it.
    pub(super) fn app_open_pending(&mut self) {
        if self.app_pending.is_none() {
            return;
        }
        let ready: Vec<_> = self
            .output
            .outputs()
            .filter_map(|o| self.output.info(&o))
            .filter(|i| {
                i.logical_size.is_some_and(|(w, h)| w > 0 && h > 0)
                    && self
                        .options
                        .output
                        .as_ref()
                        .is_none_or(|n| i.name.as_ref() == Some(n))
            })
            .collect();
        // B0194: the output the app was started for, when it is there; else the first.
        let all_known = self.output.outputs().all(|o| {
            self.output
                .info(&o)
                .is_some_and(|i| i.name.is_some() && i.logical_size.is_some())
        });
        let names: Vec<_> = ready.iter().map(|i| i.name.as_deref()).collect();
        let Some(info) =
            panels::app_start_output(&names, self.options.panel_output.as_deref(), all_known)
                .map(|at| ready[at].clone())
        else {
            return;
        };
        self.app_pending = None;
        if self.options.app_as_pearl {
            let view = self
                .options
                .panels
                .as_ref()
                .and_then(|panels| panels.resolve(None).ok())
                .map(|(view, _)| view.to_owned());
            if let Some(view) = view
                && let Err(error) = self.open_pearl(&view, info.name.as_deref(), None, None)
            {
                self.fail(error);
            }
            return;
        }
        // B0512: a parked app only prepares its panel; the first open finds it warm.
        let open = !self.options.app_parked;
        if let Err(error) = self.request_panel_at(None, info.name.as_deref(), open, None) {
            self.fail(error);
        }
    }
    pub(super) fn close_window(&mut self) {
        let Some(window) = self.window.take() else {
            return;
        };
        self.cancel_scroll(&scroll::Target::Window(window.epoch()));
        drop(window);
        if self.options.app.is_some() {
            self.signal.stop();
        }
        if self
            .keyboard_surface
            .as_ref()
            .is_some_and(|s| !s.is_alive())
        {
            self.keyboard_surface = None;
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: allocator trim only; closing releases the source, renderer and buffers.
        unsafe {
            libc::malloc_trim(0);
        }
        // The accessibility bridge keeps the last tree it was given: hand it the bar's again
        // so the closed window's nodes are not retained.
        let tree = self
            .output_sessions
            .values()
            .find_map(|s| s.source.as_ref().and_then(|s| s.accessibility_tree()))
            .or_else(|| self.runtime.as_ref().and_then(|r| r.accessibility_tree()));
        if let (Some(bridge), Some(tree)) = (&mut self.accessibility, tree) {
            bridge.update(tree);
        }
        // Worker packets queued before the close still own their rasters until the event
        // loop discards them: trim once more after that queue has drained (as panels do).
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let _ = self.loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(150)),
            |_, _, app| {
                if app.window.is_none() {
                    // SAFETY: allocator trim only.
                    unsafe {
                        libc::malloc_trim(0);
                    }
                }
                TimeoutAction::Drop
            },
        );
        println!("WINDOW_CLOSED resident=0");
    }
    pub(super) fn window_scale(&mut self, scale120: u32) {
        if Layout::scale(self, scale120)
            && let Some(win) = self.window.as_mut()
        {
            win.damage.reset(
                win.geometry.0.max(0) as u32,
                win.geometry.1.max(0) as u32,
                win.buffers.len(),
            );
        }
    }
    /// Service wakeups and input for the window; the product source stages them.
    pub(super) fn window_ui(&mut self, event: UiEvent) {
        self.source_transaction(event, Self::process_window_ui);
    }
    fn process_window_ui(&mut self, event: UiEvent) {
        if let UiEvent::ResourcesPrepared(result) = event {
            match result {
                Ok(()) => self.window_draw(),
                Err(error) => eprintln!("WINDOW_DRAW_ERROR {error}"),
            }
            return;
        }
        let Some(win) = self.window.as_mut() else {
            return;
        };
        win.source.scales(vec![win.layout.scale120 as f32 / 120.]);
        let scale = win.layout.scale120 as f32 / 120.;
        let staged = win.source.stage_shared(event).and_then(|scene| {
            if let Some(scene) = &scene {
                win.renderer.prepare(scene, scale)?;
            }
            win.source.validate()?;
            Ok(scene)
        });
        let scene = match staged {
            Ok(Some(scene)) => {
                if !win.source.commit() {
                    return;
                }
                if let (Some(bridge), Some(tree)) =
                    (&mut self.accessibility, win.source.accessibility_tree())
                {
                    bridge.update(tree);
                }
                scene
            }
            Ok(None) => {
                if let Some(bridge) = &mut self.accessibility {
                    bridge.first(|| win.source.accessibility_tree());
                }
                return;
            }
            Err(e) => {
                eprintln!("UI_ERROR {e}");
                Arc::new(win.source.error_scene(e.to_string()))
            }
        };
        win.source.discard(std::mem::replace(&mut win.scene, scene));
        win.ui_serial = win.ui_serial.wrapping_add(1);
        let trace_window_state = self.options.trace_state
            || (std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some()
                && std::env::var("BEAD_TRACE_STATE").is_ok_and(|value| value == "1"));
        if trace_window_state {
            bead_core::vprintln!(
                "WINDOW_STATE monotonic_ns={} epoch={} update={} generation={} state={}",
                super::monotonic_ns(),
                win.epoch,
                win.ui_serial,
                win.scene.resource_revision,
                win.source.state_summary()
            );
        }
        self.sync_ime();
        self.window_draw();
    }
    fn window_draw(&mut self) {
        let Some(win) = self.window.as_mut() else {
            return;
        };
        if !win.layout.configured {
            return;
        }
        if !self.scrolls.in_frame
            && let Some(last) = win.last_draw
        {
            let delay = super::scroll::tick().saturating_sub(last.elapsed());
            if !delay.is_zero() {
                if !win.timer {
                    win.timer = true;
                    let epoch = win.epoch;
                    let _ = self.loop_handle.insert_source(
                        Timer::from_duration(delay),
                        move |_, _, app| {
                            if let Some(w) = app.window.as_mut().filter(|w| w.epoch == epoch) {
                                w.timer = false;
                                app.window_draw();
                            }
                            TimeoutAction::Drop
                        },
                    );
                }
                return;
            }
        }
        if let Err(e) = self.window_render() {
            if let Some(window) = self.window.as_mut() {
                match super::rendering::prepare_pending_images(e.as_ref(), window.source.as_mut()) {
                    Ok(true) => return,
                    Ok(false) => (),
                    Err(error) => {
                        eprintln!("WINDOW_DRAW_ERROR {error}");
                        return;
                    }
                }
            }
            eprintln!("WINDOW_DRAW_ERROR {e}");
        }
    }
    fn window_render(&mut self) -> Result<(), Box<dyn Error>> {
        let frame_started = Instant::now();
        let (format, shm_format) = self.shm_format();
        let win = self.window.as_mut().ok_or("window closed")?;
        let (logical, scale120) = (win.layout.size, win.layout.scale120);
        let scale = scale120 as f32 / 120.;
        let (w, h, stride, size) = buffer_dimensions(logical.0, logical.1, scale120)?;
        place(&mut win.scene, logical);
        let scene = &*win.scene;
        if win.geometry != (w, h) || win.buffers.is_empty() {
            win.buffers.clear();
            let mut pool = SlotPool::new(size.next_multiple_of(64) * 3, &self.shm)?;
            for _ in 0..3 {
                let (buffer, _) = pool.create_buffer(w, h, stride, shm_format)?;
                win.buffers.push(buffer);
            }
            win.pool = Some(pool);
            win.geometry = (w, h);
            win.damage.reset(w as u32, h as u32, win.buffers.len());
        }
        win.renderer.prepare(scene, scale)?;
        win.damage.update(
            win.renderer.prepared_frame().as_deref(),
            scene.offset,
            scene.opacity,
            w as u32,
            h as u32,
        )?;
        if win.damage.surface.is_empty() {
            if let Some(revision) = win.damage.identical_generation(scene.resource_revision) {
                win.source.presented(revision);
            }
            return Ok(());
        }
        let Some(slot) = win
            .buffers
            .iter()
            .enumerate()
            .find(|(index, b)| {
                !b.slot().has_active_buffers() && !win.damage.pending[*index].is_empty()
            })
            .map(|(index, _)| index)
        else {
            // All buffers still held by the compositor: try again shortly.
            if !win.timer {
                win.timer = true;
                let epoch = win.epoch;
                let _ = self.loop_handle.insert_source(
                    Timer::from_duration(Duration::from_millis(8)),
                    move |_, _, app| {
                        if let Some(w) = app.window.as_mut().filter(|w| w.epoch == epoch) {
                            w.timer = false;
                            app.window_draw();
                        }
                        TimeoutAction::Drop
                    },
                );
            }
            return Ok(());
        };
        let (surface_damage, damage_px) = crate::buffer_damage::bounds(&win.damage.surface);
        let pool = win.pool.as_mut().ok_or("window pool missing")?;
        let repairs = win
            .damage
            .repair(pool, &win.buffers, slot, w as u32, h as u32)?;
        let (damage, repair_px) = crate::buffer_damage::bounds(repairs);
        let canvas = win.buffers[slot]
            .canvas(pool)
            .ok_or("compositor owns buffer")?;
        for &damage in repairs {
            win.renderer.draw(
                scene,
                RenderTarget::Shm(ShmTarget {
                    bytes: &mut *canvas,
                    width: w as u32,
                    height: h as u32,
                    scale,
                    format,
                }),
                damage,
            )?;
        }
        let surface = win.window.wl_surface();
        if win.viewport.is_some() {
            surface.set_buffer_scale(1);
        } else {
            surface.set_buffer_scale((scale120 / 120).max(1) as i32);
        }
        for d in &win.damage.surface {
            surface.damage_buffer(d.x as i32, d.y as i32, d.w as i32, d.h as i32);
        }
        if let Some(presentation) = &self.presentation {
            presentation.feedback(
                surface,
                &self.qh,
                PresentationData {
                    content: false,
                    visibility: 0,
                    source_epoch: win.epoch,
                    update: win.ui_serial,
                    surface: surface.clone(),
                    generation: scene.resource_revision,
                },
            );
        }
        win.buffers[slot].attach_to(surface)?;
        win.window.commit();
        win.damage.committed(slot, win.ui_serial);
        // Pace render starts: measuring from completion adds the render cost
        // to every refresh interval and steadily undershoots the output rate.
        win.last_draw = Some(frame_started);
        if win.drawn == 0 && std::env::var_os("BEAD_PRIVATE_INPUT_PROOF").is_some() {
            win.first_frame_texts = win
                .scene
                .primitives
                .iter()
                .filter_map(|primitive| match primitive {
                    bead_render::Primitive::Text { text, .. } if !text.is_empty() => {
                        Some(text.clone())
                    }
                    _ => None,
                })
                .take(32)
                .collect();
        }
        win.drawn += 1;
        if bead_core::profile::frame_trace() {
            println!(
                "WINDOW_FRAME monotonic_ns={} epoch={} update={} generation={} frame={} render_ms={:.3} damage={},{},{},{} slot={slot} repair={},{},{},{} damage_px={damage_px} repair_px={repair_px}",
                super::monotonic_ns(),
                win.epoch,
                win.ui_serial,
                win.scene.resource_revision,
                win.drawn,
                frame_started.elapsed().as_secs_f64() * 1000.,
                surface_damage.x,
                surface_damage.y,
                surface_damage.w,
                surface_damage.h,
                damage.x,
                damage.y,
                damage.w,
                damage.h
            );
            println!(
                "WINDOW_COMMIT monotonic_ns={} epoch={} update={} generation={} frame={}",
                super::monotonic_ns(),
                win.epoch,
                win.ui_serial,
                win.scene.resource_revision,
                win.drawn
            );
        }
        Ok(())
    }
    pub(super) fn window_key(&mut self, event: &KeyEvent) {
        if self.modifiers.ctrl && matches!(event.keysym, Keysym::w | Keysym::q) {
            self.close_window();
            return;
        }
        match key_command(event.keysym, self.modifiers.ctrl) {
            Some(command) => self.window_ui(UiEvent::Command {
                command: command.into(),
                shift: self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab,
            }),
            None if !self.modifiers.ctrl
                && !self.modifiers.alt
                && key_edits(event.keysym, event.utf8.as_deref()) =>
            {
                self.window_ui(UiEvent::Key {
                    text: event.utf8.clone().unwrap_or_default(),
                    backspace: event.keysym == Keysym::BackSpace,
                })
            }
            None => {}
        }
    }
    pub(super) fn window_pointer(&mut self, event: &PointerEvent) {
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        let Some(win) = self.window.as_mut() else {
            return;
        };
        if let PointerEventKind::Enter { serial, .. } = event.kind {
            win.cursor_serial = serial;
        }
        if let Some(device) = &self.cursor_device
            && win.cursor_serial != 0
        {
            let shape = match win.source.pointer_cursor(x, y) {
                "text" => wp_cursor_shape_device_v1::Shape::Text,
                "pointer" => wp_cursor_shape_device_v1::Shape::Pointer,
                _ => wp_cursor_shape_device_v1::Shape::Default,
            };
            if cursor_shape_due(&mut self.cursor_sent, win.cursor_serial, shape) {
                device.set_shape(win.cursor_serial, shape);
            }
        }
        if std::env::var_os("BEAD_PRIVATE_WINDOW_TRACE").is_some()
            && matches!(
                event.kind,
                PointerEventKind::Press { button: 0x110, .. }
                    | PointerEventKind::Release { button: 0x110, .. }
            )
        {
            eprintln!(
                "WINDOW_INPUT epoch={} kind={:?} x={} y={} size={}x{}",
                win.epoch, event.kind, x, y, win.layout.size.0, win.layout.size.1
            );
        }
        let pressed = win.pressed;
        let ev = match event.kind {
            PointerEventKind::Motion { .. } | PointerEventKind::Enter { .. } => Some(if pressed {
                UiEvent::Drag { x, y }
            } else {
                UiEvent::Hover { x, y }
            }),
            PointerEventKind::Leave { .. } => {
                win.pressed = false;
                Some(UiEvent::Hover { x: -1., y: -1. })
            }
            PointerEventKind::Press { button: 0x110, .. } => {
                win.pressed = true;
                Some(UiEvent::Click { x, y })
            }
            PointerEventKind::Release { button: 0x110, .. } => {
                win.pressed = false;
                Some(UiEvent::Release)
            }
            PointerEventKind::Press { button: 0x111, .. } => Some(UiEvent::ContextMenu { x, y }),
            PointerEventKind::Press { button: 0x112, .. } => Some(UiEvent::SecondaryClick { x, y }),
            PointerEventKind::Axis {
                vertical,
                horizontal,
                source,
                ..
            } => {
                let target = crate::scroll::Target::Window(win.epoch);
                self.axis_scroll(target.clone(), false, (x, y), vertical, source);
                self.axis_scroll(target, true, (x, y), horizontal, source);
                None
            }
            _ => None,
        };
        if let Some(ev) = ev {
            self.window_ui(ev);
        }
    }
}

/// A toplevel's size from a configure. An axis the compositor leaves to the client takes the
/// preferred size, clamped to xdg-shell's configure_bounds (the work area), so a window never
/// opens past the screen (B0385). A zero bound is unknown. min_size wins over both. An axis the
/// compositor sizes (a tiled column) is taken as is, even below min_size (B0399).
pub(super) fn configured_size(
    new_size: (Option<std::num::NonZeroU32>, Option<std::num::NonZeroU32>),
    bounds: Option<(u32, u32)>,
    preferred: (u32, u32),
    min: (u32, u32),
) -> (u32, u32) {
    let (bound_w, bound_h) = bounds.unwrap_or((0, 0));
    let axis = |size: Option<std::num::NonZeroU32>, bound: u32, preferred: u32, min: u32| {
        let free = if bound > 0 {
            preferred.min(bound)
        } else {
            preferred
        };
        size.map_or(free.max(min), std::num::NonZeroU32::get)
    };
    (
        axis(new_size.0, bound_w, preferred.0, min.0),
        axis(new_size.1, bound_h, preferred.1, min.1),
    )
}

#[cfg(test)]
mod configured_size_tests {
    use super::configured_size;

    #[test]
    fn a_client_sized_window_opens_inside_the_compositors_bounds() {
        let n = std::num::NonZeroU32::new;
        // niri on 1280x800 under a bar: a 1100x800 window must not run off the screen.
        assert_eq!(
            configured_size((None, None), Some((1240, 720)), (1100, 800), (1, 1)),
            (1100, 720)
        );
        // No bounds (xdg-shell < 4) or a zero (unknown) bound: the preferred size.
        assert_eq!(
            configured_size((None, None), None, (1100, 800), (1, 1)),
            (1100, 800)
        );
        assert_eq!(
            configured_size((None, None), Some((0, 720)), (1100, 800), (1, 1)),
            (1100, 720)
        );
        // A compositor-chosen size is taken as is; min_size wins over the bounds.
        assert_eq!(
            configured_size((n(900), n(600)), Some((800, 500)), (1100, 800), (1, 1)),
            (900, 600)
        );
        assert_eq!(
            configured_size((None, None), Some((1240, 500)), (1100, 800), (760, 560)),
            (1100, 560)
        );
        // B0399: niri tiles a min-800-high window into a 740-high column under a bar: the
        // compositor's height is kept, while the client-chosen width still follows bounds and min.
        assert_eq!(
            configured_size((None, n(740)), Some((1000, 740)), (1100, 800), (1100, 800)),
            (1100, 740)
        );
        assert_eq!(
            configured_size((None, n(740)), Some((900, 740)), (1100, 800), (950, 800)),
            (950, 740)
        );
    }
}

/// B0631: a window's scale and configure events on a calloop loop, with no compositor.
#[cfg(test)]
mod relayout_tests {
    use super::{Layout, LayoutHost, configured_size};
    use calloop::{EventLoop, LoopHandle, channel};
    use std::{num::NonZeroU32, time::Duration};

    const PREFERRED: (u32, u32) = (440, 300);
    /// A posted Relayout: the size and scale it lays out at, and whether the window was configured
    /// (only a configured window draws, so its first such Relayout is its first frame).
    type Posted = ((u32, u32), u32, bool);

    struct Host {
        layout: Option<Layout>,
        handle: LoopHandle<'static, Host>,
        posted: Vec<Posted>,
    }
    impl LayoutHost for Host {
        fn window_layout(&mut self) -> Option<&mut Layout> {
            self.layout.as_mut()
        }
        fn window_relayout(&mut self) {
            let layout = self.layout.as_ref().unwrap();
            let posted = (layout.size, layout.scale120, layout.configured);
            self.posted.push(posted);
        }
        fn idle_handle(&self) -> &LoopHandle<'static, Self> {
            &self.handle
        }
    }
    /// A preferred_scale, an xdg_toplevel configure (0: the client's choice) or a close.
    enum Wl {
        Scale(u32),
        Configure(u32, u32),
        Close,
    }
    /// A window just opened (its Reload staged), on a loop whose one source stands for the Wayland
    /// socket: the events given to one `dispatch` are read together, as in one socket read.
    struct Rig {
        event_loop: EventLoop<'static, Host>,
        host: Host,
        socket: channel::Sender<Wl>,
    }
    impl Rig {
        fn new() -> Self {
            let event_loop = EventLoop::<Host>::try_new().unwrap();
            let (socket, events) = channel::channel();
            let handle = event_loop.handle();
            let read = handle.insert_source(events, |event, _, host| match event {
                channel::Event::Msg(Wl::Scale(scale120)) => {
                    Layout::scale(host, scale120);
                }
                channel::Event::Msg(Wl::Configure(w, h)) => {
                    let size = (NonZeroU32::new(w), NonZeroU32::new(h));
                    Layout::configure(host, configured_size(size, None, PREFERRED, (1, 1)));
                }
                channel::Event::Msg(Wl::Close) => host.layout = None,
                channel::Event::Closed => {}
            });
            read.unwrap();
            let layout = Layout {
                size: PREFERRED,
                scale120: 120,
                configured: false,
                due: false,
            };
            let host = Host {
                layout: Some(layout),
                handle,
                posted: Vec::new(),
            };
            Self {
                event_loop,
                host,
                socket,
            }
        }
        /// One loop turn that reads `events`: the Relayouts it posted.
        fn dispatch<const N: usize>(&mut self, events: [Wl; N]) -> Vec<Posted> {
            for event in events {
                self.socket.send(event).unwrap();
            }
            let host = &mut self.host;
            self.event_loop.dispatch(Duration::ZERO, host).unwrap();
            std::mem::take(&mut self.host.posted)
        }
    }

    /// (t1) Sway's scale step sends preferred_scale and configure in one read: one Relayout, in
    /// that loop turn, at the new size and scale. Before, the first one laid out at the old size.
    #[test]
    fn b0631_a_scale_and_a_configure_read_together_post_one_relayout_at_the_new_size_and_scale() {
        let mut rig = Rig::new();
        rig.dispatch([Wl::Scale(180), Wl::Configure(1916, 1173)]);
        let step = rig.dispatch([Wl::Scale(240), Wl::Configure(1436, 873)]);
        assert_eq!(step, [((1436, 873), 240, true)], "the new size and scale");
        let back = rig.dispatch([Wl::Configure(1916, 1173), Wl::Scale(180)]);
        assert_eq!(back, [((1916, 1173), 180, true)], "in either order");
        assert!(rig.dispatch([]).is_empty(), "and none in the next turn");
    }

    /// (t2) A lone scale change posts one Relayout in its loop turn; the same scale again none.
    #[test]
    fn b0631_a_lone_scale_change_posts_one_relayout_in_its_loop_turn() {
        let mut rig = Rig::new();
        rig.dispatch([Wl::Configure(1916, 1173)]);
        let scaled = rig.dispatch([Wl::Scale(240)]);
        assert_eq!(scaled, [((1916, 1173), 240, true)], "relayouts once");
        assert!(rig.dispatch([Wl::Scale(240)]).is_empty(), "unchanged: none");
    }

    /// (t3) A lone configure posts one Relayout in its loop turn; the same size again none, one
    /// with no size lays out at the preferred size, and a window closed in that turn gets none.
    #[test]
    fn b0631_a_lone_configure_posts_one_relayout_in_its_loop_turn() {
        let mut rig = Rig::new();
        rig.dispatch([Wl::Scale(180), Wl::Configure(1916, 1173)]);
        let resized = rig.dispatch([Wl::Configure(1436, 873)]);
        assert_eq!(resized, [((1436, 873), 180, true)], "relayouts once");
        let same = rig.dispatch([Wl::Configure(1436, 873)]);
        assert!(same.is_empty(), "the same size: none");
        let free = rig.dispatch([Wl::Configure(0, 0)]);
        assert_eq!(free, [(PREFERRED, 180, true)], "no size: preferred");
        let closed = rig.dispatch([Wl::Scale(120), Wl::Close]);
        assert!(closed.is_empty(), "a closed window: none");
    }

    /// (t4) Startup: a preferred scale read with the first configure gives one layout, made once
    /// configured, so one first frame. Sway's (a lone first configure, then the scale with the
    /// output's size) gives one per read.
    #[test]
    fn b0631_a_first_configure_with_a_preferred_scale_gives_one_layout_and_one_first_frame() {
        let mut rig = Rig::new();
        let first = rig.dispatch([Wl::Scale(180), Wl::Configure(0, 0)]);
        assert_eq!(first, [(PREFERRED, 180, true)], "one first frame");
        let mut sway = Rig::new();
        let lone = sway.dispatch([Wl::Configure(0, 0)]);
        assert_eq!(lone, [(PREFERRED, 120, true)]);
        let mapped = sway.dispatch([Wl::Scale(180), Wl::Configure(1916, 1173)]);
        assert_eq!(mapped, [((1916, 1173), 180, true)], "then at its scale");
    }
}

#[cfg(test)]
mod key_command_tests {
    use super::{Keysym, key_command, key_edits, shortcut_keysym};

    #[test]
    fn only_text_or_backspace_is_sent_as_a_key() {
        assert!(key_edits(Keysym::a, Some("a")) && key_edits(Keysym::BackSpace, Some("\u{8}")));
        // Shift, Ctrl's own press, an F-key, a control character: no Key event, so no cut.
        assert!(!key_edits(Keysym::Shift_L, None) && !key_edits(Keysym::Control_L, None));
        assert!(!key_edits(Keysym::F5, Some("")) && !key_edits(Keysym::Escape, Some("\u{1b}")));
        // Keypad Delete with NumLock off ("\x7f") is no edit but Delete's command.
        assert!(!key_edits(Keysym::KP_Delete, Some("\u{7f}")));
        assert_eq!(key_command(Keysym::KP_Delete, false), Some("delete"));
    }

    #[test]
    fn a_shortcut_on_a_non_latin_layout_takes_the_first_latin_keysym() {
        // Ctrl+С on "ru,us" and Ctrl+Ψ on "gr,us" copy.
        let ru = [Keysym::Cyrillic_es, Keysym::c];
        assert_eq!(shortcut_keysym(Keysym::Cyrillic_es, &ru), Keysym::c);
        let gr = shortcut_keysym(Keysym::Greek_psi, &[Keysym::Greek_psi, Keysym::c]);
        assert_eq!(key_command(gr, true), Some("clipboard-copy"));
        // A Latin or an editing keysym stays, and so does a key with no Latin layout.
        assert_eq!(
            shortcut_keysym(Keysym::x, &[Keysym::Cyrillic_che]),
            Keysym::x
        );
        assert_eq!(shortcut_keysym(Keysym::Delete, &ru), Keysym::Delete);
        let only = [Keysym::Cyrillic_es];
        assert_eq!(
            shortcut_keysym(Keysym::Cyrillic_es, &only),
            Keysym::Cyrillic_es
        );
        // A shifted or level-three symbol stays: Ctrl+Shift+С, and Ctrl+AltGr+X (ź) on "pl".
        let shifted = shortcut_keysym(Keysym::Cyrillic_ES, &ru);
        assert_eq!(shifted, Keysym::Cyrillic_ES);
        let pl = shortcut_keysym(Keysym::zacute, &[Keysym::x]);
        assert_eq!(key_command(pl, true), None);
    }

    #[test]
    fn maps_page_keys_for_scroll_commands() {
        assert_eq!(key_command(Keysym::Page_Up, false), Some("page-up"));
        assert_eq!(key_command(Keysym::Page_Down, false), Some("page-down"));
        assert_eq!(key_command(Keysym::KP_Page_Up, false), Some("page-up"));
        assert_eq!(key_command(Keysym::KP_Page_Down, false), Some("page-down"));
        assert_eq!(key_command(Keysym::k, true), Some("find"));
        assert_eq!(key_command(Keysym::k, false), None);
    }
}

/// The window draws its scene at the origin, at the window's size, with no slide. B0599: the
/// scene is shared with the source, so it is copied only when this changes a bit of it.
fn place(scene: &mut Arc<Scene>, (w, h): (u32, u32)) {
    let (w, h) = (w as f32, h as f32);
    let (o, b) = (scene.offset, scene.bounds);
    let now = [o.0, o.1, b.x, b.y, b.w, b.h, scene.width].map(f32::to_bits);
    if scene.slide.is_some() || now != [0., 0., 0., 0., w, h, w].map(f32::to_bits) {
        let scene = Arc::make_mut(scene);
        scene.offset = (0., 0.);
        scene.slide = None;
        scene.bounds = Rect::new(0., 0., w, h);
        scene.width = w;
    }
}

/// B0512b: `bead.window close` ends a panel app (app mode, no window mode, no window open).
fn window_close_quits(app_mode: bool, window_app: bool, window_open: bool) -> bool {
    app_mode && !window_app && !window_open
}

#[cfg(test)]
mod window_close_tests {
    use super::window_close_quits;
    #[test]
    fn window_close_quits_only_a_windowless_panel_app() {
        assert!(
            window_close_quits(true, false, false),
            "a (parked) panel app quits"
        );
        assert!(
            !window_close_quits(true, true, true),
            "a window app closes its window instead"
        );
        assert!(
            !window_close_quits(true, true, false),
            "a window app with no window stays"
        );
        assert!(
            !window_close_quits(false, false, false),
            "the shell never quits on it"
        );
    }
}

#[cfg(test)]
mod place_tests {
    use super::{Arc, Scene, place};
    /// The window's placement before B0599, on its own copy of the scene.
    fn before(scene: &mut Scene, size: (u32, u32)) {
        scene.offset = (0., 0.);
        scene.slide = None;
        scene.bounds.x = 0.;
        scene.bounds.y = 0.;
        scene.bounds.w = size.0 as f32;
        scene.bounds.h = size.1 as f32;
        scene.width = size.0 as f32;
    }
    fn bits(s: &Scene) -> ([u32; 7], bool) {
        let (o, b) = (s.offset, s.bounds);
        let at = [o.0, o.1, b.x, b.y, b.w, b.h, s.width];
        (at.map(f32::to_bits), s.slide.is_some())
    }
    /// B0599: placing a shared scene gives the old placement's bits, and copies the scene only
    /// when the old placement changed a bit of it (a field, -0, NaN, a slide, another size).
    #[test]
    fn b0599_placing_matches_the_old_placement_and_copies_only_a_changed_scene() {
        let slide = bead_render::Slide {
            closed_y: -40.,
            open_y: 0.,
            period_seconds: 0.2,
        };
        let mut shared = 0;
        for size in [(640, 480), (1, 1), (641, 480), (640, 479), (1920, 1200)] {
            for field in 0..8 {
                for value in [0., -0., 0.5, -32., 480., 640., f32::NAN] {
                    let mut scene = Scene::empty(640., 480.);
                    match field {
                        0 => scene.offset.0 = value,
                        1 => scene.offset.1 = value,
                        2 => scene.bounds.x = value,
                        3 => scene.bounds.y = value,
                        4 => scene.bounds.w = value,
                        5 => scene.bounds.h = value,
                        6 => scene.width = value,
                        _ => scene.slide = (value == 0.5).then_some(slide),
                    }
                    let mut old = scene.clone();
                    before(&mut old, size);
                    let given = bits(&scene);
                    let source = Arc::new(scene);
                    let mut drawn = source.clone();
                    place(&mut drawn, size);
                    let case = format!("{size:?} field {field} = {value}");
                    assert_eq!(bits(&drawn), bits(&old), "{case}");
                    let copied = !Arc::ptr_eq(&source, &drawn);
                    assert_eq!(copied, given != bits(&old), "{case}");
                    assert_eq!(
                        bits(&source),
                        given,
                        "{case}: the source's scene is untouched"
                    );
                    shared += usize::from(!copied);
                }
            }
        }
        assert!(shared > 0, "an unchanged scene is drawn as shared");
    }
}
