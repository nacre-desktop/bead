// SPDX-License-Identifier: MIT
//! Actor state, worker transactions and per-surface drawing lifecycle.
use super::*;
/// B0551: an 8K output's frame (7680x4320, 126.6 MiB) fits; at 64 MiB it got no wallpaper.
const MAX_WALLPAPER_RGBA_BYTES: usize = 160 * 1024 * 1024;
const MAX_WALLPAPER_DIMENSION: u32 = 16_384;
pub(super) struct App {
    pub(super) scrolls: scroll::State,
    pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub(super) background: smithay_client_toolkit::background_effect::BackgroundEffectState,
    pub(super) clipboard: clipboard::Clipboard,
    pub(super) capture: Option<capture::Capturer>,
    pub(super) last_input_serial: u32,
    /// A panel's own key repeat (B0322): the held key, its calloop timer, the system (delay, interval)
    /// in ms and the keymap's non-repeating raw codes.
    pub(super) key_repeat: protocols::KeyRepeatState,
    pub(super) repeat_token: Option<calloop::RegistrationToken>,
    pub(super) repeat_info: (u32, u32),
    pub(super) non_repeating: Vec<u32>,
    /// B0539: each raw code's level-one keysym per layout, for shortcuts on non-Latin layouts.
    pub(super) layout_keysyms: std::collections::BTreeMap<u32, Vec<Keysym>>,
    /// B0332: the key now delivered is a repeat (own or SCTK), which a worker may drop.
    pub(super) repeating_key: bool,
    pub(super) event_sender: Option<calloop::channel::Sender<UiEvent>>,
    pub(super) hidden: bool,
    pub(super) bar_off: bool,
    pub(super) decoration_variant: u64,
    pub(super) decoration_cache: super::decorations::RasterCache,
    pub(super) edge_surfaces: Vec<edges::EdgeSurface>,
    pub(super) edge: edges::EdgeState,
    /// B0513: the resident panel's state; a pearl slot's is swapped in whole (`pearls::swap_panel`).
    pub(super) panel: PanelState,
    pub(super) warm_sources: warm::Cache,
    /// Process-wide: the bar's hovered prepare region (which panel to prewarm), not a panel's state.
    pub(super) panel_hovered: Option<String>,
    /// Process-wide: true only inside one panel transaction; it says which source runs.
    pub(super) processing_panel: bool,
    pub(super) runtime: Option<Box<dyn SceneSource>>,
    /// Per-output primary sessions used when `primary_factory` is configured.
    pub(super) output_sessions: std::collections::BTreeMap<String, OutputSession>,
    pub(super) active_output: Option<String>,
    pub(super) active_output_epoch: Option<u64>,
    pub(super) next_session_epoch: u64,
    pub(super) active_input_output: Option<String>,
    pub(super) seat: SeatState,
    pub(super) keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(super) pointer: Option<wl_pointer::WlPointer>,
    pub(super) relative_manager: Option<ZwpRelativePointerManagerV1>,
    pub(super) relative_pointer: Option<ZwpRelativePointerV1>,
    pub(super) keyboard_surface: Option<wl_surface::WlSurface>,
    pub(super) modifiers: Modifiers,
    pub(super) accessibility: Option<accessibility::Bridge>,
    pub(super) cursor_manager: Option<WpCursorShapeManagerV1>,
    pub(super) cursor_device: Option<WpCursorShapeDeviceV1>,
    pub(super) cursor_enter_serial: u32,
    /// The last (serial, shape) sent on `cursor_device` (B0607); cleared on a new device and on Leave.
    pub(super) cursor_sent: Option<(u32, wp_cursor_shape_device_v1::Shape)>,
    pub(super) pointer_pressed: bool,
    pub(super) text_input_manager: Option<ZwpTextInputManagerV3>,
    pub(super) text_input: Option<ZwpTextInputV3>,
    pub(super) ime_surface: Option<wl_surface::WlSurface>,
    pub(super) ime_pending: (String, Option<String>, u32, u32),
    pub(super) ime_last: Option<(String, i32, i32)>,
    pub(super) ime_sensitive: bool,
    pub(super) reload_pending: bool,
    pub(super) ui_initialized: bool,
    pub(super) ui_serial: u64,
    pub(super) primary_ui_serial: u64,
    pub(super) qh: QueueHandle<App>,
    pub(super) loop_handle: LoopHandle<'static, App>,
    #[cfg(feature = "wgpu")]
    pub(super) gpu: Option<bead_render::gpu::Transport>,
    #[cfg(feature = "native-gl")]
    pub(super) gl: Option<bead_render::gl::Transport>,
    #[cfg(feature = "native-gl")]
    pub(super) gl_preparation: Option<rendering::GlPreparation>,
    /// B0398: the transport's EGL shutdown, running on its thread.
    #[cfg(feature = "native-gl")]
    pub(super) gl_release: crate::wallpaper_fade::PendingRelease,
    pub(super) conn: Connection,
    pub(super) registry: RegistryState,
    pub(super) output: OutputState,
    pub(super) compositor: CompositorState,
    pub(super) layers: LayerShell,
    pub(super) layer_motion_manager: Option<crate::layer_motion::LayerMotionManager>,
    pub(super) layer_promotion_manager: Option<crate::layer_promote::LayerPromotionManager>,
    pub(super) xdg: Option<smithay_client_toolkit::shell::xdg::XdgShell>,
    pub(super) window: Option<window::Win>,
    pub(super) window_epoch: u64,
    /// App mode: the open request still waiting for the first usable output (panel apps).
    pub(super) app_pending: Option<Vec<serde_json::Value>>,
    /// Slot swaps temporarily hide the resident panel while its lifetime is evaluated.
    pub(super) app_lifetime_deferred: bool,
    pub(super) overlay: Option<overlay::Overlay>,
    pub(super) overlay_epoch: u64,
    pub(super) canvases: std::collections::BTreeMap<(String, String), canvas::Canvas>,
    pub(super) canvas_epoch: u64,
    pub(super) shm: Shm,
    pub(super) fractional: Option<WpFractionalScaleManagerV1>,
    pub(super) viewporter: Option<WpViewporter>,
    pub(super) presentation: Option<WpPresentation>,
    pub(super) surfaces: Vec<Surface>,
    /// B0317: warm mode (the host asks to keep the wallpaper fade's GL resident). B0403: dropped
    /// before the wallpaper surfaces: that joins the upload thread, which may use their pools.
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) warm: crate::wallpaper_fade::Warm,
    pub(super) wallpaper_surfaces: Vec<WallpaperSurface>,
    pub(super) wallpaper_sender: Option<calloop::channel::Sender<UiEvent>>,
    pub(super) wallpaper_jobs: std::collections::BTreeSet<String>,
    pub(super) wallpaper_dirty: std::collections::BTreeSet<String>,
    pub(super) wallpaper_palette: Option<std::collections::BTreeMap<String, [u8; 4]>>,
    pub(super) wallpaper_palette_outputs: Option<PendingPalette>,
    pub(super) wallpaper_pending_frames: Vec<WallpaperFrame>,
    pub(super) wallpaper_unconfirmed: Vec<crate::WallpaperFrameConfirmation>,
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) fade_animations: bead_core::animation::Animations,
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) wallpaper_gl_failed: bool,
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) palette_tween: Option<crate::wallpaper_fade::PaletteTween>,
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) palette_tween_generation: u64,
    /// Final palette of a change whose fade has not started yet (set by `complete_wallpaper_inner`).
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) pending_palette_target: Option<std::collections::BTreeMap<String, [u8; 4]>>,
    /// Until this clock time, a settle of an older tween step is stale, not a rollback.
    pub(super) palette_tween_until: f64,
    /// B0333: panel steps skipped since the last WALLPAPER_FADE_FINISH. Process-wide: a per-fade
    /// counter, read when the fade finishes.
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) panel_steps_skipped: u32,
    /// B0319: running main-thread CPU (ns) spent in fade frames and in palette steps.
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) fade_frame_cpu_ns: u64,
    #[cfg_attr(not(feature = "native-gl"), allow(dead_code))]
    pub(super) palette_step_cpu_ns: u64,
    pub(super) report_surfaces: Vec<serde_json::Value>,
    pub(super) options: Options,
    pub(super) signal: LoopSignal,
    pub(super) failure: Option<String>,
    pub(super) started: Instant,
    pub(super) scene: Scene,
    pub(super) renderer: Box<dyn Renderer>,
    pub(super) animations: bead_core::animation::Animations,
    pub(super) slots: Vec<pearls::Group>,
    /// B0519: the open panels' keyboard focus stack and outside-click catchers, per output.
    pub(super) desk: pearls::desk::Desk,
    pub(super) pearl_seq: u32,
    pub(super) epoch_seq: u64,
    pub(super) gesture: Option<pearls::Gesture>,
    pub(super) guide_ids: std::collections::BTreeMap<String, u32>,
    pub(super) guide_last: std::collections::BTreeMap<String, std::sync::Arc<Guide>>,
    pub(super) pending_pearls: Vec<bead_core::pearl::Entry>,
    /// B0547: the docked groups a hide closed, for the show to reopen.
    pub(super) hide_closed: pearls::groups::Hidden,
    pub(super) pearl_watch: Option<Box<dyn Send>>,
    /// The first and the latest request of the store's pending save (B0553: a debounce).
    pub(super) pearl_save_pending: Option<(Instant, Instant)>,
    pub(super) pending_promotion_dock: Option<(u32, Option<String>)>,
    pub(super) pearl_saved: Option<bead_core::pearl::Layout>,
    /// B0533: the restore's settle timer has fired, so a window may take another output.
    pub(super) restore_settled: bool,
}

pub(super) struct OutputSession {
    pub(super) id: String,
    pub(super) epoch: u64,
    pub(super) source: Option<Box<dyn SceneSource>>,
    pub(super) scene: Scene,
    pub(super) ui_serial: u64,
    pub(super) initialized: bool,
    pub(super) animations: bead_core::animation::Animations,
    /// A debounced watch reload is armed, or has fired and is being delivered.
    pub(super) reload_pending: bool,
    pub(super) reload_due: bool,
}
impl OutputSession {
    /// After the initial load a Reload comes from the file watcher, and one edit fires
    /// several events: defer it so the burst reloads once (and reports one error), as the
    /// primary and panel paths do. `Some(true)` arms the timer, `None` delivers the reload.
    pub(super) fn defer_reload(&mut self) -> Option<bool> {
        if !self.initialized || std::mem::take(&mut self.reload_due) {
            return None;
        }
        Some(!std::mem::replace(&mut self.reload_pending, true))
    }
    pub(super) fn reload_fired(&mut self) {
        self.reload_pending = false;
        self.reload_due = true;
    }
}

/// B0192: until presentation feedback names the real refresh, the advertised mode is not trusted below
/// 120 Hz. A nested compositor advertises its own 60 Hz window mode while its clients are paced by the
/// 120 Hz parent, and the bar's tweens then committed every other frame. This is the same 120 Hz
/// opportunity `scroll::tick` keeps for unknown refresh; `output_presented` sets the exact interval.
pub(super) const UNCONFIRMED_TICK_CAP: Duration = Duration::from_nanos(8_333_333);

pub(super) fn frame_interval_from_refresh_millihz(refresh_rate: i32) -> Duration {
    match u64::try_from(refresh_rate) {
        Ok(refresh_rate) if refresh_rate > 0 => {
            Duration::from_nanos(1_000_000_000_000 / refresh_rate)
        }
        _ => Duration::from_millis(16),
    }
}

pub(super) struct PendingPalette {
    pub(super) palette: std::collections::BTreeMap<String, [u8; 4]>,
    pub(super) expected: std::collections::BTreeSet<String>,
    pub(super) settled: std::collections::BTreeSet<String>,
    pub(super) accepted: bool,
    pub(super) panel_epoch: Option<u64>,
    pub(super) panel_settled: bool,
}
impl PendingPalette {
    pub(super) fn join_panel(&mut self, epoch: u64) {
        self.panel_epoch = Some(epoch);
        self.panel_settled = false;
    }
    fn settle_panel(&mut self, epoch: u64, accepted: bool) -> bool {
        if self.panel_epoch != Some(epoch) {
            return false;
        }
        self.panel_settled = true;
        self.accepted &= accepted;
        true
    }
    pub(super) fn ready(&self) -> bool {
        self.expected.is_subset(&self.settled) && (self.panel_epoch.is_none() || self.panel_settled)
    }
}

pub(crate) fn frame_matches_palette(
    frame: &WallpaperFrame,
    palette: &std::collections::BTreeMap<String, [u8; 4]>,
) -> bool {
    frame.palette.0.len() == palette.len()
        && frame
            .palette
            .0
            .iter()
            .all(|(key, value)| palette.get(key) == Some(value))
}

fn same_wallpaper_frame(
    frame: &WallpaperFrame,
    output: &str,
    revision: u64,
    token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
) -> bool {
    frame.output == output
        && frame.revision == revision
        && std::sync::Arc::ptr_eq(&frame.commit_token, token)
}

fn frame_is_unconfirmed(
    frame: &WallpaperFrame,
    unconfirmed: &[crate::WallpaperFrameConfirmation],
) -> bool {
    unconfirmed.iter().any(|pending| {
        same_wallpaper_frame(
            frame,
            &pending.output,
            pending.revision,
            &pending.commit_token,
        )
    })
}

/// B0543: the frames a palette commit would install (`ready`) that a newer ready frame for the
/// same output, queued behind them, supersedes. Only the newest presents; an older one would show
/// and then fade to it (at login, a refresh's re-prepared revision faded between identical pixels).
fn superseded_frames(frames: &[WallpaperFrame], ready: &[bool]) -> Vec<bool> {
    (0..frames.len())
        .map(|index| {
            ready[index]
                && (index + 1..frames.len())
                    .any(|newer| ready[newer] && frames[newer].output == frames[index].output)
        })
        .collect()
}

/// B0551: one line per kind and output for a wallpaper it cannot show (a host's own frame caps
/// failed silently), not one per retry or output update. True when it printed.
fn log_wallpaper_once(kind: &str, output: &str, detail: &str) -> bool {
    static LOGGED: std::sync::Mutex<std::collections::BTreeSet<(String, String)>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut logged = LOGGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let first = logged.insert((kind.to_owned(), output.to_owned()));
    if first {
        eprintln!("{kind} output={output} {detail}");
    }
    first
}
/// Whether `install_wallpaper` takes `frame` on a surface of `size` instead of dropping it: its
/// size, a revision, a sane raster. B0543: only such a frame is ready, so it alone supersedes.
fn wallpaper_frame_installs(size: (u32, u32), frame: &WallpaperFrame) -> bool {
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|n| n.checked_mul(4));
    size == (frame.width, frame.height)
        && frame.revision != 0
        && frame.width <= MAX_WALLPAPER_DIMENSION
        && frame.height <= MAX_WALLPAPER_DIMENSION
        && expected == Some(frame.rgba.len())
        && expected.is_some_and(|bytes| bytes <= MAX_WALLPAPER_RGBA_BYTES)
        && frame.width != 0
        && frame.height != 0
}

fn has_unconfirmed_palette_frame(
    frames: &[WallpaperFrame],
    unconfirmed: &[crate::WallpaperFrameConfirmation],
    palette: &std::collections::BTreeMap<String, [u8; 4]>,
) -> bool {
    frames.iter().any(|frame| {
        frame_matches_palette(frame, palette) && frame_is_unconfirmed(frame, unconfirmed)
    })
}

fn accepted_palette_waits_for_confirmation(
    accepted: bool,
    frames: &[WallpaperFrame],
    unconfirmed: &[crate::WallpaperFrameConfirmation],
    palette: &std::collections::BTreeMap<String, [u8; 4]>,
) -> bool {
    accepted && has_unconfirmed_palette_frame(frames, unconfirmed, palette)
}

fn wallpaper_palette_group_ready(
    waiting: &PendingPalette,
    frames: &[WallpaperFrame],
    unconfirmed: &[crate::WallpaperFrameConfirmation],
) -> bool {
    waiting.ready() && !has_unconfirmed_palette_frame(frames, unconfirmed, &waiting.palette)
}

fn aborted_palette_retry_outputs(
    failed_output: &str,
    has_newer_request: bool,
    frames: &[WallpaperFrame],
    palette: &std::collections::BTreeMap<String, [u8; 4]>,
) -> Vec<String> {
    if !has_newer_request {
        return Vec::new();
    }
    frames
        .iter()
        .filter(|frame| frame.output != failed_output && frame_matches_palette(frame, palette))
        .map(|frame| frame.output.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn output_event_is_current(current_epoch: Option<u64>, event_epoch: u64) -> bool {
    current_epoch == Some(event_epoch)
}

pub(crate) fn output_scope_matches(active_output: Option<&str>, surface_output: &str) -> bool {
    active_output.is_none_or(|active| active == surface_output)
}

pub fn run_runtime(
    mut options: Options,
    scene: Scene,
    renderer: Box<dyn Renderer>,
    runtime: Option<Box<dyn SceneSource>>,
) -> Result<(), Box<dyn Error>> {
    if options.namespace.is_empty()
        || options.namespace.len() > 128
        || options.namespace.contains('\0')
    {
        return Err("invalid layer namespace".into());
    }
    let panel_name = if let Some(panels) = &options.panels {
        let (name, spec) = panels.resolve(None)?;
        options.panel_spec = Some(spec.clone());
        Some(name.to_owned())
    } else {
        None
    };
    let started = options.started;
    let conn = Connection::connect_to_env()?;
    let (globals, events) = registry_queue_init(&conn)?;
    let qh = events.handle();
    let mut loop_: EventLoop<App> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), events).insert(loop_.handle())?;
    loop_.handle().insert_source(
        Signals::new(&[Signal::SIGINT, Signal::SIGTERM])?,
        |_, _, app| app.signal.stop(),
    )?;
    let companion = options
        .companion
        .as_ref()
        .map(|(s, k)| {
            let effective = if options.lazy_gl && *k == RendererKind::FemtovgGl {
                RendererKind::Cpu
            } else {
                *k
            };
            bead_render::renderer(effective).map(|r| (s.clone(), r, effective))
        })
        .transpose()?;
    let background =
        smithay_client_toolkit::background_effect::BackgroundEffectState::new(&globals, &qh);
    println!(
        "BACKGROUND_EFFECT requested={} advertised={}",
        options.background_blur,
        background.ext_background_effect_manager_v1().is_ok()
    );
    let mut panel = PanelState::empty(0, panel_name, options.panel_spec.take());
    panel.companion = companion;
    panel.option_companion = options.companion.take();
    panel.lazy_gl = std::mem::take(&mut options.lazy_gl);
    let mut app = App {
        scrolls: Default::default(),
        subcompositor: globals.bind(&qh, 1..=1, ()).ok(),
        background,
        clipboard: clipboard::Clipboard::new(&globals, &qh),
        capture: options
            .capture
            .clone()
            .map(|hub| capture::Capturer::new(hub, &globals, &qh)),
        last_input_serial: 0,
        key_repeat: Default::default(),
        repeat_token: None,
        repeat_info: (600, 40),
        non_repeating: Vec::new(),
        layout_keysyms: Default::default(),
        repeating_key: false,
        event_sender: None,
        hidden: false,
        // App mode never creates the bar-shaped primary surface; its one window or panel is the UI.
        bar_off: options.app.is_some(),
        decoration_variant: 0,
        decoration_cache: Default::default(),
        edge_surfaces: Vec::new(),
        edge: Default::default(),
        panel,
        warm_sources: Default::default(),
        panel_hovered: None,
        processing_panel: false,
        runtime,
        output_sessions: Default::default(),
        active_output: None,
        active_output_epoch: None,
        next_session_epoch: 1,
        active_input_output: None,
        seat: SeatState::new(&globals, &qh),
        keyboard: None,
        pointer: None,
        relative_manager: globals.bind(&qh, 1..=1, ()).ok(),
        relative_pointer: None,
        keyboard_surface: None,
        modifiers: Modifiers::default(),
        accessibility: None,
        cursor_manager: globals.bind(&qh, 1..=1, ()).ok(),
        cursor_device: None,
        cursor_enter_serial: 0,
        cursor_sent: None,
        pointer_pressed: false,
        text_input_manager: globals.bind(&qh, 1..=1, ()).ok(),
        text_input: None,
        ime_surface: None,
        ime_pending: Default::default(),
        ime_last: None,
        ime_sensitive: false,
        reload_pending: false,
        ui_initialized: false,
        ui_serial: 0,
        primary_ui_serial: 0,
        qh: qh.clone(),
        loop_handle: loop_.handle(),
        #[cfg(feature = "wgpu")]
        gpu: None,
        #[cfg(feature = "native-gl")]
        gl: None,
        #[cfg(feature = "native-gl")]
        gl_preparation: None,
        #[cfg(feature = "native-gl")]
        gl_release: Default::default(),
        conn: conn.clone(),
        registry: RegistryState::new(&globals),
        output: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layers: LayerShell::bind(&globals, &qh)?,
        layer_motion_manager: crate::layer_motion::LayerMotionManager::bind(&globals, &qh),
        layer_promotion_manager: crate::layer_promote::LayerPromotionManager::bind(&globals, &qh),
        xdg: App::bind_xdg(&globals, &qh),
        window: None,
        window_epoch: 0,
        app_pending: None,
        app_lifetime_deferred: false,
        overlay: None,
        overlay_epoch: 0,
        canvases: Default::default(),
        canvas_epoch: 0,
        shm: Shm::bind(&globals, &qh)?,
        fractional: globals.bind(&qh, 1..=1, ()).ok(),
        viewporter: globals.bind(&qh, 1..=1, ()).ok(),
        presentation: globals.bind(&qh, 1..=2, ()).ok(),
        surfaces: Vec::new(),
        wallpaper_surfaces: Vec::new(),
        wallpaper_sender: None,
        wallpaper_jobs: Default::default(),
        wallpaper_dirty: Default::default(),
        wallpaper_palette: None,
        wallpaper_palette_outputs: None,
        wallpaper_pending_frames: Vec::new(),
        wallpaper_unconfirmed: Vec::new(),
        fade_animations: Default::default(),
        wallpaper_gl_failed: false,
        warm: Default::default(),
        palette_tween: None,
        palette_tween_generation: 0,
        pending_palette_target: None,
        palette_tween_until: 0.,
        panel_steps_skipped: 0,
        fade_frame_cpu_ns: 0,
        palette_step_cpu_ns: 0,
        report_surfaces: Vec::new(),
        options,
        signal: loop_.get_signal(),
        failure: None,
        started,
        scene,
        renderer,
        animations: Default::default(),
        slots: Vec::new(),
        desk: Default::default(),
        pearl_seq: 0,
        epoch_seq: 0,
        gesture: None,
        guide_ids: Default::default(),
        guide_last: Default::default(),
        pending_pearls: Vec::new(),
        hide_closed: Default::default(),
        pearl_watch: None,
        pearl_save_pending: None,
        pending_promotion_dock: None,
        pearl_saved: None,
        restore_settled: false,
    };
    app.load_pearls();
    if let Some(hub) = app.options.capture.clone() {
        app.capture_init(&hub);
    }
    if app.options.interactive {
        for seat in app.seat.seats() {
            app.clipboard.seat(&seat, &qh);
        }
    }
    if let Some(channel) = app.options.external_edge_cues.clone()
        && let Some(receiver) = channel.take_receiver()
    {
        loop_
            .handle()
            .insert_source(receiver, |event, _, app| match event {
                calloop::channel::Event::Msg(cue) => app.external_edge_cue(cue),
                calloop::channel::Event::Closed => app.external_edge_cues_closed(),
            })?;
    }
    println!(
        "START pid={} namespace={} damage={} direct_shm=true buffers_max=3",
        std::process::id(),
        app.options.namespace,
        app.options.damage
    );
    if let Some(seconds) = app.options.seconds {
        loop_.handle().insert_source(
            Timer::from_duration(Duration::from_secs_f64(seconds)),
            |_, _, app| {
                app.signal.stop();
                TimeoutAction::Drop
            },
        )?;
    }
    if app.runtime.is_some() || app.options.primary_factory.is_some() || app.options.app.is_some() {
        let (sender, receiver) = calloop::channel::channel::<UiEvent>();
        loop_.handle().insert_source(receiver, |event, _, app| {
            if let calloop::channel::Event::Msg(event) = event {
                app.ui(event);
            }
        })?;
        if let Some(runtime) = &mut app.runtime {
            let service_sender = sender.clone();
            runtime.services(Box::new(move |event| {
                let _ = service_sender.send(event);
            }));
        }
        app.event_sender = Some(sender.clone());
        app.accessibility = Some(accessibility::Bridge::new(sender));
    }
    if let Some(runtime) = &mut app.runtime {
        let (sender, channel) = calloop::channel::channel::<Result<(), String>>();
        runtime.watch(Box::new(move |event| {
            let _ = sender.send(event);
        }))?;
        let handle = loop_.handle();
        let timer_handle = handle.clone();
        handle.insert_source(channel, move |event, _, app| {
            if let calloop::channel::Event::Msg(result) = event {
                if let Err(error) = result {
                    app.ui(UiEvent::WatchError(error));
                } else if !app.reload_pending {
                    app.reload_pending = true;
                    if let Err(error) = timer_handle.insert_source(
                        Timer::from_duration(Duration::from_millis(50)),
                        |_, _, app| {
                            app.reload_pending = false;
                            app.ui(UiEvent::Reload);
                            TimeoutAction::Drop
                        },
                    ) {
                        app.fail(error);
                    }
                }
            }
        })?;
    }
    if let Some(provider) = app.options.wallpaper.clone() {
        let (sender, receiver) = calloop::channel::channel::<UiEvent>();
        loop_.handle().insert_source(receiver, |event, _, app| {
            if let calloop::channel::Event::Msg(event) = event {
                app.ui(event);
            }
        })?;
        let changed = sender.clone();
        provider.watch(Box::new(move || {
            let _ = changed.send(UiEvent::WallpaperRefresh);
        }))?;
        app.wallpaper_sender = Some(sender);
    }
    if let Some(feed) = app.options.palette_feed.clone() {
        let (sender, receiver) = calloop::channel::channel::<UiEvent>();
        loop_.handle().insert_source(receiver, |event, _, app| {
            if let calloop::channel::Event::Msg(event) = event {
                app.ui(event);
            }
        })?;
        app.wallpaper_palette = feed.current();
        feed.watch(Box::new(move |palette| {
            let _ = sender.send(UiEvent::LivePalette(palette));
        }));
    }
    if let Some(control) = app.options.control.clone() {
        let (sender, receiver) = calloop::channel::channel::<UiEvent>();
        loop_.handle().insert_source(receiver, |event, _, app| {
            if let calloop::channel::Event::Msg(event) = event {
                app.ui(event);
            }
        })?;
        control.watch(Box::new(move || {
            let _ = sender.send(UiEvent::ControlChanged);
        }));
        app.bar_off = crate::hidden::bar_off(app.options.app.is_some(), &*control);
        app.decoration_variant = control.decoration_variant();
        #[cfg(feature = "native-gl")]
        app.set_wallpaper_warm(control.wallpaper_warm());
    }
    let _commands = if let Some(path) = &app.options.command_socket {
        let (sender, receiver) = calloop::channel::channel::<UiEvent>();
        loop_.handle().insert_source(receiver, |event, _, app| {
            if let calloop::channel::Event::Msg(event) = event {
                app.ui(event);
            }
        })?;
        let command_map = app.options.command_map.clone();
        Some(bead_services::ipc::Server::bind(
            path.clone(),
            move |call| {
                let call = if let Some(map) = &command_map {
                    match map(call) {
                        Ok(c) => c,
                        Err(reply) => return reply,
                    }
                } else {
                    call
                };
                let id = call.id;
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                if sender
                    .send(UiEvent::Remote(std::sync::Arc::new(Remote {
                        call,
                        reply: tx,
                        context: Default::default(),
                    })))
                    .is_err()
                {
                    return bead_services::ipc::Reply::error(id, "closed", "UI stopped");
                }
                rx.recv_timeout(Duration::from_secs(1)).unwrap_or_else(|_| {
                    bead_services::ipc::Reply::error(
                        id,
                        "timeout",
                        "command execution deadline exceeded",
                    )
                })
            },
        )?)
    } else {
        None
    };
    for output in app.output.outputs() {
        app.add_output(&qh, output);
    }
    app.app_start();
    if let Some(ms) = app.options.debug_luau_stall_ms {
        loop_.handle().insert_source(
            Timer::from_duration(Duration::from_millis(4100)),
            move |_, _, app| {
                app.ui(UiEvent::DebugScriptStall(ms));
                TimeoutAction::Drop
            },
        )?;
    }
    if app.options.debug_policy_cycle {
        for (seconds, active) in [(4, true), (6, false)] {
            let qh = qh.clone();
            loop_.handle().insert_source(
                Timer::from_duration(Duration::from_secs(seconds)),
                move |_, _, app| {
                    app.options.animate = active;
                    for i in 0..app.surfaces.len() {
                        app.surfaces[i].callbacks.invalidate();
                        app.draw(i, &qh);
                    }
                    TimeoutAction::Drop
                },
            )?;
        }
    }
    let watchdog = bead_core::recovery::Watchdog::start(Duration::from_secs(6))?;
    // B0514: calloop calls these hooks right before its blocking poll and right after it,
    // before any handler, so the watchdog times only handlers and sleeps while the loop waits.
    // No dispatch timeout: an idle loop wakes for nothing; calloop's timers bound the poll.
    struct Watch(bead_core::recovery::Watchdog);
    impl calloop::EventSource for Watch {
        type Event = ();
        type Metadata = ();
        type Ret = ();
        type Error = std::convert::Infallible;
        const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;
        fn process_events<F>(
            &mut self,
            _: calloop::Readiness,
            _: calloop::Token,
            _: F,
        ) -> Result<calloop::PostAction, Self::Error>
        where
            F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
        {
            Ok(calloop::PostAction::Continue)
        }
        fn register(
            &mut self,
            _: &mut calloop::Poll,
            _: &mut calloop::TokenFactory,
        ) -> calloop::Result<()> {
            Ok(())
        }
        fn reregister(
            &mut self,
            _: &mut calloop::Poll,
            _: &mut calloop::TokenFactory,
        ) -> calloop::Result<()> {
            Ok(())
        }
        fn unregister(&mut self, _: &mut calloop::Poll) -> calloop::Result<()> {
            Ok(())
        }
        fn before_sleep(
            &mut self,
        ) -> calloop::Result<Option<(calloop::Readiness, calloop::Token)>> {
            self.0.idle();
            Ok(None)
        }
        fn before_handle_events(&mut self, _: calloop::EventIterator<'_>) {
            self.0.active();
        }
    }
    let watchdog = loop_
        .handle()
        .insert_source(Watch(watchdog), |_, _, _| {})?;
    let result = loop_.run(None, &mut app, |app| {
        bead_core::profile::busy_iteration();
        app.sync_desk();
        // A protocol error or a dead socket never recovers, and the Wayland source
        // does not surface every such error: stop once instead of spinning on it.
        if app.failure.is_none()
            && let Some(error) = app.conn.backend().last_error()
        {
            eprintln!("WAYLAND_FATAL {error}");
            app.fail(format!("wayland connection lost: {error}"));
        }
    });
    // Drops the watchdog: the teardown below is not timed.
    loop_.handle().remove(watchdog);
    // B0619: a debounced pearl save still pending runs now, and the store's queued saves reach
    // the disk before the process can exit.
    if app.pearl_save_pending.take().is_some() {
        app.save_pearls();
    }
    bead_core::pearl::flush();
    if let Some(error) = conn.backend().last_error() {
        // Nothing can be released through a dead connection, and every request
        // would log the error again: skip teardown and let the service manager
        // restart the shell.
        std::mem::forget(app);
        return Err(format!("wayland connection lost: {error}").into());
    }
    // The connection lives: release the warm run (final attach, GL objects, upload thread).
    #[cfg(feature = "native-gl")]
    {
        if app.warm.on {
            app.warm_off();
        }
        // B0403: a final write still on the upload thread ends here, with its attach.
        if app.wallpaper_surfaces.iter().any(|s| s.pin.is_some()) {
            app.release_all_wallpaper_runs();
            app.release_wallpaper_gl();
        }
    }
    for s in &app.surfaces {
        println!(
            "ACQUIRE p50_ms={:.3} p99_ms={:.3}",
            percentile(&s.acquire_ms, 0.5),
            percentile(&s.acquire_ms, 0.99)
        );
        println!(
            "METRICS companion={} output={} frames={} allocations={} render_p50_ms={:.3} render_p99_ms={:.3} callback_p50_ms={:.3} callback_p99_ms={:.3} presented_p50_ms={:.3} presented_p99_ms={:.3} presented_samples={} refresh_ns={} kind={} discarded={} swap_p50_ms={:.3} swap_p99_ms={:.3} swap_max_ms={:.3} activate_p99_ms={:.3} frame_p50_ms={:.3} frame_p99_ms={:.3} frame_max_ms={:.3}",
            s.companion,
            s.output.id().protocol_id(),
            s.frames,
            s.allocations,
            percentile(&s.render_ms, 0.50),
            percentile(&s.render_ms, 0.99),
            percentile(&s.callbacks_ms, 0.50),
            percentile(&s.callbacks_ms, 0.99),
            percentile(&s.presented_ms, 0.50),
            percentile(&s.presented_ms, 0.99),
            s.presented_ms.len(),
            s.refresh_ns,
            s.presentation_kind,
            s.discarded,
            percentile(&s.swap_ms, 0.50),
            percentile(&s.swap_ms, 0.99),
            s.swap_ms
                .iter()
                .copied()
                .reduce(f64::max)
                .unwrap_or(f64::NAN),
            percentile(&s.activate_ms, 0.99),
            percentile(&s.frame_ms, 0.50),
            percentile(&s.frame_ms, 0.99),
            s.frame_ms
                .iter()
                .copied()
                .reduce(f64::max)
                .unwrap_or(f64::NAN)
        );
    }
    if let Some(path) = &app.options.report {
        report::save(&app, path)?;
    }
    // Destroy GPU-owned renderer objects while their context/surfaces are alive.
    app.renderer = bead_render::renderer(RendererKind::Cpu)?;
    app.panel.companion = None;
    app.surfaces.clear();
    let _ = conn.flush();
    println!("STOP surfaces=0");
    result?;
    if let Some(e) = app.failure {
        return Err(e.into());
    }
    Ok(())
}
impl App {
    pub(super) fn output_frame_interval(&self, output: &wl_output::WlOutput) -> Duration {
        self.output
            .info(output)
            .and_then(|info| {
                info.modes
                    .iter()
                    .find(|mode| mode.current)
                    .map(|mode| frame_interval_from_refresh_millihz(mode.refresh_rate))
            })
            .unwrap_or_else(|| Duration::from_millis(16))
            .min(UNCONFIRMED_TICK_CAP)
    }
    fn presented_output_frame_interval(&self, output: &wl_output::WlOutput) -> Duration {
        self.surfaces
            .iter()
            .filter(|surface| surface.output == *output && !surface.companion)
            .filter_map(|surface| (surface.refresh_ns > 0).then_some(surface.refresh_ns))
            .min()
            .map_or_else(
                || self.output_frame_interval(output),
                |ns| Duration::from_nanos(u64::from(ns)),
            )
    }
    fn shared_primary_frame_interval(&self) -> Duration {
        self.output
            .outputs()
            .map(|output| self.presented_output_frame_interval(&output))
            .min()
            .unwrap_or_else(|| Duration::from_millis(16))
    }
    pub(super) fn output_mode_changed(&mut self, output: &wl_output::WlOutput) {
        for surface in self
            .surfaces
            .iter_mut()
            .filter(|surface| surface.output == *output)
        {
            surface.refresh_ns = 0;
        }
        for canvas in self
            .canvases
            .values_mut()
            .filter(|canvas| canvas.output == *output)
        {
            canvas.refresh_ns = 0;
        }
        let name = self.output_id(output);
        let interval = self.output_frame_interval(output);
        eprintln!(
            "OUTPUT_FRAME_INTERVAL output={name} origin=mode ns={}",
            interval.as_nanos()
        );
        if let Some(session) = self.output_sessions.get_mut(&name)
            && let Some(source) = &mut session.source
        {
            source.frame_interval(interval);
        }
        if self.active_output.as_deref() == Some(&name)
            && let Some(source) = &mut self.runtime
        {
            source.frame_interval(interval);
        }
        if self.options.primary_factory.is_none() {
            let shared = self.shared_primary_frame_interval();
            if let Some(source) = &mut self.runtime {
                source.frame_interval(shared);
            }
        }
        if self.panel.output.as_ref() == Some(output)
            && let Some(source) = &mut self.panel.runtime
        {
            source.frame_interval(interval);
        }
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.output_mode_changed(output, interval);
        }
        self.pearl_output_mode_changed(output, interval);
        for canvas in self
            .canvases
            .values_mut()
            .filter(|canvas| canvas.output == *output)
        {
            canvas.source.frame_interval(interval);
        }
        self.window_output_mode_changed(&name, interval);
    }
    pub(super) fn output_presented(
        &mut self,
        output: &wl_output::WlOutput,
        output_name: &str,
        companion: bool,
        refresh_ns: u32,
    ) {
        if refresh_ns == 0 {
            return;
        }
        let interval = Duration::from_nanos(u64::from(refresh_ns));
        eprintln!(
            "OUTPUT_FRAME_INTERVAL output={output_name} origin=presented companion={companion} ns={refresh_ns}"
        );
        if companion {
            if self.panel.output.as_ref() == Some(output)
                && let Some(source) = &mut self.panel.runtime
            {
                source.frame_interval(interval);
            }
        } else if self.options.primary_factory.is_some() {
            if self.active_output.as_deref() == Some(output_name) {
                if let Some(source) = &mut self.runtime {
                    source.frame_interval(interval);
                }
            } else if let Some(source) = self
                .output_sessions
                .get_mut(output_name)
                .and_then(|session| session.source.as_mut())
            {
                source.frame_interval(interval);
            }
        } else {
            let fastest = self.shared_primary_frame_interval();
            if let Some(source) = &mut self.runtime {
                source.frame_interval(fastest);
            }
        }
    }
    pub(super) fn output_id(&self, output: &wl_output::WlOutput) -> String {
        self.output
            .info(output)
            .and_then(|i| i.name)
            .unwrap_or_else(|| format!("output-{}", output.id().protocol_id()))
    }

    pub(super) fn fail(&mut self, error: impl std::fmt::Display) {
        self.failure = Some(error.to_string());
        self.signal.stop();
    }
    pub(super) fn ensure_wallpaper(
        &mut self,
        output: &wl_output::WlOutput,
        qh: &QueueHandle<Self>,
    ) {
        let Some(provider) = self.options.wallpaper.clone() else {
            return;
        };
        let Some(info) = self.output.info(output) else {
            return;
        };
        let Some(name) = info.name else {
            return;
        };
        let Some((width, height)) = info
            .modes
            .iter()
            .find(|mode| mode.current)
            .map(|mode| mode.dimensions)
        else {
            return;
        };
        if width <= 0 || height <= 0 {
            return;
        }
        if width as u32 > MAX_WALLPAPER_DIMENSION
            || height as u32 > MAX_WALLPAPER_DIMENSION
            || (width as usize)
                .checked_mul(height as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_none_or(|bytes| bytes > MAX_WALLPAPER_RGBA_BYTES)
        {
            let size = format!("size={width}x{height}");
            log_wallpaper_once("WALLPAPER_OUTPUT_TOO_LARGE", &name, &size);
            return;
        }
        if let Some(index) = self
            .wallpaper_surfaces
            .iter()
            .position(|surface| surface.output == *output)
        {
            let scale_factor = info.scale_factor.max(1);
            let surface = &self.wallpaper_surfaces[index];
            if (surface.width, surface.height, surface.scale_factor)
                == (width as u32, height as u32, scale_factor)
            {
                return;
            }
            // B0403: the upload thread is done with the pool before it goes.
            #[cfg(feature = "native-gl")]
            self.flush_shm_jobs();
            let surface = &mut self.wallpaper_surfaces[index];
            surface.pin = None;
            surface.width = width as u32;
            surface.height = height as u32;
            surface.scale_factor = scale_factor;
            surface.revision = 0;
            surface.viewport_destination = None;
            surface.pixels = None;
            surface.transition = None;
            surface.buffers.clear();
            surface.attached = None;
            surface.staged = None;
            #[cfg(feature = "native-gl")]
            let faded = surface.fade.take();
            if let Ok(pool) = SlotPool::new(4096, &self.shm) {
                surface.pool = pool;
            } else {
                eprintln!("WALLPAPER_SURFACE_ERROR code=pool_recreate");
            }
            surface.release_wait_ms = 0;
            surface.release_timer_pending = false;
            let _ = surface;
            #[cfg(feature = "native-gl")]
            if let Some(run) = faded {
                self.drop_fade_run(run);
                self.release_wallpaper_gl();
            }
            self.prepare_wallpaper(provider, name, width as u32, height as u32);
            return;
        }
        let result = (|| -> Result<WallpaperSurface, Box<dyn Error>> {
            let surface = self.compositor.create_surface(qh);
            let empty = Region::new(&self.compositor)?;
            surface.set_input_region(Some(empty.wl_region()));
            let viewport = self
                .viewporter
                .as_ref()
                .map(|manager| manager.get_viewport(&surface, qh, ()));
            let layer = self.layers.create_layer_surface(
                qh,
                surface,
                Layer::Background,
                Some("bead-wallpaper"),
                Some(output),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_size(0, 0);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::None);
            layer.commit();
            Ok(WallpaperSurface {
                palette: None,
                output: output.clone(),
                name: name.clone(),
                width: width as u32,
                height: height as u32,
                revision: 0,
                release_wait_ms: 0,
                release_timer_pending: false,
                scale_factor: info.scale_factor.max(1),
                #[cfg(feature = "native-gl")]
                fade: None,
                attached: None,
                layer,
                pool: SlotPool::new(4096, &self.shm)?,
                buffers: Vec::with_capacity(2),
                pin: None,
                staged: None,
                viewport,
                viewport_destination: None,
                pixels: None,
                transition: None,
            })
        })();
        match result {
            Ok(surface) => {
                println!(
                    "WALLPAPER_SURFACE_CREATED output={} layer=background input=empty",
                    surface.name
                );
                self.wallpaper_surfaces.push(surface)
            }
            Err(_) => {
                eprintln!("WALLPAPER_SURFACE_ERROR code=create");
                return;
            }
        }
        self.prepare_wallpaper(provider, name, width as u32, height as u32);
    }

    fn prepare_wallpaper(
        &mut self,
        provider: std::sync::Arc<dyn WallpaperProvider>,
        name: String,
        width: u32,
        height: u32,
    ) {
        if !self.wallpaper_jobs.insert(name.clone()) {
            self.wallpaper_dirty.insert(name);
            return;
        }
        let Some(sender) = self.wallpaper_sender.clone() else {
            self.wallpaper_jobs.remove(&name);
            return;
        };
        let failed_name = name.clone();
        // A previous raster is needed only after idle released it. During rapid
        // navigation the surface already owns the transition pixels.
        #[cfg(feature = "native-gl")]
        let fade = self.fade_wanted();
        #[cfg(not(feature = "native-gl"))]
        let fade = false;
        let animate = (self.options.animate || fade)
            && self
                .wallpaper_surfaces
                .iter()
                .find(|surface| surface.name == name)
                .is_none_or(|surface| {
                    surface.pixels.is_none()
                        && surface.transition.is_none()
                        // A fade reads the shown image from the retained buffer when it can.
                        && !(fade && surface.attached.is_some())
                        && !surface.fade_running()
                });
        let confirmed_prepare = self.options.primary_factory.is_some() && !animate;
        std::thread::spawn(move || {
            if confirmed_prepare {
                let mut identity = None;
                let mut duplicate = false;
                let result = provider.prepare_staged(name.clone(), width, height, &mut |frame| {
                    if identity.is_some() || frame.output != name {
                        duplicate = true;
                        return;
                    }
                    identity = Some(crate::WallpaperFrameConfirmation {
                        output: frame.output.clone(),
                        revision: frame.revision,
                        commit_token: frame.commit_token.clone(),
                        accepted: false,
                    });
                    let _ = sender.send(UiEvent::WallpaperFrame(
                        crate::WallpaperFrameEvent::Staged(std::sync::Arc::new(frame)),
                    ));
                });
                match (result, identity, duplicate) {
                    (Ok(Some(frame)), None, false) => {
                        let _ = sender.send(UiEvent::WallpaperFrame(
                            crate::WallpaperFrameEvent::Ready(std::sync::Arc::new(frame)),
                        ));
                    }
                    (Ok(None), Some(mut confirmation), false) => {
                        confirmation.accepted = true;
                        let _ = sender.send(UiEvent::WallpaperFrame(
                            crate::WallpaperFrameEvent::Confirmation(confirmation),
                        ));
                    }
                    (_result, Some(mut confirmation), _) => {
                        confirmation.accepted = false;
                        let _ = sender.send(UiEvent::WallpaperFrame(
                            crate::WallpaperFrameEvent::Confirmation(confirmation),
                        ));
                    }
                    (result, ..) => {
                        if let Err(reason) = result {
                            let reason = format!("reason={reason}");
                            log_wallpaper_once("WALLPAPER_PREPARE_FAILED", &name, &reason);
                        }
                        let _ = sender.send(UiEvent::WallpaperFailed(failed_name));
                    }
                }
            } else {
                match provider.prepare(name.clone(), width, height) {
                    Ok(mut frame) => {
                        if animate {
                            frame.previous_rgba = provider.prepare_transition(&name, width, height);
                        }
                        let _ = sender.send(UiEvent::WallpaperFrame(
                            crate::WallpaperFrameEvent::Ready(std::sync::Arc::new(frame)),
                        ));
                    }
                    Err(reason) => {
                        let reason = format!("reason={reason}");
                        log_wallpaper_once("WALLPAPER_PREPARE_FAILED", &name, &reason);
                        let _ = sender.send(UiEvent::WallpaperFailed(failed_name));
                    }
                }
            }
        });
    }

    pub(super) fn refresh_wallpapers(&mut self) {
        let outputs: Vec<String> = self
            .wallpaper_surfaces
            .iter()
            .map(|surface| surface.name.clone())
            .collect();
        for output in outputs {
            self.request_wallpaper(&output);
        }
    }

    fn request_wallpaper(&mut self, name: &str) {
        let Some(provider) = self.options.wallpaper.clone() else {
            return;
        };
        let Some(surface) = self
            .wallpaper_surfaces
            .iter()
            .find(|surface| surface.name == name)
        else {
            return;
        };
        let Some((width, height)) = self.output.info(&surface.output).and_then(|info| {
            info.modes
                .iter()
                .find(|mode| mode.current)
                .map(|mode| mode.dimensions)
        }) else {
            return;
        };
        self.prepare_wallpaper(provider, name.to_owned(), width as u32, height as u32);
    }

    pub(super) fn complete_wallpaper(&mut self, frame: WallpaperFrame) {
        self.complete_wallpaper_inner(frame, false);
    }

    pub(super) fn stage_wallpaper_frame(&mut self, frame: WallpaperFrame) {
        self.wallpaper_unconfirmed
            .push(crate::WallpaperFrameConfirmation {
                output: frame.output.clone(),
                revision: frame.revision,
                commit_token: frame.commit_token.clone(),
                accepted: false,
            });
        self.complete_wallpaper_inner(frame, true);
    }

    fn complete_wallpaper_inner(&mut self, frame: WallpaperFrame, staged: bool) {
        if !staged {
            self.wallpaper_jobs.remove(&frame.output);
        }
        let output_name = frame.output.clone();
        let current = self
            .options
            .wallpaper
            .as_ref()
            .is_none_or(|provider| provider.is_current(&frame));
        if !current {
            if let Some(provider) = &self.options.wallpaper {
                provider.discarded(&frame.output, frame.revision);
            }
            self.clear_staged_wallpaper_frame(&frame);
            // A newer request may have arrived while this superseded frame was
            // decoding. Retain coalescing, but do not strand that latest request.
            self.request_dirty_wallpaper(&output_name);
            return;
        }
        let palette_key: std::collections::BTreeMap<String, [u8; 4]> = frame
            .palette
            .0
            .iter()
            .map(|(key, value)| (key.clone(), *value))
            .collect();
        let stage_revision = frame.revision;
        let stage_token = frame.commit_token.clone();
        #[cfg(feature = "native-gl")]
        if !staged && self.install_palette_only(&frame, &palette_key) {
            self.request_dirty_wallpaper(&output_name);
            return;
        }
        #[cfg(feature = "native-gl")]
        if !staged && self.install_with_palette_tween(&palette_key, frame.output.as_str()) {
            let installed = frame.revision;
            self.install_wallpaper(frame);
            self.settle_palette_tween_start(&output_name, installed);
            self.request_dirty_wallpaper(&output_name);
            return;
        }
        if self.options.primary_factory.is_some() {
            #[cfg(feature = "native-gl")]
            let tween_wait = staged && self.staged_waits_for_tween(&palette_key, &output_name);
            #[cfg(not(feature = "native-gl"))]
            let tween_wait = false;
            if self.wallpaper_palette.as_ref() == Some(&palette_key)
                || self.output_sessions.is_empty()
                || tween_wait
            {
                if staged {
                    self.wallpaper_pending_frames.push(frame);
                    // The fade throws a staged buffer away, so a tween waits without one.
                    if self.wallpaper_palette_outputs.is_none() && !tween_wait {
                        self.stage_pending_wallpaper(&output_name, stage_revision, &stage_token);
                    }
                    return;
                }
                if let Some(control) = &self.options.control {
                    control.palette_changed(&palette_key);
                }
                self.wallpaper_palette = Some(palette_key);
                self.install_wallpaper(frame);
                self.request_dirty_wallpaper(&output_name);
                return;
            }
            if self
                .wallpaper_palette_outputs
                .as_ref()
                .is_some_and(|pending| pending.palette == palette_key)
            {
                self.wallpaper_pending_frames.push(frame);
                self.stage_pending_wallpaper(&output_name, stage_revision, &stage_token);
                self.request_dirty_wallpaper(&output_name);
                return;
            }
            if self.wallpaper_palette_outputs.is_some() {
                self.discard_pending_wallpapers();
            }
            self.wallpaper_pending_frames.push(frame);
            self.prepare_wallpaper_palette_group(palette_key);
            self.stage_pending_wallpaper(&output_name, stage_revision, &stage_token);
            self.request_dirty_wallpaper(&output_name);
            return;
        }
        if self.wallpaper_palette.as_ref() == Some(&palette_key) || self.runtime.is_none() {
            self.set_wallpaper_palette(palette_key);
            self.install_wallpaper(frame);
        } else {
            if self
                .wallpaper_pending_frames
                .first()
                .is_some_and(|pending| pending.palette.0 != frame.palette.0)
            {
                self.discard_pending_wallpapers();
            }
            if self
                .wallpaper_pending_frames
                .first()
                .is_some_and(|pending| pending.palette.0 == frame.palette.0)
            {
                self.wallpaper_pending_frames.push(frame);
                self.stage_pending_wallpaper(&output_name, stage_revision, &stage_token);
                if self.wallpaper_dirty.remove(&output_name) {
                    self.request_wallpaper(&output_name);
                }
                return;
            }
            let palette = frame.palette.clone();
            self.wallpaper_pending_frames.push(frame);
            match self
                .runtime
                .as_mut()
                .map(|runtime| runtime.wallpaper_palette(palette))
            {
                Some(Ok(Some(scene))) => {
                    let committed = self
                        .runtime
                        .as_mut()
                        .is_some_and(|runtime| runtime.commit());
                    if committed {
                        self.scene = scene;
                        self.wallpaper_palette_settled(&palette_key, true);
                        let qh = self.qh.clone();
                        for index in 0..self.surfaces.len() {
                            self.draw(index, &qh);
                        }
                    } else {
                        self.discard_pending_wallpapers();
                    }
                }
                Some(Ok(None)) => {
                    let staged_async = self
                        .runtime
                        .as_ref()
                        .is_some_and(|runtime| runtime.wallpaper_palette_pending());
                    if !staged_async {
                        self.wallpaper_palette_settled(&palette_key, true);
                    }
                }
                Some(Err(_)) => self.discard_pending_wallpapers(),
                None => {
                    self.set_wallpaper_palette(palette_key.clone());
                    self.commit_pending_wallpapers(&palette_key);
                }
            }
            self.stage_pending_wallpaper(&output_name, stage_revision, &stage_token);
        }
        self.request_dirty_wallpaper(&output_name);
    }

    pub(super) fn confirm_staged_wallpaper(
        &mut self,
        confirmation: crate::WallpaperFrameConfirmation,
    ) {
        let Some(index) = self.wallpaper_unconfirmed.iter().position(|pending| {
            pending.output == confirmation.output
                && pending.revision == confirmation.revision
                && std::sync::Arc::ptr_eq(&pending.commit_token, &confirmation.commit_token)
        }) else {
            return;
        };
        self.wallpaper_unconfirmed.remove(index);
        let frame_index = self.wallpaper_pending_frames.iter().position(|frame| {
            frame.output == confirmation.output
                && frame.revision == confirmation.revision
                && std::sync::Arc::ptr_eq(&frame.commit_token, &confirmation.commit_token)
        });
        if let Some(frame_index) = frame_index
            && self
                .wallpaper_palette_outputs
                .as_ref()
                .is_some_and(|waiting| {
                    frame_matches_palette(
                        &self.wallpaper_pending_frames[frame_index],
                        &waiting.palette,
                    )
                })
        {
            if !confirmation.accepted {
                let retries =
                    self.wallpaper_palette_outputs
                        .as_ref()
                        .map_or_else(Vec::new, |waiting| {
                            aborted_palette_retry_outputs(
                                &confirmation.output,
                                self.wallpaper_dirty.contains(&confirmation.output),
                                &self.wallpaper_pending_frames,
                                &waiting.palette,
                            )
                        });
                if let Some(mut waiting) = self.wallpaper_palette_outputs.take() {
                    waiting.accepted = false;
                    self.finish_wallpaper_palette_group(waiting);
                }
                for output in retries {
                    self.request_wallpaper(&output);
                }
            } else {
                self.try_finish_wallpaper_palette_group();
            }
            self.finish_staged_wallpaper_job(&confirmation.output);
            return;
        }
        if let Some(frame_index) = frame_index {
            let frame = self.wallpaper_pending_frames.remove(frame_index);
            if confirmation.accepted {
                self.complete_wallpaper(frame);
                return;
            } else {
                self.clear_staged_wallpaper_frame(&frame);
                if let Some(provider) = &self.options.wallpaper {
                    provider.discarded(&frame.output, frame.revision);
                }
            }
        }
        self.finish_staged_wallpaper_job(&confirmation.output);
    }

    fn finish_staged_wallpaper_job(&mut self, output: &str) {
        self.wallpaper_jobs.remove(output);
        self.request_dirty_wallpaper(output);
    }

    fn stage_pending_wallpaper(
        &mut self,
        output: &str,
        revision: u64,
        token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
    ) {
        let Some(frame_index) = self.wallpaper_pending_frames.iter().position(|frame| {
            frame.output == output
                && frame.revision == revision
                && std::sync::Arc::ptr_eq(&frame.commit_token, token)
        }) else {
            return;
        };
        let Some(surface_index) = self
            .wallpaper_surfaces
            .iter()
            .position(|surface| surface.name == output)
        else {
            return;
        };
        #[cfg(feature = "native-gl")]
        let palette_only = self
            .palette_only_shown(&self.wallpaper_pending_frames[frame_index])
            .is_some();
        #[cfg(not(feature = "native-gl"))]
        let palette_only = false;
        let (frames, surfaces) = (&self.wallpaper_pending_frames, &mut self.wallpaper_surfaces);
        let frame = &frames[frame_index];
        let surface = &mut surfaces[surface_index];
        if !stage_wanted(
            frame.revision,
            surface.transition.is_some(),
            surface
                .palette
                .as_ref()
                .is_some_and(|palette| palette.0 == frame.palette.0),
            (surface.width, surface.height) == (frame.width, frame.height),
            palette_only,
        ) {
            return;
        }
        let _span = bead_core::profile::Span::new("wallpaper_stage_buffer");
        let _busy = bead_core::profile::Busy::new("wallpaper_stage");
        let staged = if let Ok(index) = prepare_wallpaper_buffer(
            &mut surface.pool,
            &mut surface.buffers,
            frame.width,
            frame.height,
            &frame.rgba,
            None,
            surface.pin.is_some(),
        ) {
            surface.staged = Some(StagedWallpaperBuffer {
                revision,
                token: token.clone(),
                width: frame.width,
                height: frame.height,
                index,
            });
            true
        } else {
            false
        };
        if staged {
            self.schedule_wallpaper_release_poll(output.to_owned());
        }
    }

    fn clear_staged_wallpaper_frame(&mut self, frame: &WallpaperFrame) {
        let cleared = if let Some(surface) = self
            .wallpaper_surfaces
            .iter_mut()
            .find(|surface| surface.name == frame.output)
        {
            if surface.staged.as_ref().is_some_and(|staged| {
                staged.matches(
                    frame.revision,
                    &frame.commit_token,
                    frame.width,
                    frame.height,
                )
            }) {
                surface.staged = None;
                true
            } else {
                false
            }
        } else {
            false
        };
        if cleared {
            self.schedule_wallpaper_release_poll(frame.output.clone());
        }
    }

    fn request_dirty_wallpaper(&mut self, output: &str) {
        if self.wallpaper_dirty.remove(output) {
            self.request_wallpaper(output);
        }
    }

    pub(super) fn wallpaper_failed(&mut self, output: &str) {
        self.wallpaper_jobs.remove(output);
        if self.wallpaper_dirty.remove(output) {
            self.request_wallpaper(output);
        }
    }

    pub(super) fn commit_pending_wallpapers(
        &mut self,
        palette: &std::collections::BTreeMap<String, [u8; 4]>,
    ) {
        let frames = std::mem::take(&mut self.wallpaper_pending_frames);
        let ready: Vec<bool> = frames
            .iter()
            .map(|frame| {
                frame_matches_palette(frame, palette)
                    && !frame_is_unconfirmed(frame, &self.wallpaper_unconfirmed)
                    && self.wallpaper_surfaces.iter().any(|surface| {
                        surface.name == frame.output
                            && wallpaper_frame_installs((surface.width, surface.height), frame)
                    })
                    && self
                        .options
                        .wallpaper
                        .as_ref()
                        .is_none_or(|provider| provider.is_current(frame))
            })
            .collect();
        let superseded = superseded_frames(&frames, &ready);
        let mut keep = Vec::new();
        for (frame, superseded) in frames.into_iter().zip(superseded) {
            let same = frame
                .palette
                .0
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect::<std::collections::BTreeMap<_, _>>()
                == *palette;
            if !same {
                keep.push(frame);
                continue;
            }
            let current = self
                .options
                .wallpaper
                .as_ref()
                .is_none_or(|provider| provider.is_current(&frame));
            if same && current && !superseded {
                if frame_is_unconfirmed(&frame, &self.wallpaper_unconfirmed) {
                    keep.push(frame);
                    continue;
                }
                self.install_wallpaper(frame);
            } else {
                self.clear_staged_wallpaper_frame(&frame);
                if let Some(provider) = &self.options.wallpaper {
                    provider.discarded(&frame.output, frame.revision);
                }
            }
        }
        self.wallpaper_pending_frames = keep;
    }

    pub(super) fn discard_pending_wallpapers(&mut self) {
        self.wallpaper_palette_outputs = None;
        for frame in std::mem::take(&mut self.wallpaper_pending_frames) {
            self.clear_staged_wallpaper_frame(&frame);
            if let Some(provider) = &self.options.wallpaper {
                provider.discarded(&frame.output, frame.revision);
            }
        }
    }

    /// Record the committed presentation palette and give an open panel the same
    /// colors; a panel opened later receives it in `start_panel`.
    pub(super) fn set_wallpaper_palette(
        &mut self,
        palette: std::collections::BTreeMap<String, [u8; 4]>,
    ) {
        self.apply_wallpaper_palette(palette, true);
    }

    pub(super) fn apply_wallpaper_palette(
        &mut self,
        palette: std::collections::BTreeMap<String, [u8; 4]>,
        notify_panel: bool,
    ) {
        if self.wallpaper_palette.as_ref() == Some(&palette) {
            return;
        }
        self.wallpaper_palette = Some(palette.clone());
        // B0416: parked views bake the newest palette once commits pause; a visible fence goes
        // first, and its own commit re-arms this.
        self.warm_sources
            .debounce_palette(&self.loop_handle, |app, generation| {
                if app.wallpaper_palette_outputs.is_none()
                    && let Some(palette) = &app.wallpaper_palette
                {
                    app.warm_sources.dormant_palette(generation, palette);
                }
            });
        if let Some(control) = &self.options.control {
            control.palette_changed(&palette);
        }
        if notify_panel && self.panel.runtime.is_some() {
            self.panel_ui(UiEvent::WallpaperPalette(palette.clone()));
        }
        // Canvases got the palette only at creation, so desktop widgets kept their first tint (B0500).
        let canvases: Vec<_> = self.canvases.keys().cloned().collect();
        for key in canvases {
            self.canvas_ui(&key, UiEvent::WallpaperPalette(palette.clone()));
        }
        if self.overlay.is_some() {
            self.overlay_ui(UiEvent::WallpaperPalette(palette));
        }
    }

    pub(super) fn wallpaper_palette_settled(
        &mut self,
        palette: &std::collections::BTreeMap<String, [u8; 4]>,
        accepted: bool,
    ) {
        self.settle_wallpaper_palette(palette, accepted, false);
    }

    /// A palette group that just finished: its surfaces kept their old buffers until now.
    pub(super) fn finish_wallpaper_palette_group(&mut self, waiting: PendingPalette) {
        self.settle_wallpaper_palette(&waiting.palette, waiting.accepted, true);
    }

    fn settle_wallpaper_palette(
        &mut self,
        palette: &std::collections::BTreeMap<String, [u8; 4]>,
        accepted: bool,
        group: bool,
    ) {
        if let Some(output) = self.active_output.clone()
            && let Some(waiting) = &mut self.wallpaper_palette_outputs
        {
            if waiting.palette != *palette || !waiting.expected.contains(&output) {
                return;
            }
            waiting.settled.insert(output);
            waiting.accepted &= accepted;
            self.try_finish_wallpaper_palette_group();
            return;
        }
        let matching: Vec<_> = self
            .wallpaper_pending_frames
            .iter()
            .filter(|frame| frame_matches_palette(frame, palette))
            .collect();
        if matching.is_empty()
            && self.wallpaper_palette.as_ref() != Some(palette)
            && self.started.elapsed().as_secs_f64() < self.palette_tween_until
        {
            // A step of the running palette tween that a later step already replaced.
            return;
        }
        if matching.is_empty() {
            if accepted && self.wallpaper_palette.as_ref() != Some(palette) {
                self.restore_wallpaper_palette();
            } else if accepted && group {
                // B0367: only a finished group holds buffers back. A palette tween step drew its
                // own output's surfaces when its scene was installed; redrawing every surface here
                // forced unpaced draws of the bars and of an at-rest panel that took no step.
                self.draw_palette_group();
            }
            return;
        }
        if accepted_palette_waits_for_confirmation(
            accepted,
            &self.wallpaper_pending_frames,
            &self.wallpaper_unconfirmed,
            palette,
        ) {
            return;
        }
        let has_current = matching.iter().any(|frame| {
            self.options
                .wallpaper
                .as_ref()
                .is_none_or(|provider| provider.is_current(frame))
        });
        if accepted && has_current {
            bead_core::profile::mark("wallpaper_palette_accepted");
            // The grouped primary flow already committed the current panel epoch.
            // Do not queue a second palette job after that fence has settled.
            self.apply_wallpaper_palette(palette.clone(), self.options.primary_factory.is_none());
            self.commit_pending_wallpapers(palette);
            // The new scenes were prepared while their previous buffers stayed
            // visible. Submit the ready group in this turn, ignoring callbacks
            // belonging to those old buffers.
            self.draw_palette_group();
        } else {
            let mut keep = Vec::new();
            for frame in std::mem::take(&mut self.wallpaper_pending_frames) {
                let same = frame
                    .palette
                    .0
                    .iter()
                    .map(|(key, value)| (key.clone(), *value))
                    .collect::<std::collections::BTreeMap<_, _>>()
                    == *palette;
                if same {
                    self.clear_staged_wallpaper_frame(&frame);
                    if let Some(provider) = &self.options.wallpaper {
                        provider.discarded(&frame.output, frame.revision);
                    }
                } else {
                    keep.push(frame);
                }
            }
            self.wallpaper_pending_frames = keep;
            self.restore_wallpaper_palette();
        }
    }

    fn try_finish_wallpaper_palette_group(&mut self) {
        let Some(waiting) = self.wallpaper_palette_outputs.as_ref() else {
            return;
        };
        if !wallpaper_palette_group_ready(
            waiting,
            &self.wallpaper_pending_frames,
            &self.wallpaper_unconfirmed,
        ) {
            return;
        }
        let waiting = self.wallpaper_palette_outputs.take().unwrap();
        self.finish_wallpaper_palette_group(waiting);
    }

    fn draw_palette_group(&mut self) {
        let qh = self.qh.clone();
        for surface in &mut self.surfaces {
            surface.callbacks.invalidate();
        }
        for index in 0..self.surfaces.len() {
            self.draw(index, &qh);
        }
    }

    /// Every output session that wears the wallpaper palette, and the active one.
    pub(super) fn palette_participants(&self) -> (Vec<(String, u64)>, Option<String>) {
        let mut participants: Vec<_> = self
            .output_sessions
            .iter()
            .map(|(id, session)| (id.clone(), session.epoch))
            .collect();
        let active = self
            .active_output
            .clone()
            .filter(|_| self.runtime.is_some());
        if let Some(id) = &active
            && !participants.iter().any(|(output, _)| output == id)
        {
            participants.push((id.clone(), self.active_output_epoch.unwrap_or_default()));
        }
        (participants, active)
    }

    fn prepare_wallpaper_palette_group(
        &mut self,
        palette_key: std::collections::BTreeMap<String, [u8; 4]>,
    ) {
        let (participants, active) = self.palette_participants();
        if participants.is_empty() && self.panel.runtime.is_none() {
            self.wallpaper_palette_outputs = None;
            return;
        }
        self.wallpaper_palette_outputs = Some(PendingPalette {
            palette: palette_key.clone(),
            expected: participants.iter().map(|(id, _)| id.clone()).collect(),
            settled: Default::default(),
            accepted: true,
            panel_epoch: self.panel.runtime.as_ref().map(|_| self.panel.epoch),
            panel_settled: false,
        });
        // Keep the old buffers visible while bar and companion prepare together.
        if self.panel.runtime.is_some() {
            self.panel_ui(UiEvent::WallpaperPalette(palette_key.clone()));
            if !self
                .panel
                .runtime
                .as_ref()
                .is_some_and(|source| source.wallpaper_palette_pending())
            {
                self.wallpaper_panel_palette_settled(self.panel.epoch, &palette_key, true);
            }
        }
        for (id, epoch) in participants {
            if active.as_ref() == Some(&id) {
                self.ui(UiEvent::WallpaperPalette(palette_key.clone()));
                if !self
                    .runtime
                    .as_ref()
                    .is_some_and(|source| source.wallpaper_palette_pending())
                {
                    self.wallpaper_palette_settled(&palette_key, true);
                }
            } else {
                self.ui(UiEvent::Output(
                    epoch,
                    id,
                    Box::new(UiEvent::WallpaperPalette(palette_key.clone())),
                ));
            }
        }
    }

    pub(super) fn wallpaper_panel_palette_settled(
        &mut self,
        epoch: u64,
        palette: &std::collections::BTreeMap<String, [u8; 4]>,
        accepted: bool,
    ) {
        let settled = self
            .wallpaper_palette_outputs
            .as_mut()
            .is_some_and(|waiting| {
                waiting.palette == *palette && waiting.settle_panel(epoch, accepted)
            });
        if settled {
            self.try_finish_wallpaper_palette_group();
        }
    }

    pub(super) fn wallpaper_panel_released(&mut self, epoch: u64) {
        let palette = self
            .wallpaper_palette_outputs
            .as_ref()
            .filter(|waiting| waiting.panel_epoch == Some(epoch))
            .map(|waiting| waiting.palette.clone());
        if let Some(palette) = palette {
            self.wallpaper_panel_palette_settled(epoch, &palette, true);
        }
    }

    fn restore_wallpaper_palette(&mut self) {
        let Some(previous) = self.wallpaper_palette.clone() else {
            return;
        };
        if self.options.primary_factory.is_some() {
            // Rollback is also a prepare fence: a failed participant must not
            // expose another participant's staged colors while restoration runs.
            self.prepare_wallpaper_palette_group(previous);
        } else if let Some(runtime) = &mut self.runtime {
            let _ = runtime.wallpaper_palette(bead_render::Palette(std::sync::Arc::new(
                previous.into_iter().collect(),
            )));
        }
    }

    pub(super) fn install_wallpaper(&mut self, frame: WallpaperFrame) {
        let _busy = bead_core::profile::Busy::new("frame_install");
        let current = self
            .options
            .wallpaper
            .as_ref()
            .is_none_or(|provider| provider.is_current(&frame));
        if !current {
            if let Some(provider) = &self.options.wallpaper {
                provider.discarded(&frame.output, frame.revision);
            }
            self.clear_staged_wallpaper_frame(&frame);
            return;
        }
        let Some(index) = self
            .wallpaper_surfaces
            .iter()
            .position(|surface| surface.name == frame.output)
            .filter(|&index| {
                let surface = &self.wallpaper_surfaces[index];
                wallpaper_frame_installs((surface.width, surface.height), &frame)
            })
        else {
            // B0551: a frame that cannot install (over the caps, or for another size) is never
            // dropped silently; the output keeps what it shows.
            eprintln!(
                "WALLPAPER_FRAME_REJECTED output={} size={}x{} bytes={}",
                frame.output,
                frame.width,
                frame.height,
                frame.rgba.len()
            );
            if let Some(provider) = &self.options.wallpaper {
                provider.discarded(&frame.output, frame.revision);
            }
            self.clear_staged_wallpaper_frame(&frame);
            return;
        };
        #[cfg(feature = "native-gl")]
        let frame = match self.start_wallpaper_fade(index, frame) {
            Ok(()) => return,
            Err(frame) => frame,
        };
        let output = self.wallpaper_surfaces[index].output.clone();
        let logical = self.output.info(&output).and_then(|info| info.logical_size);
        let surface = &mut self.wallpaper_surfaces[index];
        let staged_matches = surface.staged.as_ref().is_some_and(|staged| {
            staged.matches(
                frame.revision,
                &frame.commit_token,
                frame.width,
                frame.height,
            )
        });
        if surface.staged.is_some() && !staged_matches {
            surface.staged = None;
        }
        let staged_index = surface.staged.as_ref().map(|staged| staged.index);
        let wallpaper_provider = self.options.wallpaper.clone();
        let upload_token = frame.commit_token.clone();
        let upload_output = frame.output.clone();
        let upload_revision = frame.revision;
        let old_pixels = surface
            .transition
            .take()
            .and_then(|transition| transition.target.is_some().then_some(transition.pixels))
            .or_else(|| surface.pixels.take())
            .or(frame.previous_rgba);
        // A colour-scheme change is one coordinated swap. Fading only the
        // wallpaper would leave the new chrome over the old image for 14 frames.
        let transitioning = self.options.animate
            && old_pixels.is_some()
            && surface
                .palette
                .as_ref()
                .is_some_and(|palette| palette.0 == frame.palette.0);
        if transitioning {
            // A staged final image cannot substitute an intermediate blend.
            surface.staged = None;
            surface.transition = Some(WallpaperTransition {
                commit: Some((frame.revision, frame.commit_token.clone())),
                palette: frame.palette.clone(),
                pixels: old_pixels.unwrap(),
                target: Some(frame.rgba),
                remaining: 14,
                uploaded: false,
            });
            surface.pixels = None;
        } else {
            let attached = attach_wallpaper_buffer(
                WallpaperBufferTarget {
                    pool: &mut surface.pool,
                    layer: &surface.layer,
                    buffers: &mut surface.buffers,
                    viewport: surface.viewport.as_ref(),
                    scale_factor: surface.scale_factor,
                    width: surface.width,
                    height: surface.height,
                    logical,
                    reserved_buffer: staged_index,
                    prepared_buffer: staged_index.filter(|_| staged_matches),
                    pinned: surface.pin.is_some(),
                    feedback: self
                        .presentation
                        .as_ref()
                        .map(|p| (p, &self.qh, frame.revision)),
                },
                &frame.rgba,
                || {
                    if let Some(provider) = &wallpaper_provider {
                        provider.uploaded(&upload_output, upload_revision, &upload_token);
                    }
                },
            );
            let Ok(selected) = attached else {
                // The accepted pair must survive buffer backpressure. Reuse the
                // transition retry slot without a second raster or a fade.
                surface.transition = Some(WallpaperTransition {
                    commit: Some((frame.revision, frame.commit_token)),
                    palette: frame.palette,
                    pixels: frame.rgba,
                    target: None,
                    remaining: 0,
                    uploaded: false,
                });
                surface.pixels = old_pixels;
                surface.release_wait_ms = 0;
                self.schedule_wallpaper_tick(frame.output);
                return;
            };
            surface.attached = Some(selected);
            if staged_matches {
                surface.staged = None;
            }
            surface.pixels = self.options.animate.then_some(frame.rgba);
        }
        surface.palette = Some(frame.palette.clone());
        surface.release_wait_ms = 0;
        surface.revision = frame.revision;
        let output = frame.output.clone();
        let revision = frame.revision;
        if transitioning {
            // A retry retains the notification until a target buffer really attaches.
            self.wallpaper_tick(&output);
        } else {
            self.wallpaper_committed(&output, revision, &frame.commit_token, false);
            self.schedule_wallpaper_release_poll(output);
        }
    }

    pub(super) fn wallpaper_committed(
        &self,
        output: &str,
        revision: u64,
        token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
        transitioning: bool,
    ) {
        if let Some(provider) = &self.options.wallpaper {
            provider.committed(output, revision, token);
        }
        bead_core::profile::mark("wallpaper_surface_committed");
        if let Some(surface) = self
            .wallpaper_surfaces
            .iter()
            .find(|surface| surface.name == output)
        {
            println!(
                "WALLPAPER_SURFACE_COMMITTED output={} revision={} width={} height={} transition={}",
                output, revision, surface.width, surface.height, transitioning
            );
        }
    }

    pub(super) fn wallpaper_tick(&mut self, output: &str) {
        let Some(index) = self
            .wallpaper_surfaces
            .iter()
            .position(|surface| surface.name == output)
        else {
            return;
        };
        let output_handle = self.wallpaper_surfaces[index].output.clone();
        let logical = self
            .output
            .info(&output_handle)
            .and_then(|info| info.logical_size);
        let wallpaper_provider = self.options.wallpaper.clone();
        let (finished, commit) = {
            let surface = &mut self.wallpaper_surfaces[index];
            let Some(transition) = surface.transition.as_mut() else {
                return;
            };
            let prepared_buffer = transition
                .commit
                .as_ref()
                .filter(|_| transition.target.is_none())
                .and_then(|(revision, token)| {
                    surface.staged.as_ref().and_then(|staged| {
                        staged
                            .matches(*revision, token, surface.width, surface.height)
                            .then_some(staged.index)
                    })
                });
            let upload_event = transition
                .commit
                .as_ref()
                .map(|(revision, token)| (*revision, token.clone()));
            let first_upload = !transition.uploaded;
            if let Some(target) = &transition.target {
                let remaining = transition.remaining.max(1) as u16;
                for (current, target) in transition.pixels.iter_mut().zip(target.iter()) {
                    *current =
                        ((*current as u16 * (remaining - 1) + *target as u16) / remaining) as u8;
                }
                transition.remaining = transition.remaining.saturating_sub(1);
                if transition.remaining == 0 {
                    transition.pixels.copy_from_slice(target);
                }
            }
            let attached = attach_wallpaper_buffer(
                WallpaperBufferTarget {
                    pool: &mut surface.pool,
                    layer: &surface.layer,
                    buffers: &mut surface.buffers,
                    viewport: surface.viewport.as_ref(),
                    scale_factor: surface.scale_factor,
                    width: surface.width,
                    height: surface.height,
                    logical,
                    reserved_buffer: surface.staged.as_ref().map(|staged| staged.index),
                    prepared_buffer,
                    pinned: surface.pin.is_some(),
                    feedback: self
                        .presentation
                        .as_ref()
                        .zip(transition.commit.as_ref())
                        .map(|(p, (revision, _))| (p, &self.qh, *revision)),
                },
                &transition.pixels,
                || {
                    if first_upload
                        && let (Some(provider), Some((revision, token))) =
                            (&wallpaper_provider, &upload_event)
                    {
                        provider.uploaded(output, *revision, token);
                    }
                },
            );
            if let Ok(selected) = attached {
                surface.attached = Some(selected);
            }
            if attached.is_err() {
                (false, None)
            } else {
                transition.uploaded = true;
                if prepared_buffer.is_some() {
                    surface.staged = None;
                }
                surface.palette = Some(transition.palette.clone());
                if let Some((revision, _)) = &transition.commit {
                    surface.revision = *revision;
                }
                let commit = transition
                    .commit
                    .take()
                    .map(|(revision, token)| (revision, token, transition.target.is_some()));
                if transition.remaining == 0 {
                    let transition = surface.transition.take().unwrap();
                    surface.pixels = Some(transition.pixels);
                    (true, commit)
                } else {
                    (false, commit)
                }
            }
        };
        if let Some((revision, token, fading)) = commit {
            self.wallpaper_committed(output, revision, &token, fading);
        }
        if !finished {
            self.schedule_wallpaper_tick(output.to_owned());
        }
        self.schedule_wallpaper_release_poll(output.to_owned());
    }

    pub(super) fn schedule_wallpaper_tick(&self, output: String) {
        let handle = self.loop_handle.clone();
        if handle
            .insert_source(
                Timer::from_duration(Duration::from_millis(15)),
                move |_, _, app| {
                    app.wallpaper_tick(&output);
                    TimeoutAction::Drop
                },
            )
            .is_err()
        {
            eprintln!("WALLPAPER_SURFACE_ERROR code=transition_timer");
        }
    }

    pub(super) fn schedule_wallpaper_release_poll(&mut self, output: String) {
        let Some(surface) = self
            .wallpaper_surfaces
            .iter_mut()
            .find(|surface| surface.name == output)
        else {
            return;
        };
        if surface.release_timer_pending {
            return;
        }
        surface.release_timer_pending = true;
        let handle = self.loop_handle.clone();
        let callback_output = output.clone();
        if handle
            .insert_source(
                Timer::from_duration(Duration::from_millis(100)),
                move |_, _, app| {
                    app.release_wallpaper_buffers(&callback_output);
                    TimeoutAction::Drop
                },
            )
            .is_err()
        {
            if let Some(surface) = self
                .wallpaper_surfaces
                .iter_mut()
                .find(|surface| surface.name == output)
            {
                surface.release_timer_pending = false;
            }
            eprintln!("WALLPAPER_SURFACE_ERROR code=release_timer");
        }
    }

    fn release_wallpaper_buffers(&mut self, output: &str) {
        let Some(index) = self
            .wallpaper_surfaces
            .iter()
            .position(|surface| surface.name == output)
        else {
            return;
        };
        self.wallpaper_surfaces[index].release_timer_pending = false;
        // B0403: a pinned pool stays until its job answered.
        let surface = &self.wallpaper_surfaces[index];
        if surface.staged.is_some() || surface.pin.is_some() {
            let surface = &mut self.wallpaper_surfaces[index];
            surface.release_wait_ms = surface.release_wait_ms.saturating_add(100);
            if surface.release_wait_ms <= 3000 {
                self.schedule_wallpaper_release_poll(output.to_owned());
            }
            return;
        }
        if self.wallpaper_surfaces[index].buffers.is_empty() {
            return;
        }
        let released = self.wallpaper_surfaces[index]
            .buffers
            .iter_mut()
            .all(|buffer| !buffer.slot().has_active_buffers());
        let replacement_pool = if released {
            match SlotPool::new(4096, &self.shm) {
                Ok(pool) => Some(pool),
                Err(_) => {
                    eprintln!("WALLPAPER_SURFACE_ERROR code=pool_recreate");
                    None
                }
            }
        } else {
            None
        };
        let surface = &mut self.wallpaper_surfaces[index];
        if released {
            surface.buffers.clear();
            surface.attached = None;
            surface.staged = None;
            surface.pixels = None;
            if let Some(pool) = replacement_pool {
                surface.pool = pool;
            }
            surface.release_wait_ms = 0;
            surface.release_timer_pending = false;
            if surface.transition.is_none() {
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                unsafe {
                    libc::malloc_trim(0);
                }
            }
            println!(
                "WALLPAPER_BUFFER_RELEASED output={} revision={}",
                surface.name, surface.revision
            );
        } else {
            surface.release_wait_ms = surface.release_wait_ms.saturating_add(100);
            if surface.release_wait_ms <= 3000 {
                self.schedule_wallpaper_release_poll(output.to_owned());
            } else if surface.release_wait_ms == 3100 {
                let compositor = if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
                    "hyprland"
                } else if std::env::var_os("NIRI_SOCKET").is_some() {
                    "niri"
                } else {
                    "unknown"
                };
                eprintln!(
                    "WALLPAPER_BUFFER_RETAINED output={} compositor={} reason=no_release",
                    surface.name, compositor
                );
            }
        }
    }

    pub(super) fn add_output(&mut self, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.ensure_wallpaper(&output, qh);
        // B0552: hidden, it makes only the surface an xdg toplevel in place starts from (a window,
        // a native pearl): no bar, session or layer of the shell's own.
        let kind = self.panel.pearl.map(|info| info.kind);
        let xdg = kind == Some(pearls::Kind::Pearl) && self.xdg_pearls();
        let hidden = self.hidden;
        if pearls::groups::hidden_skips(hidden, pearls::toplevel(kind, xdg)) {
            return;
        }
        let output_id = self
            .output
            .info(&output)
            .and_then(|i| i.name)
            .unwrap_or_else(|| format!("output-{}", output.id().protocol_id()));
        let eligible = self.options.output.as_ref().is_none_or(|name| {
            self.output.info(&output).and_then(|i| i.name).as_ref() == Some(name)
        });
        let per_output = self.options.primary_factory.is_some() && eligible && !hidden;
        let primary = eligible;
        if per_output
            && let Some(previous) = self
                .surfaces
                .iter()
                .find(|s| s.output == output)
                .map(|s| s.output_name.clone())
            && previous != output_id
            && let Some(mut session) = self.output_sessions.remove(&previous)
        {
            let epoch = session.epoch;
            session.id = output_id.clone();
            self.output_sessions.insert(output_id.clone(), session);
            for surface in self.surfaces.iter_mut().filter(|s| s.output == output) {
                surface.output_name = output_id.clone();
            }
            if self.active_input_output.as_ref() == Some(&previous) {
                self.active_input_output = Some(output_id.clone());
            }
            if let Some(pending) = &mut self.wallpaper_palette_outputs {
                if pending.expected.remove(&previous) {
                    pending.expected.insert(output_id.clone());
                }
                if pending.settled.remove(&previous) {
                    pending.settled.insert(output_id.clone());
                }
            }
            println!("UI_SESSION_NAMED output={output_id} previous={previous} epoch={epoch}");
            self.ui(UiEvent::Output(
                epoch,
                output_id.clone(),
                Box::new(UiEvent::OutputName(output_id.clone())),
            ));
        }
        // An output transaction temporarily owns its session in the active
        // slot. Opening its companion can re-enter here before it is restored.
        if per_output
            && self.active_output.as_ref() != Some(&output_id)
            && !self.output_sessions.contains_key(&output_id)
        {
            let factory = self.options.primary_factory.as_ref().unwrap();
            let epoch = self.next_session_epoch;
            self.next_session_epoch = self.next_session_epoch.wrapping_add(1).max(1);
            match factory(output_id.clone()) {
                Ok(mut source) => {
                    if let Some(sender) = self.event_sender.clone() {
                        let service_sender = sender.clone();
                        let service_id = output_id.clone();
                        source.services(Box::new(move |event| {
                            let _ = service_sender.send(UiEvent::Output(
                                epoch,
                                service_id.clone(),
                                Box::new(event),
                            ));
                        }));
                        let watch_sender = sender;
                        let watch_id = output_id.clone();
                        if let Err(error) = source.watch(Box::new(move |result| {
                            let event = match result {
                                Ok(()) => UiEvent::Reload,
                                Err(error) => UiEvent::WatchError(error),
                            };
                            let _ = watch_sender.send(UiEvent::Output(
                                epoch,
                                watch_id.clone(),
                                Box::new(event),
                            ));
                        })) {
                            eprintln!(
                                "OUTPUT_SESSION_WATCH_ERROR output={output_id} error={error}"
                            );
                        }
                    }
                    source.frame_interval(self.output_frame_interval(&output));
                    self.output_sessions.insert(
                        output_id.clone(),
                        OutputSession {
                            id: output_id.clone(),
                            epoch,
                            source: Some(source),
                            scene: self.scene.clone(),
                            ui_serial: 0,
                            initialized: false,
                            animations: Default::default(),
                            reload_pending: false,
                            reload_due: false,
                        },
                    );
                    println!("UI_SESSION_CREATED output={output_id} epoch={epoch}");
                    let pending_palette =
                        self.wallpaper_palette_outputs.as_mut().and_then(|pending| {
                            pending
                                .expected
                                .insert(output_id.clone())
                                .then(|| pending.palette.clone())
                        });
                    if let Some(palette) = pending_palette {
                        self.ui(UiEvent::Output(
                            epoch,
                            output_id.clone(),
                            Box::new(UiEvent::WallpaperPalette(palette)),
                        ));
                    }
                }
                Err(error) => {
                    eprintln!("OUTPUT_SESSION_ERROR output={output_id} error={error}");
                    return;
                }
            }
        }
        let selected = self.panel.spec.is_none()
            || (self.panel.target && self.panel.output.as_ref() == Some(&output));
        if !primary && !(selected && self.panel.companion.is_some()) {
            return;
        }
        // With the bar off its surfaces are never created but still counted, so the
        // next surface on this output is recognised as the panel's.
        let count = self.surfaces.iter().filter(|s| s.output == output).count()
            + if primary && !self.bar_off && !hidden {
                0
            } else {
                self.options.surface_count
            };
        let total =
            self.options.surface_count + usize::from(self.panel.companion.is_some() && selected);
        let companion = count == self.options.surface_count;
        if count >= total {
            return;
        }
        let result = (|| -> Result<Surface, Box<dyn Error>> {
            let surface = self.compositor.create_surface(qh);
            let empty = Region::new(&self.compositor)?;
            let companion_closed = !self.panel.target
                || self.panel.spec.is_none()
                || self.panel.spec.as_ref().is_some_and(|s| s.passive);
            if starts_input_less(
                self.options.interactive,
                companion,
                companion_closed,
                self.options.bar || self.options.panel,
            ) {
                surface.set_input_region(Some(empty.wl_region()));
            }
            let fractional = if self.viewporter.is_some() {
                self.fractional
                    .as_ref()
                    .map(|m| m.get_fractional_scale(&surface, qh, surface.clone()))
            } else {
                None
            };
            let viewport = if fractional.is_some() {
                self.viewporter
                    .as_ref()
                    .map(|m| m.get_viewport(&surface, qh, ()))
            } else {
                None
            };
            let layer = self.layers.create_layer_surface(
                qh,
                surface,
                if companion && self.panel.spec.as_ref().is_some_and(|spec| spec.overlay) {
                    Layer::Overlay
                } else {
                    Layer::Top
                },
                Some(&self.options.namespace),
                Some(&output),
            );
            let content = companion || (self.options.panel && self.options.content_size);
            let scene = if companion {
                &self.panel.companion.as_ref().unwrap().0
            } else {
                &self.scene
            };
            let anchor = if content {
                panels::content_anchor(
                    scene
                        .motion
                        .as_ref()
                        .map(|m| m.edge)
                        .unwrap_or(self.options.edge),
                )
            } else if self.options.panel {
                Anchor::all()
            } else {
                match self.options.edge {
                    bead_core::Edge::Top => Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
                    bead_core::Edge::Bottom => Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    bead_core::Edge::Left => Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM,
                    bead_core::Edge::Right => Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM,
                }
            };
            let size = if content {
                panels::initial_extent(scene, self.panel.open_extent.filter(|_| companion))
            } else if self.options.bar && !companion {
                self.bar_size()
            } else if self.options.panel || companion {
                (0, 0)
            } else {
                (0, 32)
            };
            let exclusive_zone = if self.options.test_passive {
                -1
            } else if self.options.bar && !companion {
                if self.options.bar_exclusive {
                    self.bar_thickness() as i32
                } else {
                    0
                }
            } else if self.options.panel || companion {
                -1
            } else {
                0
            };
            let keyboard = if self.options.test_passive || (companion && !self.panel.target) {
                KeyboardInteractivity::None
            } else if !self.options.test_passive
                && ((companion
                    && !self.panel.detached()
                    && self.focus_held()
                    && self
                        .panel
                        .runtime
                        .as_ref()
                        .is_none_or(|source| source.outside_dismiss())
                    && self
                        .panel
                        .spec
                        .as_ref()
                        .is_some_and(|s| s.keyboard_focus && !s.text_focus_only))
                    || (self.options.test_keyboard && !companion))
            {
                KeyboardInteractivity::Exclusive
            } else if (self.options.interactive && self.options.keyboard_focus && !companion)
                || (companion
                    && (self.panel.detached()
                        || !self.focus_held()
                        || self
                            .panel
                            .runtime
                            .as_ref()
                            .is_some_and(|source| !source.outside_dismiss()))
                    && self
                        .panel
                        .spec
                        .as_ref()
                        .is_some_and(|s| s.keyboard_focus && !s.text_focus_only))
            {
                KeyboardInteractivity::OnDemand
            } else {
                KeyboardInteractivity::None
            };
            let layer = layer_role::LayerRole::new(
                layer,
                layer_role::LayerState {
                    anchor,
                    size,
                    margin: [0; 4],
                    exclusive_zone,
                    keyboard,
                },
            );
            let layer_motion = self
                .layer_motion_manager
                .as_ref()
                .map(|manager| manager.create(layer.wl_surface(), qh));
            let layer_promotion = self
                .layer_promotion_manager
                .as_ref()
                .map(|manager| manager.create(layer.wl_surface(), qh));
            if companion {
                self.position_panel_surface(&layer, &output, scene);
            }
            layer.commit();
            let scale120 = self
                .output
                .info(&output)
                .map_or(120, |i| i.scale_factor.max(1) as u32 * 120);
            Ok(Surface {
                pointer_visual: None,
                decorations: None,
                background: None,
                background_size: None,
                logical_size: (0, 0),
                background_visible: false,
                companion,
                output: output.clone(),
                output_name: output_id.clone(),
                layer,
                layer_motion,
                layer_promotion,
                layer_promoted: false,
                promotion_serial: 0,
                promotion_state: Default::default(),
                promoted_body_origin: None,
                promoted_size: None,
                promoted_body_size: None,
                promotion_reset_motion: false,
                layer_motion_active: false,
                layer_motion_open: None,
                layer_motion_plan: None,
                layer_motion_ui_serial: 0,
                layer_motion_resting_offset: None,
                panel_unmapped: false,
                native: None,
                prepared_native: None,
                handoff: None,
                pool: SlotPool::new(4096, &self.shm)?,
                #[cfg(feature = "wgpu")]
                gpu: None,
                #[cfg(feature = "native-gl")]
                gl: None,
                #[cfg(feature = "native-gl")]
                gl_prepared: false,
                #[cfg(feature = "native-gl")]
                gl_prepare_pending: false,
                buffers: Vec::new(),
                width: 0,
                height: 32,
                native_configure_size: None,
                scale120,
                configured: false,
                ready: false,
                callbacks: Default::default(),
                input_visible: None,
                input_rect: None,
                input_islands: None,
                keyboard_visible: None,
                redraw: false,
                fractional,
                viewport,
                geometry: (0, 0),
                offset: (0., 0.),
                input_content_offset: (0., 0.),
                format: PixelFormat::Bgra,
                previous: None,
                visual_damage: Default::default(),
                ahead: None,
                allocations: 0,
                shm_trim_pending: false,
                heap_trimmed_ui_serial: u64::MAX,
                heap_trim_generation: None,
                frames: 0,
                render_ms: Vec::new(),
                frame_ms: Vec::new(),
                acquire_ms: Vec::new(),
                swap_ms: Vec::new(),
                activate_ms: Vec::new(),
                callbacks_ms: Vec::new(),
                last_callback: None,
                callback_sent_ago: 0.,
                presented_ms: Vec::new(),
                last_presented: None,
                refresh_ns: 0,
                presentation_kind: 0,
                discarded: 0,
                presented_generation: None,
                recovered_generation: None,
                ui_serial: if companion {
                    self.panel.ui_serial
                } else {
                    self.primary_ui_serial
                },
                last_submitted_ui_serial: if companion {
                    self.panel.ui_serial
                } else {
                    self.primary_ui_serial
                },
                scale_relayout_pending: false,
                resources_retry_pending: false,
                refused_draws: 0,
            })
        })();
        match result {
            Ok(s) => {
                self.surfaces.push(s);
                if self.surfaces.iter().filter(|s| s.output == output).count() < total {
                    self.add_output(qh, output);
                }
            }
            Err(e) => self.fail(e),
        }
    }
}

pub(super) struct WallpaperBufferTarget<'a> {
    pub(super) pool: &'a mut SlotPool,
    pub(super) layer: &'a LayerSurface,
    pub(super) buffers: &'a mut Vec<smithay_client_toolkit::shm::slot::Buffer>,
    pub(super) viewport: Option<&'a WpViewport>,
    pub(super) scale_factor: i32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) logical: Option<(i32, i32)>,
    pub(super) reserved_buffer: Option<usize>,
    pub(super) prepared_buffer: Option<usize>,
    /// B0403: a job of the upload thread holds the pool (`WallpaperSurface::pin`).
    pub(super) pinned: bool,
    pub(super) feedback: Option<(&'a WpPresentation, &'a QueueHandle<App>, u64)>,
}

/// Whether a staged frame gets its SHM buffer built ahead of its confirmation. B0478: not a
/// palette-only frame its output adopts (the daemon's confirmation of the pixels a fade already
/// shows): it is never attached, and the copy cost ~8 ms per output mid-fade. The buffer is only a
/// head start: an attach without it builds one from the frame's pixels.
fn stage_wanted(
    revision: u64,
    transition: bool,
    same_palette: bool,
    same_size: bool,
    palette_only: bool,
) -> bool {
    revision != 0 && !transition && !same_palette && same_size && !palette_only
}

fn prepare_wallpaper_buffer(
    pool: &mut SlotPool,
    buffers: &mut Vec<smithay_client_toolkit::shm::slot::Buffer>,
    width: u32,
    height: u32,
    rgba: &[u8],
    reserved: Option<usize>,
    pinned: bool,
) -> Result<usize, String> {
    let (index, bytes) =
        wallpaper_canvas(pool, buffers, (width, height), rgba.len(), reserved, pinned)?;
    write_bgra(bytes, rgba);
    Ok(index)
}

/// A free SHM slot for a wallpaper of `len` bytes and its bytes, unwritten (B0403: the upload
/// thread may write them).
pub(super) fn wallpaper_canvas<'a>(
    pool: &'a mut SlotPool,
    buffers: &mut Vec<smithay_client_toolkit::shm::slot::Buffer>,
    (width, height): (u32, u32),
    len: usize,
    reserved: Option<usize>,
    pinned: bool,
) -> Result<(usize, &'a mut [u8]), String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("wallpaper frame too large")?;
    if width == 0
        || height == 0
        || width > MAX_WALLPAPER_DIMENSION
        || height > MAX_WALLPAPER_DIMENSION
        || expected > MAX_WALLPAPER_RGBA_BYTES
        || len != expected
    {
        return Err("wallpaper frame size mismatch".into());
    }
    let stride = i32::try_from(width.checked_mul(4).ok_or("wallpaper stride overflow")?)
        .map_err(|_| "wallpaper stride overflow")?;
    let buffer_width = i32::try_from(width).map_err(|_| "wallpaper width overflow")?;
    let buffer_height = i32::try_from(height).map_err(|_| "wallpaper height overflow")?;
    let writable: Vec<bool> = buffers.iter().map(|b| b.canvas(pool).is_some()).collect();
    let index = match wallpaper_slot(&writable, reserved, pinned)? {
        Some(index) => index,
        None => {
            let (buffer, _) = pool
                .create_buffer(
                    buffer_width,
                    buffer_height,
                    stride,
                    wl_shm::Format::Argb8888,
                )
                .map_err(|_| "wallpaper SHM allocation failed")?;
            buffers.push(buffer);
            buffers.len() - 1
        }
    };
    let bytes = buffers[index]
        .canvas(pool)
        .ok_or("wallpaper buffer unavailable")?;
    Ok((index, bytes))
}

/// The slot a wallpaper write takes: a writable one other than `reserved`, else a new one
/// (`None`) while fewer than two exist. B0403: none while a job pins the pool: the write could
/// hit the job's slot, and growing the pool remaps it under the job.
pub(super) fn wallpaper_slot(
    writable: &[bool],
    reserved: Option<usize>,
    pinned: bool,
) -> Result<Option<usize>, &'static str> {
    if pinned {
        return Err("wallpaper buffers busy");
    }
    match (0..writable.len()).find(|&index| writable[index] && Some(index) != reserved) {
        Some(index) => Ok(Some(index)),
        None if writable.len() < 2 => Ok(None),
        None => Err("wallpaper buffers busy"),
    }
}

pub(super) fn attach_wallpaper_buffer(
    target: WallpaperBufferTarget<'_>,
    rgba: &[u8],
    on_upload: impl FnOnce(),
) -> Result<usize, String> {
    let WallpaperBufferTarget {
        pool,
        layer,
        buffers,
        viewport,
        scale_factor,
        width,
        height,
        logical,
        reserved_buffer,
        prepared_buffer,
        pinned,
        feedback,
    } = target;
    // A prepared buffer holds its pixels already (B0403: the final write may have taken `rgba`);
    // `prepare_wallpaper_buffer` checks the size.
    let selected = if let Some(index) = prepared_buffer {
        if Some(index) != reserved_buffer || index >= buffers.len() {
            return Err("staged wallpaper buffer unavailable".into());
        }
        index
    } else {
        prepare_wallpaper_buffer(pool, buffers, width, height, rgba, reserved_buffer, pinned)?
    };
    let buffer = buffers
        .get(selected)
        .ok_or("wallpaper buffer unavailable")?;
    if let Some(viewport) = viewport {
        if let Some((width, height)) = logical {
            viewport.set_destination(width.max(1), height.max(1));
        }
        layer.wl_surface().set_buffer_scale(1);
    } else {
        layer.wl_surface().set_buffer_scale(scale_factor.max(1));
    }
    buffer
        .attach_to(layer.wl_surface())
        .map_err(|_| "wallpaper buffer still active")?;
    on_upload();
    if let Some((presentation, qh, revision)) = feedback {
        presentation.feedback(
            layer.wl_surface(),
            qh,
            PresentationData {
                content: false,
                surface: layer.wl_surface().clone(),
                generation: revision,
                source_epoch: 0,
                visibility: 0,
                update: revision,
            },
        );
    }
    layer.wl_surface().damage_buffer(
        0,
        0,
        i32::try_from(width).map_err(|_| "wallpaper width overflow")?,
        i32::try_from(height).map_err(|_| "wallpaper height overflow")?,
    );
    layer.commit();
    Ok(selected)
}

/// Whether a new layer surface starts with an empty input region. Only the bar and a
/// panel-mode primary have a rule that later sets their hit area; any other primary
/// (a panels-only app's) draws nothing interactive, so it must never cover the desktop.
fn starts_input_less(
    interactive: bool,
    companion: bool,
    companion_closed: bool,
    has_hit_rule: bool,
) -> bool {
    !interactive
        || if companion {
            companion_closed
        } else {
            !has_hit_rule
        }
}

#[cfg(test)]
mod slot_tests {
    use super::{wallpaper_slot, write_bgra};

    #[test]
    fn a_pinned_pool_is_never_written_or_grown_and_the_write_retries() {
        // (writable per buffer, reserved (staged), pinned)
        assert_eq!(wallpaper_slot(&[false, true], None, false), Ok(Some(1)));
        assert_eq!(wallpaper_slot(&[true, true], Some(0), false), Ok(Some(1)));
        assert_eq!(
            wallpaper_slot(&[false], None, false),
            Ok(None),
            "a second slot is made"
        );
        assert!(
            wallpaper_slot(&[false, false], None, false).is_err(),
            "backpressure"
        );
        assert!(
            wallpaper_slot(&[false, true], None, true).is_err(),
            "the free slot may be the job's own (a release write)"
        );
        assert!(
            wallpaper_slot(&[false], None, true).is_err(),
            "growing would remap the pool under the job: deferred to the retry path"
        );
        assert!(wallpaper_slot(&[], None, true).is_err());
    }

    /// B0403 micro-measurement (printed, not asserted): `cargo test -p bead-wayland --lib
    /// shm_write_timing -- --ignored --nocapture`. The copies are libc's, so a debug build shows
    /// their page-fault share; `write_bgra`'s loop is unoptimized there.
    #[test]
    #[ignore]
    fn shm_write_timing() {
        // B0478: a 2880x1800 and a 3440x1440 output.
        for len in [2880 * 1800 * 4, 3440 * 1440 * 4] {
            shm_write_timing_at(len);
        }
    }
    fn shm_write_timing_at(len: usize) {
        let ms = |began: std::time::Instant| began.elapsed().as_secs_f64() * 1e3;
        // SAFETY: plain libc calls on a fresh memfd this test owns; `unmap` ends each mapping.
        let fresh_shm = || unsafe {
            let fd = libc::memfd_create(c"bead-b0403".as_ptr(), 0);
            assert!(fd >= 0 && libc::ftruncate(fd, len as i64) == 0);
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            let map = libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, fd, 0);
            libc::close(fd);
            assert_ne!(map, libc::MAP_FAILED);
            std::slice::from_raw_parts_mut(map.cast::<u8>(), len)
        };
        // SAFETY: a mapping of `fresh_shm`, not used afterwards.
        let unmap = |bytes: &mut [u8]| unsafe { libc::munmap(bytes.as_mut_ptr().cast(), len) };
        let source = vec![7u8; len];
        let mut line = format!("B0403_TIMING bytes={len}");
        for pass in 0..3 {
            let (copied, swizzled) = (fresh_shm(), fresh_shm());
            let began = std::time::Instant::now();
            copied.copy_from_slice(&source);
            let (copy_fresh, began) = (ms(began), std::time::Instant::now());
            copied.copy_from_slice(&source);
            let (copy_reused, began) = (ms(began), std::time::Instant::now());
            write_bgra(swizzled, &source);
            let (bgra_fresh, began) = (ms(began), std::time::Instant::now());
            write_bgra(swizzled, &source);
            let (bgra_reused, began) = (ms(began), std::time::Instant::now());
            drop(std::hint::black_box(source.to_vec()));
            let vec_fresh = ms(began);
            unmap(copied);
            unmap(swizzled);
            line += &format!(
                " pass{pass}=memcpy_shm_fresh:{copy_fresh:.2},memcpy_shm_reused:{copy_reused:.2},\
                 write_bgra_shm_fresh:{bgra_fresh:.2},write_bgra_shm_reused:{bgra_reused:.2},\
                 to_vec_fresh:{vec_fresh:.2}"
            );
        }
        println!("{line}");
    }
}

#[cfg(test)]
mod input_rule_tests {
    use super::starts_input_less;

    #[test]
    fn only_surfaces_with_a_hit_rule_start_with_input() {
        assert!(
            starts_input_less(true, false, false, false),
            "panels-only primary"
        );
        assert!(
            !starts_input_less(true, false, false, true),
            "bar or panel primary"
        );
        assert!(
            starts_input_less(false, false, false, true),
            "non-interactive"
        );
        assert!(
            starts_input_less(true, true, true, false),
            "closed companion"
        );
        assert!(
            !starts_input_less(true, true, false, false),
            "open companion"
        );
    }
}

pub(super) fn write_bgra(bytes: &mut [u8], rgba: &[u8]) {
    let (pixels, pixel_remainder) = bytes.as_chunks_mut::<4>();
    let (colors, color_remainder) = rgba.as_chunks::<4>();
    debug_assert!(pixel_remainder.is_empty() && color_remainder.is_empty());
    for (pixel, color) in pixels.iter_mut().zip(colors) {
        *pixel = [color[2], color[1], color[0], color[3]];
    }
}

/// B0607: true when `(serial, shape)` differs from the last pair sent, and remembers it.
/// Every `set_shape` on the cursor device goes through this, so a repeat costs no request.
pub(crate) fn cursor_shape_due(
    last: &mut Option<(u32, wp_cursor_shape_device_v1::Shape)>,
    serial: u32,
    shape: wp_cursor_shape_device_v1::Shape,
) -> bool {
    let due = *last != Some((serial, shape));
    *last = Some((serial, shape));
    due
}
#[cfg(test)]
mod cursor_shape_tests {
    use super::{cursor_shape_due, wp_cursor_shape_device_v1::Shape};

    #[test]
    fn a_repeated_serial_and_shape_is_not_sent_again() {
        let mut last = None;
        assert!(cursor_shape_due(&mut last, 7, Shape::Default), "first send");
        assert!(!cursor_shape_due(&mut last, 7, Shape::Default), "not sent");
        assert!(cursor_shape_due(&mut last, 7, Shape::Pointer), "new shape");
        assert!(cursor_shape_due(&mut last, 8, Shape::Pointer), "new serial");
        last = None; // a leave or a new device
        assert!(
            cursor_shape_due(&mut last, 8, Shape::Pointer),
            "after clear"
        );
    }

    #[test]
    fn a_lip_shape_between_two_defaults_sends_all_three() {
        let mut last = None;
        assert!(cursor_shape_due(&mut last, 3, Shape::Default));
        assert!(cursor_shape_due(&mut last, 3, Shape::Pointer));
        assert!(
            cursor_shape_due(&mut last, 3, Shape::Default),
            "back to default"
        );
    }
}
#[cfg(test)]
mod palette_barrier_tests {
    use super::{
        PendingPalette, StagedWallpaperBuffer, aborted_palette_retry_outputs,
        accepted_palette_waits_for_confirmation, frame_interval_from_refresh_millihz,
        frame_is_unconfirmed, has_unconfirmed_palette_frame, stage_wanted, superseded_frames,
        wallpaper_frame_installs, wallpaper_palette_group_ready,
    };
    use std::sync::Arc;

    #[test]
    fn a_staged_palette_only_frame_builds_no_shm_buffer() {
        // B0478: the daemon's confirmation of the pixels a fade shows: a new revision and
        // palette at the output's size, which the provider calls palette-only.
        assert!(
            !stage_wanted(7, false, false, true, true),
            "palette-only: never attached"
        );
        assert!(
            stage_wanted(7, false, false, true, false),
            "a real change is staged"
        );
        assert!(
            !stage_wanted(7, false, true, true, false),
            "an unchanged palette is not"
        );
        assert!(
            !stage_wanted(7, true, false, true, false),
            "nor a frame during a transition"
        );
    }

    #[test]
    fn output_refresh_millihertz_maps_to_deadline_period() {
        assert_eq!(
            frame_interval_from_refresh_millihz(120_000),
            std::time::Duration::from_nanos(8_333_333)
        );
        assert_eq!(
            frame_interval_from_refresh_millihz(60_000),
            std::time::Duration::from_nanos(16_666_666)
        );
        assert_eq!(
            frame_interval_from_refresh_millihz(0),
            std::time::Duration::from_millis(16)
        );
        // An advertised 60 Hz mode is capped to the 120 Hz opportunity until presentation confirms it.
        let capped =
            |millihz| frame_interval_from_refresh_millihz(millihz).min(super::UNCONFIRMED_TICK_CAP);
        assert_eq!(capped(60_000), std::time::Duration::from_nanos(8_333_333));
        assert_eq!(capped(120_000), std::time::Duration::from_nanos(8_333_333));
        assert_eq!(capped(240_000), std::time::Duration::from_nanos(4_166_666));
    }

    #[test]
    fn staged_wallpaper_requires_exact_frame_token_revision_and_dimensions() {
        let token: Arc<dyn std::any::Any + Send + Sync> = Arc::new("boot-pair");
        let staged = StagedWallpaperBuffer {
            revision: 9,
            token: token.clone(),
            width: 2880,
            height: 1800,
            index: 1,
        };
        let other: Arc<dyn std::any::Any + Send + Sync> = Arc::new("boot-pair");
        assert!(staged.matches(9, &token, 2880, 1800));
        assert!(!staged.matches(9, &other, 2880, 1800));
        assert!(!staged.matches(10, &token, 2880, 1800));
        assert!(!staged.matches(9, &token, 1920, 1200));
    }

    #[test]
    fn palette_group_waits_for_both_output_and_companion_in_either_order() {
        for panel_first in [false, true] {
            let mut group = PendingPalette {
                palette: Default::default(),
                expected: ["output".to_owned()].into_iter().collect(),
                settled: Default::default(),
                accepted: true,
                panel_epoch: Some(7),
                panel_settled: false,
            };
            assert!(!group.ready());
            if panel_first {
                group.panel_settled = true;
            } else {
                group.settled.insert("output".to_owned());
            }
            assert!(!group.ready());
            group.panel_settled = true;
            group.settled.insert("output".to_owned());
            assert!(group.ready());
        }
    }

    #[test]
    fn panel_opened_or_replaced_during_palette_prepare_joins_current_group() {
        let mut group = PendingPalette {
            palette: Default::default(),
            expected: ["output".to_owned()].into_iter().collect(),
            settled: ["output".to_owned()].into_iter().collect(),
            accepted: true,
            panel_epoch: None,
            panel_settled: false,
        };
        assert!(group.ready());
        group.join_panel(7);
        assert!(!group.ready());
        group.join_panel(8);
        assert!(!group.settle_panel(7, true));
        assert!(!group.ready());
        assert!(group.settle_panel(8, true));
        assert!(group.ready());
    }

    #[test]
    fn palette_group_without_companion_only_waits_for_its_outputs() {
        let mut group = PendingPalette {
            palette: Default::default(),
            expected: ["output".to_owned()].into_iter().collect(),
            settled: Default::default(),
            accepted: true,
            panel_epoch: None,
            panel_settled: false,
        };
        assert!(!group.ready());
        group.settled.insert("output".to_owned());
        assert!(group.ready());
    }

    #[test]
    fn wallpaper_palette_waits_for_only_the_exact_staged_frame_confirmation() {
        let token: Arc<dyn std::any::Any + Send + Sync> = Arc::new("frame-a");
        let palette = std::collections::BTreeMap::from([("background".into(), [1, 2, 3, 255])]);
        let frame = super::WallpaperFrame {
            output: "DP-1".into(),
            revision: 9,
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            previous_rgba: None,
            palette: bead_render::Palette(Arc::new(palette.clone().into_iter().collect())),
            commit_token: token.clone(),
            maps: None,
        };
        let pending = crate::WallpaperFrameConfirmation {
            output: "DP-1".into(),
            revision: 9,
            commit_token: token.clone(),
            accepted: false,
        };
        assert!(has_unconfirmed_palette_frame(
            std::slice::from_ref(&frame),
            std::slice::from_ref(&pending),
            &palette,
        ));
        assert!(frame_is_unconfirmed(&frame, std::slice::from_ref(&pending)));
        assert!(accepted_palette_waits_for_confirmation(
            true,
            std::slice::from_ref(&frame),
            std::slice::from_ref(&pending),
            &palette,
        ));
        assert!(!accepted_palette_waits_for_confirmation(
            false,
            std::slice::from_ref(&frame),
            std::slice::from_ref(&pending),
            &palette,
        ));
        let stale_token: Arc<dyn std::any::Any + Send + Sync> = Arc::new("frame-a");
        let stale = crate::WallpaperFrameConfirmation {
            commit_token: stale_token,
            ..pending.clone()
        };
        assert!(!has_unconfirmed_palette_frame(
            std::slice::from_ref(&frame),
            std::slice::from_ref(&stale),
            &palette,
        ));
        assert!(!frame_is_unconfirmed(&frame, std::slice::from_ref(&stale)));
        assert!(!has_unconfirmed_palette_frame(
            std::slice::from_ref(&frame),
            std::slice::from_ref(&stale),
            &Default::default(),
        ));
        for workers_first in [false, true] {
            let mut group = PendingPalette {
                palette: palette.clone(),
                expected: ["DP-1".to_owned()].into_iter().collect(),
                settled: Default::default(),
                accepted: true,
                panel_epoch: Some(4),
                panel_settled: false,
            };
            let mut pending_frame = Some(pending.clone());
            if workers_first {
                group.settled.insert("DP-1".into());
                group.panel_settled = true;
                assert!(!wallpaper_palette_group_ready(
                    &group,
                    std::slice::from_ref(&frame),
                    std::slice::from_ref(pending_frame.as_ref().unwrap()),
                ));
                pending_frame = None;
                assert!(wallpaper_palette_group_ready(
                    &group,
                    std::slice::from_ref(&frame),
                    pending_frame.as_slice(),
                ));
            } else {
                group.panel_settled = true;
                pending_frame = None;
                assert!(!wallpaper_palette_group_ready(
                    &group,
                    std::slice::from_ref(&frame),
                    pending_frame.as_slice(),
                ));
                group.settled.insert("DP-1".into());
                assert!(wallpaper_palette_group_ready(
                    &group,
                    std::slice::from_ref(&frame),
                    pending_frame.as_slice(),
                ));
            }
        }
    }

    #[test]
    fn a_wallpaper_that_cannot_show_is_logged_once_per_output() {
        // B0551: a provider's failure reason was dropped; now one line per output and kind.
        let failed = |output| super::log_wallpaper_once("WALLPAPER_PREPARE_FAILED", output, "x");
        assert_eq!(
            [failed("B0551-1"), failed("B0551-1"), failed("B0551-2")],
            [true, false, true]
        );
    }
    #[test]
    fn an_8k_output_installs_its_wallpaper_frame() {
        // B0551: 7680x4320 RGBA (126.6 MiB) was over the 64 MiB frame cap, so an 8K output never
        // had a wallpaper. A frame over the 160 MiB cap still does not install (it is rejected).
        let frame = |width: u32, height: u32| super::WallpaperFrame {
            output: "DP-1".into(),
            revision: 1,
            width,
            height,
            rgba: vec![0; width as usize * height as usize * 4],
            previous_rgba: None,
            palette: bead_render::Palette(Arc::new(Default::default())),
            commit_token: Arc::new(()),
            maps: None,
        };
        assert!(wallpaper_frame_installs((7680, 4320), &frame(7680, 4320)));
        assert!(!wallpaper_frame_installs((8192, 8192), &frame(8192, 8192)));
    }

    #[test]
    fn a_fenced_frame_superseded_by_a_newer_one_for_its_output_never_installs() {
        // B0543: the parked login frame and a refresh's re-prepare of the same revision (another
        // token) met in the palette fence; both installed, the second as a fade.
        let frame = |output: &str, revision: u64| super::WallpaperFrame {
            output: output.into(),
            revision,
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            previous_rgba: None,
            palette: bead_render::Palette(Arc::new(Default::default())),
            commit_token: Arc::new(()),
            maps: None,
        };
        let parked = [frame("DP-1", 1), frame("DP-1", 1)];
        assert_eq!(superseded_frames(&parked, &[true, true]), [true, false]);
        // Another output, or a newer frame that does not install now (another palette,
        // unconfirmed, not current), leaves a ready frame alone.
        let mixed = [frame("DP-1", 1), frame("DP-2", 1), frame("DP-1", 2)];
        assert_eq!(
            superseded_frames(&mixed, &[true, true, false]),
            [false, false, false]
        );
        // A newer revision supersedes too; a frame that does not install is never superseded.
        assert_eq!(
            superseded_frames(&mixed, &[true, true, true]),
            [true, false, false]
        );
        assert_eq!(
            superseded_frames(&mixed, &[false, true, true]),
            [false, false, false]
        );
        // A newer frame install_wallpaper would drop (prepared while the output had another
        // size, or revision 0) is not ready: it supersedes nothing and the parked frame presents.
        let resized = [
            frame("DP-1", 1),
            super::WallpaperFrame {
                width: 2,
                height: 2,
                rgba: vec![0; 16],
                ..frame("DP-1", 1)
            },
            frame("DP-1", 0),
        ];
        let ready: Vec<bool> = resized
            .iter()
            .map(|queued| wallpaper_frame_installs((1, 1), queued))
            .collect();
        assert_eq!(ready, [true, false, false]);
        assert_eq!(superseded_frames(&resized, &ready), [false, false, false]);
    }

    #[test]
    fn aborted_group_retries_unique_matching_outputs_only_for_a_newer_request() {
        let palette = std::collections::BTreeMap::from([("background".into(), [1, 2, 3, 255])]);
        let other_palette =
            std::collections::BTreeMap::from([("background".into(), [7, 8, 9, 255])]);
        let make_frame = |output: &str, color: [u8; 4], revision: u64| super::WallpaperFrame {
            output: output.into(),
            revision,
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
            previous_rgba: None,
            palette: bead_render::Palette(Arc::new(std::collections::HashMap::from([(
                "background".into(),
                color,
            )]))),
            commit_token: Arc::new(revision),
            maps: None,
        };
        let frames = [
            make_frame("DP-1", [1, 2, 3, 255], 1),
            make_frame("DP-2", [1, 2, 3, 255], 2),
            make_frame("DP-2", [1, 2, 3, 255], 3),
            make_frame("DP-3", [4, 5, 6, 255], 4),
        ];
        assert_eq!(
            aborted_palette_retry_outputs("DP-1", true, &frames, &palette),
            vec!["DP-2".to_owned()]
        );
        assert!(aborted_palette_retry_outputs("DP-1", false, &frames, &palette).is_empty());
        assert!(aborted_palette_retry_outputs("DP-1", true, &frames, &other_palette).is_empty());
    }
}

#[cfg(test)]
mod reload_debounce_tests {
    use super::OutputSession;

    #[test]
    fn watch_reload_bursts_after_the_initial_load_deliver_once() {
        let mut session = OutputSession {
            id: "HEADLESS-1".into(),
            epoch: 1,
            source: None,
            scene: bead_render::Scene::empty(100., 36.),
            ui_serial: 0,
            initialized: false,
            animations: Default::default(),
            reload_pending: false,
            reload_due: false,
        };
        assert_eq!(
            session.defer_reload(),
            None,
            "the initial load is not delayed"
        );
        session.initialized = true;
        assert_eq!(
            session.defer_reload(),
            Some(true),
            "the first event arms the timer"
        );
        assert_eq!(session.defer_reload(), Some(false));
        assert_eq!(session.defer_reload(), Some(false));
        session.reload_fired();
        assert_eq!(
            session.defer_reload(),
            None,
            "the timer delivers one reload"
        );
        assert_eq!(
            session.defer_reload(),
            Some(true),
            "a later edit arms again"
        );
    }
}
