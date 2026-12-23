// SPDX-License-Identifier: MIT
//! Compositor-neutral layer surfaces with fractional scaling and reusable SHM.
mod accessibility;
mod background;
mod buffer_damage;
mod canvas;
mod capture;
pub use capture::{
    CaptureHub, Lease as CaptureLease, Preview as CapturePreview, Wake as CaptureWake,
    Window as CaptureWindow,
};
mod clipboard;
mod decorations;
mod edges;
mod hidden;
pub mod intent;
mod layer_motion;
mod layer_motion_protocol;
mod layer_promote;
mod layer_promote_protocol;
mod layer_role;
mod panel;
mod panel_state;
mod panels;
mod pointer_motion;
pub use edges::{
    EdgeArt, EdgeChrome, EdgeTip, ExternalEdgeCue, ExternalEdgeCueChannel, ExternalEdgeCueSender,
    ExternalEdgePhase, LipState,
};
mod pearls;
pub use panels::Panels;
pub use pearls::{
    Film, Guide, NativePearlComplete, NativePearlMotion, NativePearlOptions, NativePearlPlacement,
    NativePearlPrewarm, NativePearlPrewarmComplete, NativePearlTitle, NativePearlWatch,
    PearlOptions,
};
mod overlay;
mod policy;
mod protocols;
mod rendering;
mod wallpaper_fade;
pub use wallpaper_fade::{WallpaperFade, WallpaperFadeKind};
mod report;
mod runtime;
use layer_motion::LayerMotionController;
use layer_promote::LayerPromotionController;
mod scroll;
mod transactions;
mod window;
pub use overlay::Overlays;
/// A stepped node: id, clipped bounds and its `scroll_steps` spec.
pub type StepRegion = (String, Rect, bead_render::ScrollSteps);
use panel_state::PanelState;
pub use runtime::run_runtime;
use runtime::{App, cursor_shape_due};
pub(crate) use runtime::{output_event_is_current, output_scope_matches};
pub use window::{WindowFactory, WindowModel, WindowSpec};
mod warm;
pub mod worker;
use bead_core::profile::monotonic_ns;
use bead_render::{
    Damage, PixelFormat, Rect, RenderTarget, Renderer, RendererKind, Scene, ShmTarget,
};
use calloop::{
    EventLoop, LoopHandle, LoopSignal,
    signals::{Signal, Signals},
    timer::{TimeoutAction, Timer},
};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{
            KeyEvent, KeyboardHandler, Keymap, Keysym, Modifiers, RawModifiers, RepeatInfo,
        },
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
};
use std::{
    error::Error,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    globals::registry_queue_init,
    protocol::{
        wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_subcompositor, wl_subsurface,
        wl_surface,
    },
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{self, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    presentation_time::client::{
        wp_presentation::{self, WpPresentation},
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
#[derive(Debug)]
pub struct Remote {
    pub call: bead_services::ipc::Call,
    pub reply: std::sync::mpsc::SyncSender<bead_services::ipc::Reply>,
    pub context: CommandContext,
}
#[derive(Clone, Debug, Default)]
pub struct CommandContext {
    pub panel_open: bool,
    pub panel_configured: bool,
    pub panel_view: Option<String>,
    pub hidden: bool,
}
/// Output-sized pixels prepared by a product-owned passive wallpaper source.
pub struct WallpaperFrame {
    pub output: String,
    pub revision: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub previous_rgba: Option<Vec<u8>>,
    pub palette: bead_render::Palette,
    /// Opaque product token keeps protocol-specific palette data paired with this raster.
    pub commit_token: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    /// B0480: the maps a `WallpaperFadeKind::LineToLight` fade to this frame reads
    /// (`bead_render::fade_maps::build` on the provider's thread, for a pick); `None` fades plainly.
    pub maps: Option<std::sync::Arc<bead_render::fade_maps::FadeMaps>>,
}
impl std::fmt::Debug for WallpaperFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WallpaperFrame")
            .field("output", &self.output)
            .field("revision", &self.revision)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}
/// Where an app process learns the live presentation palette (role to RGBA).
pub trait PaletteFeed: Send + Sync {
    fn current(&self) -> Option<std::collections::BTreeMap<String, [u8; 4]>>;
    /// Call `changed` (from any thread) with each new palette.
    fn watch(
        &self,
        changed: Box<dyn Fn(std::collections::BTreeMap<String, [u8; 4]>) + Send + Sync>,
    );
}
pub trait WallpaperProvider: Send + Sync {
    fn watch(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<(), String>;
    fn prepare(&self, output: String, width: u32, height: u32) -> Result<WallpaperFrame, String>;
    /// `Some` preserves legacy return behavior without calling `staged`; `None`
    /// requires one staged callback and successful confirmation. `Err` aborts it.
    fn prepare_staged(
        &self,
        output: String,
        width: u32,
        height: u32,
        _staged: &mut dyn FnMut(WallpaperFrame),
    ) -> Result<Option<WallpaperFrame>, String> {
        Ok(Some(self.prepare(output, width, height)?))
    }
    fn prepare_transition(&self, _output: &str, _width: u32, _height: u32) -> Option<Vec<u8>> {
        None
    }
    /// Kind, duration and curve for the change to this output's next wallpaper;
    /// `None` uses `Options::wallpaper_fade`.
    fn fade(&self, _output: &str) -> Option<WallpaperFade> {
        None
    }
    /// This frame's pixels equal what `output` shows now, or the image a fade running on it is
    /// heading to, and only the palette changed (or nothing did; a light/dark switch re-staging
    /// the current frame). Asked with the frame's output and
    /// revision, like `discarded`. The host then keeps the shown wallpaper (no fade, no upload),
    /// eases the palette over `fade` (a cut when there is none or motion is reduced), and calls
    /// `uploaded` and `committed` for the revision as a cut of identical pixels would. Without
    /// `native-gl` it is a cut. The frame's `rgba` is not read.
    fn palette_only(&self, _output: &str, _revision: u64) -> bool {
        false
    }
    fn is_current(&self, frame: &WallpaperFrame) -> bool;
    /// The output buffer has been attached and populated, immediately before surface commit.
    fn uploaded(
        &self,
        _output: &str,
        _revision: u64,
        _token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
    ) {
    }
    fn committed(
        &self,
        output: &str,
        revision: u64,
        token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
    );
    /// The compositor reported presentation of this wallpaper revision.
    fn presented(&self, _output: &str, _revision: u64) {}
    fn discarded(&self, output: &str, revision: u64);
    fn output_removed(&self, output: &str);
}
/// Product-owned switches the shell loop honours live: whether the bar exists, which
/// named panels may open, and a decoration variant that rebuilds the static tiles.
pub trait ShellControl: Send + Sync {
    /// Register the callback to run (from any thread) after any answer changed.
    fn watch(&self, changed: Box<dyn Fn() + Send + Sync>);
    fn bar_enabled(&self) -> bool {
        true
    }
    fn panel_allowed(&self, _view: &str) -> bool {
        true
    }
    fn decoration_variant(&self) -> u64 {
        0
    }
    /// The committed presentation palette changed (frame art follows it); bump the variant when it matters.
    fn palette_changed(&self, _palette: &std::collections::BTreeMap<String, [u8; 4]>) {}
    /// Pearls (detached panels) at all.
    fn pearls_enabled(&self) -> bool {
        true
    }
    /// Whether this view may be detached into a pearl.
    fn pearl_allowed(&self, _view: &str) -> bool {
        true
    }
    /// Whether the pull-out gesture (Super + drag) is on.
    fn pearl_drag(&self) -> bool {
        true
    }
    /// Bar thickness along its edge, also its exclusive zone; `None` keeps the default.
    fn bar_thickness(&self) -> Option<u32> {
        None
    }
    /// Keep the wallpaper fade's GL resident while this is true (B0317): about two output-sized
    /// textures per output (one at rest), the transport and a canvas, so a change starts without
    /// setup. Everything is released when it turns false (after a running fade), when an output
    /// goes and on a GL failure. Re-read after every change callback; the host owns the guard.
    fn wallpaper_warm(&self) -> bool {
        false
    }
    /// Reserved screen edges and lips (B0047). Re-read after every change callback.
    fn edge_chrome(&self) -> EdgeChrome {
        EdgeChrome::default()
    }
    /// Keep these output-space input regions reachable through outside-click backdrops.
    fn edge_input_regions(&self, output: (i32, i32)) -> Vec<Rect> {
        self.edge_chrome().input_regions(output)
    }
    /// An externally hosted panel: None means the local panel registry owns it.
    fn external_panel_open(&self, _view: &str, _output: &str) -> Option<bool> {
        None
    }
    /// Request an external target through its product adapter (open or toggle).
    fn external_panel_request(&self, _view: &str, _output: &str, _toggle: bool) {}
    /// The lip participates in its external panel's hover region during grace.
    fn external_panel_hover(&self, _view: &str, _output: &str, _inside: bool) {}
    /// This process's docked tab for lip `lip` (its id) attached (`true`) or is gone (`false`, after
    /// its panel's close). A host whose lip another process draws at the edge forwards it there.
    fn lip_tab_docked(&self, _lip: &str, _output: &str, _docked: bool) {}
    /// Another process's tab for lip `lip` is docked on its panel, which may already be closing:
    /// the free lip stays at rest (no pill) until that tab is gone.
    fn external_tab_docked(&self, _lip: &str, _output: &str) -> bool {
        false
    }
    /// Whether hovering may open a lip's panel now; `open_panel` is the open panel's name.
    fn edge_hover_allowed(&self, _open_panel: Option<&str>) -> bool {
        true
    }
}
#[derive(Clone, Debug)]
pub enum UiEvent {
    /// A [`ShellControl`] answer changed.
    ControlChanged,
    /// A new live palette from the options' palette feed.
    LivePalette(std::collections::BTreeMap<String, [u8; 4]>),
    /// Event delivered to one output-owned UI session. The epoch rejects callbacks
    /// queued by a session after that output has been removed.
    Output(u64, String, Box<UiEvent>),
    /// The compositor may publish an output name after its initial announcement.
    OutputName(String),
    Panel(u64, Box<UiEvent>),
    /// Event for the on-demand window session (epoch rejects a closed window's late wakeups).
    Window(u64, Box<UiEvent>),
    /// Event for the overlay slot (epoch rejects a released overlay's late wakeups).
    Overlay(u64, Box<UiEvent>),
    /// Event delivered to one lazily-created canvas; stale epochs are ignored.
    Canvas(u64, Box<UiEvent>),
    PanelVisibility(bool),
    /// The panel was detached into a pearl (true) or docked back (false).
    PanelDetached(bool),
    /// Drag guidance for a guide view.
    PearlGuide(std::sync::Arc<Guide>),
    /// Restore opaque view-owned state after a remembered pearl is recreated.
    Restore(serde_json::Value),
    /// Geometry/move state from a compositor adapter for a native pearl.
    NativePearlMotion(NativePearlMotion),
    /// Completion of an adapter's initial native placement, scoped to its panel lifetime.
    NativePearlPlaced {
        id: u32,
        epoch: u64,
        rect: bead_core::pearl::Rect,
        success: bool,
    },
    /// Completion of the hidden fixed-anchor prewarm; generation rejects a late
    /// result after a size change during the drag.
    NativePearlPrewarmed {
        id: u32,
        epoch: u64,
        generation: u64,
        rect: bead_core::pearl::Rect,
        anchor: Option<bead_core::pearl::Rect>,
    },
    CompanionVisibility(bool),
    /// Shell-wide hide: `None` toggles. Wallpaper surfaces are never affected.
    ShellHidden(Option<bool>),
    PointerRegion(bool),
    /// Hover origin and anchor contact; views choose how to project this lifecycle input.
    PanelHover {
        opened: Option<bool>,
        anchor: bool,
    },
    PanelDismissed,
    PanelSelected(String),
    /// B0518: an app's group opened `view` (or switched to it), or closed it. The resident's
    /// popouts keep `PanelSelected` and `PanelDismissed`.
    PanelOpened {
        view: String,
    },
    PanelClosed {
        view: String,
    },
    /// B0521: an app's group moved to its window form (`window`) or back to the dock. A group that
    /// opens straight as a window, or a window that switches views (B0549), sends it before its
    /// `PanelOpened`; a closed group has no form. B0554: `switched` is true only for that switch,
    /// so a host tells a window that showed another view from one that was created.
    PanelForm {
        view: String,
        window: bool,
        switched: bool,
    },
    /// B0518: a host `CompanionModel`, `CompanionVisibility`, `CompanionAction` or
    /// `CompanionMotionAction` for the panel that serves `view`: its app's group, or the resident
    /// while it shows `view`. A visibility opens or closes that view; the rest of an app with no
    /// group is dropped.
    CompanionView {
        view: String,
        event: Box<UiEvent>,
    },
    /// Update the active view name without replacing the panel surface or worker.
    PanelNavigated(String),
    CompanionSelect {
        view: String,
        output: Option<String>,
        toggle: bool,
        center: Option<f32>,
        /// B0499b: the trigger (output-logical rect, corner radius) a `reveal_from = "trigger"` panel grows out
        /// of, for opens without a pressed bar region or lip; `None` derives it.
        origin: Option<(Rect, f32)>,
    },
    CompanionSelectAt {
        view: String,
        output: Option<String>,
        anchor: PanelAnchor,
    },
    /// Service-initiated ambient view (transient notices). A view of the overlay
    /// catalog ([`Options::overlays`]) shows in the overlay slot beside whatever the
    /// panel shows. Any other `open` shows `view` only while the panel slot is idle or
    /// holds another ambient view, so it never displaces a view the user opened;
    /// `!open` closes `view` only if it is the ambient view shown. The application
    /// defines view names.
    CompanionOffer {
        view: String,
        output: Option<String>,
        open: bool,
    },
    /// Create or release one output-sized desktop canvas from the configured view catalog.
    CanvasOffer {
        view: String,
        output: Option<String>,
        open: bool,
        values: std::collections::BTreeMap<String, bead_core::Value>,
    },
    /// Prepare a canvas scene and renderer, with optional empty-layer source geometry.
    CanvasPrepare {
        view: String,
        output: Option<String>,
        values: std::collections::BTreeMap<String, bead_core::Value>,
        initial_bounds: Option<bead_render::Rect>,
    },
    CanvasModel {
        view: String,
        output: Option<String>,
        values: std::collections::BTreeMap<String, bead_core::Value>,
    },
    /// Place a canvas whose scene is drawn relative to an anchor (a pointer-following
    /// drag visual) at this output-space anchor. The surface moves; nothing repaints.
    CanvasTranslate {
        view: String,
        output: Option<String>,
        x: f32,
        y: f32,
    },
    CompanionModel(std::collections::BTreeMap<String, bead_core::Value>),
    /// A child view projects durable edit state onto its output's primary view.
    HostModel(std::collections::BTreeMap<String, bead_core::Value>),
    /// Dispatch a view-authored action without synthesizing pointer/keyboard input.
    Action {
        name: String,
        argument: bead_core::Value,
    },
    CompanionAction {
        name: String,
        argument: bead_core::Value,
    },
    /// Latest-only authored action motion; ordered Action events remain barriers.
    MotionAction {
        name: String,
        argument: bead_core::Value,
    },
    /// Companion-host motion forwarded to the host's serialized action worker.
    CompanionMotionAction {
        name: String,
        argument: bead_core::Value,
    },
    ClipboardSet(String),
    ClipboardRead,
    ClipboardText(String),
    Remote(std::sync::Arc<Remote>),
    Fatal(String),
    Drag {
        x: f32,
        y: f32,
    },
    /// A retained range was painted locally; the source may update its value without layout.
    LocalDrag {
        x: f32,
        y: f32,
    },
    /// The primary pointer button was released.
    Release,
    Reload,
    /// Deliberately block the script executor for a bounded diagnostic interval.
    DebugScriptStall(u64),
    WallpaperFrame(WallpaperFrameEvent),
    WallpaperRefresh,
    WallpaperFailed(String),
    WallpaperTick(String),
    WallpaperPalette(std::collections::BTreeMap<String, [u8; 4]>),
    Worker(std::sync::Arc<worker::Packet>),
    /// Background image upload preparation completed; redraw accepted content.
    ResourcesPrepared(Result<(), String>),
    RetireResources(std::sync::Arc<worker::ResourceRetirement>),
    Desktop(std::sync::Arc<bead_services::Snapshot>),
    Model(std::collections::BTreeMap<String, bead_core::Value>),
    Backend(std::sync::Arc<bead_backends::Snapshot>),
    Relayout,
    Timer {
        token: u64,
    },
    Hover {
        x: f32,
        y: f32,
    },
    Command {
        command: String,
        shift: bool,
    },
    Accessibility {
        target: u64,
        action: String,
        value: Option<String>,
    },
    Ime {
        preedit: String,
        commit: Option<String>,
        before: u32,
        after: u32,
    },
    WatchError(String),
    SecondaryClick {
        x: f32,
        y: f32,
    },
    ContextMenu {
        x: f32,
        y: f32,
    },
    Click {
        x: f32,
        y: f32,
    },
    HorizontalScroll {
        x: f32,
        y: f32,
        delta: f64,
    },
    Scroll {
        x: f32,
        y: f32,
        delta: f64,
    },
    /// A scroll plane main was moving came to rest (B0419): the worker re-bakes it at rest.
    ScrollSettled {
        id: String,
    },
    Key {
        text: String,
        backspace: bool,
    },
}

#[derive(Clone)]
pub struct WallpaperFrameConfirmation {
    pub output: String,
    pub revision: u64,
    pub commit_token: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    pub accepted: bool,
}
impl std::fmt::Debug for WallpaperFrameConfirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "WallpaperFrameConfirmation({}, {}, {})",
            self.output, self.revision, self.accepted
        )
    }
}
#[derive(Clone, Debug)]
pub enum WallpaperFrameEvent {
    Ready(std::sync::Arc<WallpaperFrame>),
    Staged(std::sync::Arc<WallpaperFrame>),
    Confirmation(WallpaperFrameConfirmation),
}
/// Candidate state is committed only after render resources have been prepared.
#[cfg(any(feature = "native-gl", feature = "wgpu"))]
#[derive(Debug)]
struct GpuUnavailable(String);
#[cfg(any(feature = "native-gl", feature = "wgpu"))]
impl std::fmt::Display for GpuUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
#[cfg(any(feature = "native-gl", feature = "wgpu"))]
impl Error for GpuUnavailable {}
#[derive(Clone)]
pub struct InputRegion {
    /// Include transparent control hit areas in a content-sized surface's allocation.
    pub include_in_bounds: bool,
    /// Optional normalized even-odd polygon, shared with the rendered control.
    pub hit_polygon: Option<Vec<[f32; 2]>>,
    pub id: String,
    pub rect: Rect,
    pub clip: Option<Rect>,
    pub cursor: &'static str,
    /// Permit configured edge dwell while retaining the region's normal cursor.
    pub edge_hover: bool,
    pub dismiss: bool,
    /// Start bounded preparation when the pointer enters this host-selected region.
    pub prepare_panel: bool,
    /// Optional configured view; None retains the default preparation target.
    pub prepare_view: Option<String>,
    pub prepare_center: Option<f32>,
}
impl InputRegion {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.rect
            .hit_test(x, y, self.clip, self.hit_polygon.as_deref())
    }
}
/// A view-authored visual whose horizontal pose follows an absolute pointer.
/// Geometry is in layout coordinates; the input range is independent of its painted size.
#[derive(Clone)]
pub struct DragVisual {
    pub id: String,
    pub grab: Rect,
    pub travel: (f32, f32),
    pub pointer: (f32, f32),
    pub fill: Option<DragFill>,
    pub local_feedback: bool,
    /// Source-owned accepted release count, used for atomic visual handover.
    pub release_serial: u64,
}
#[derive(Clone, PartialEq)]
pub struct DragFill {
    pub id: String,
    pub rect: Rect,
    pub minimum: f32,
    pub radius: f32,
    pub gradient_min: f32,
    pub from: [u8; 4],
    pub to: [u8; 4],
}
pub trait SceneSource {
    /// Opt in to dormant reuse with a conservative upper bound for this source's
    /// retained heap, including captured host state, exported scene/mirror copies
    /// and uncharged actor/tree/font metadata. Unknown ownership must return None.
    /// The worker additionally charges its reserved stack and prepared allocations.
    /// This is an admission upper bound, not a measured resident-memory value.
    fn warm_retained_bytes(&self) -> Option<usize> {
        None
    }
    /// Whether this source has no unaccepted or queued transactions. The worker
    /// enforces this separately from the optional retained-byte declaration.
    fn dormant_ready(&self) -> bool {
        true
    }
    /// Refresh host inputs and validate accepted sources before any cached pixels
    /// become visible. Return the current scene even if no inputs changed. A
    /// failure discards the dormant session; the ordinary factory starts afresh.
    /// Empty Model refresh hints are skipped while dormant: this must poll the
    /// latest producer state even when no model payload was delivered.
    fn resume(&mut self) -> Result<Option<Scene>, Box<dyn Error>> {
        Err("source does not support dormant reuse".into())
    }

    fn drag_visuals(&self) -> Vec<DragVisual> {
        Vec::new()
    }
    /// Seed a lazy source before its first reload or presentation.
    fn initial_model(
        &mut self,
        _values: std::collections::BTreeMap<String, bead_core::Value>,
    ) -> Result<(), Box<dyn Error>> {
        Ok(())
    }
    fn panel_anchor(&mut self, _anchor: Option<PanelAnchor>) {}
    /// Optional local-state deadline. Workers wake a source without polling idle views.
    fn wakeup_at(&self) -> Option<std::time::Instant> {
        None
    }
    /// Set the display frame interval used by authored animations on this source.
    fn frame_interval(&mut self, _interval: Duration) {}
    /// A panel slide has completed: `true` once an open reached full progress, `false` once a close unmapped (once per slide).
    fn slide_finished(&mut self, _open: bool) {}
    /// Called on the worker after every stage it builds and when the prefetch drains: whether
    /// the current scene still has prefetched images that are neither baked nor failed.
    fn images_pending(&mut self, _pending: bool) {}

    /// Whether configured edge hover may start over this region.
    fn allows_edge_hover(&self, x: f32, y: f32) -> bool {
        self.pointer_cursor(x, y) == "default"
    }
    /// Successful staging without a scene schedules a later worker event.
    fn deferred_updates(&self) -> bool {
        false
    }
    /// Refill consumed GPU upload payloads outside the presentation thread.
    fn prepare_images(
        &mut self,
        _images: Vec<std::sync::Arc<bead_render::tree::ImagePayload>>,
    ) -> Result<(), Box<dyn Error>> {
        Err("asynchronous image preparation is unavailable".into())
    }
    fn prepare_cpu(
        &mut self,
        _request: std::sync::Arc<bead_render::tree::CpuPreparation>,
    ) -> Result<(), Box<dyn Error>> {
        Err("asynchronous CPU preparation is unavailable".into())
    }
    /// Release source-owned prepared frames after a matching frozen snapshot is accepted.
    fn release_prepared(&mut self, _scene: &Scene) {}
    /// The companion paints on GL now (B0336): later bakes use the source's own image policy
    /// again. A CPU snapshot adoption left them dense for the CPU presenter.
    fn restore_image_policy(&mut self) {}
    fn resources_retired(&self) -> bool {
        false
    }
    fn preparation_retry_pending(&self) -> bool {
        false
    }
    /// Stage a product-provided presentation palette through the normal scene transaction.
    fn wallpaper_palette(
        &mut self,
        palette: bead_render::Palette,
    ) -> Result<Option<Scene>, Box<dyn Error>> {
        self.stage(UiEvent::WallpaperPalette(
            palette
                .0
                .iter()
                .map(|(key, value)| (key.clone(), *value))
                .collect(),
        ))
    }
    fn wallpaper_palette_pending(&self) -> bool {
        false
    }
    /// B0416: a dormant source bakes a settled palette in the background although it is closed, so
    /// its next open finds the rasters warm. Its packets settle no palette fence. A source without
    /// this takes the palette when it resumes, as before.
    fn dormant_palette(
        &mut self,
        _palette: std::collections::BTreeMap<String, [u8; 4]>,
    ) -> Result<(), Box<dyn Error>> {
        Ok(())
    }
    /// Invocation coordinate along the panel's edge, in output logical pixels.
    fn panel_center(&mut self, _center: Option<f32>) {}
    /// B0534: the panel opens as a window (true) or docked, told before its first transaction of
    /// that open so its first layout is the right one. `PanelDetached` still follows a window's
    /// first configure, for a source that only listens there.
    fn panel_form(&mut self, _window: bool) {}
    /// B0534: transactions (answered, still in flight), for a source that works off-thread; a
    /// window draws again only once the one that carries its new size has been answered.
    fn transactions(&self) -> Option<(u64, usize)> {
        None
    }
    fn set_idle(&mut self, _idle: bool) {}
    /// B0577: a full collection of the source's Luau garbage, on the worker before it trims: after
    /// `set_idle(true)`, and once a shown source has had no job for 5 s with no deadline live.
    fn collect_garbage(&mut self) {}
    /// Content viewports; other wheel targets keep their original single gesture event.
    fn scroll_regions(&self) -> Vec<Rect> {
        Vec::new()
    }
    /// Nodes whose scroll action takes whole +1/-1 steps instead of smoothed pixels (B0329).
    fn scroll_step_regions(&self) -> Vec<StepRegion> {
        Vec::new()
    }
    /// B0419 U5a2: the scroll viewports; without them a worker-path burst sends no ScrollSettled.
    fn scroll_viewports(&self) -> Vec<bead_render::ScrollViewport> {
        Vec::new()
    }
    /// Whether outside pointer presses may dismiss this surface.
    fn outside_dismiss(&self) -> bool {
        true
    }
    /// False once this source can never produce another scene (its factory failed or its
    /// worker panicked); the host then tears its panel down instead of keeping it open.
    fn alive(&self) -> bool {
        true
    }
    /// Opaque state saved alongside a remembered pearl.
    fn saved_state(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    fn focused_dismiss(&self) -> bool {
        false
    }
    /// The focused input takes Escape (its `on_cancel`), so Escape does not close the panel (B0488).
    fn focused_cancel(&self) -> bool {
        false
    }
    fn dismiss_at(&self, x: f32, y: f32) -> bool {
        self.input_regions()
            .iter()
            .rev()
            .find(|r| r.contains(x, y))
            .is_some_and(|r| r.dismiss)
    }

    fn scales(&mut self, _: Vec<f32>) {}
    fn input_regions(&self) -> Vec<InputRegion> {
        Vec::new()
    }
    /// B0586: the input regions borrowed, from a source that holds them (a worker's mirror);
    /// `None` reads them with `input_regions`.
    fn input_regions_ref(&self) -> Option<&[InputRegion]> {
        None
    }

    fn services(&mut self, _wakeup: Box<dyn Fn(UiEvent) + Send + Sync>) {}
    fn accessibility_tree(&self) -> Option<accesskit::TreeUpdate> {
        None
    }
    fn pointer_cursor(&self, _x: f32, _y: f32) -> &str {
        "default"
    }
    fn surrounding_text(&self) -> Option<(String, i32, i32)> {
        None
    }
    /// The focused input is secret: the input method gets the password purpose and no context.
    fn sensitive_input(&self) -> bool {
        false
    }
    /// Opt into output-space origin stores for authored cross-surface drop targets.
    fn tracks_origin(&self) -> bool {
        false
    }
    fn viewport(&mut self, _width: u32, _height: u32) -> bool {
        false
    }
    fn watch(
        &mut self,
        wakeup: Box<dyn Fn(Result<(), String>) + Send>,
    ) -> Result<(), Box<dyn Error>>;
    fn stage(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>>;
    /// A held key's repeat (B0332). A worker drops it while an earlier repeat still waits in
    /// its queue, so a slow view never replays repeats after the key is released.
    fn stage_repeat(&mut self, event: UiEvent) -> Result<Option<Scene>, Box<dyn Error>> {
        self.stage(event)
    }
    fn validate(&self) -> Result<(), Box<dyn Error>>;
    fn state_summary(&self) -> String;
    /// Changes whenever `accessibility_tree`, `state_summary` or `saved_state` may return
    /// something else. While it holds, the worker reuses its last copies of them; None
    /// reads them for every worker packet. B0586: a hover that stages nothing must not change
    /// the input regions, scroll regions or steps, viewports or focused text without moving it,
    /// since the worker then shares its last mirror.
    fn state_revision(&self) -> Option<u64> {
        None
    }
    fn resource_counts(&self) -> String {
        String::new()
    }
    fn commit(&mut self) -> bool;
    /// Delivered once per generation after successful presentation, off-thread for worker sources.
    fn presented(&mut self, _revision: u64) {}
    fn error_scene(&mut self, error: String) -> Scene;
}
pub type CommandMap = std::sync::Arc<
    dyn Fn(bead_services::ipc::Call) -> Result<bead_services::ipc::Call, bead_services::ipc::Reply>
        + Send
        + Sync,
>;
pub type PanelFactory =
    std::sync::Arc<dyn Fn(bool) -> Result<Box<dyn SceneSource>, String> + Send + Sync>;
pub type PrimaryFactory =
    std::sync::Arc<dyn Fn(String) -> Result<Box<dyn SceneSource>, String> + Send + Sync>;
/// Small static, input-transparent vector tiles outside a bar's own rectangle.
/// The application supplies policy; Wayland only owns bounded SHM/subsurfaces.
pub struct Decoration {
    pub rect: Rect,
    pub svg: std::sync::Arc<[u8]>,
}
#[derive(Clone, Copy)]
pub struct DecorationPanel<'a> {
    pub scene: &'a Scene,
    pub origin: (i32, i32),
}
pub type DecorationFactory = std::sync::Arc<
    dyn for<'a> Fn((u32, u32), bool, Option<DecorationPanel<'a>>) -> Result<Vec<Decoration>, String>
        + Send
        + Sync,
>;
/// Application-owned surface origin in output logical coordinates. The framework
/// does not know a shell's frame, bar, shadow insets or attachment policy.
pub type PanelPositioner =
    std::sync::Arc<dyn Fn(&Scene, Option<f32>, (i32, i32)) -> (i32, i32) + Send + Sync>;
/// Optional output-sized snapshot used while a lazy panel builds its first live scene.
pub type PanelFallbackFactory =
    std::sync::Arc<dyn Fn((u32, u32)) -> Option<bead_render::Scene> + Send + Sync>;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelAnchor {
    pub rect: Rect,
    pub edge: bead_core::Edge,
}
#[derive(Clone)]
pub struct PanelSpec {
    /// Application-selected active decoration state; no view names in the framework.
    pub engages_decorations: bool,
    /// Place above application fullscreen surfaces (layer-shell overlay).
    pub overlay: bool,
    /// Keep this single resident view prepared until another view replaces it.
    pub retain_when_closed: bool,
    /// Passive notices never create a dismissal layer or request keyboard focus.
    pub passive: bool,
    /// Request keyboard focus and an outside-dismiss layer while the panel is open.
    pub keyboard_focus: bool,
    /// Keep outside dismissal but request keyboard interactivity only for a text input.
    pub text_focus_only: bool,
    pub initial_open: bool,
    pub factory: PanelFactory,
    pub fallback: Scene,
    pub fallback_factory: Option<PanelFallbackFactory>,
    pub renderer: RendererKind,
    pub position: Option<PanelPositioner>,
    /// B0518: the app this view belongs to. Every view of one app opens in that app's docked group,
    /// beside other apps' groups; `None` keeps the view in the one resident panel (a popout).
    pub app: Option<String>,
    /// B0521: the view's window form. With it, `bead.panel window <view>` moves the app's live
    /// group into an xdg toplevel and `dock` moves it back; `None`: the view only docks.
    pub window: Option<WindowForm>,
}
/// B0521: the xdg toplevel an app group lives in while it is a window. The compositor places and
/// sizes it; `min` and `max` are hints (a `0` axis of `max` is unbounded) and the view always lays
/// out at the configured size, also below `min`.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowForm {
    pub app_id: String,
    pub title: String,
    pub min: (u32, u32),
    pub max: Option<(u32, u32)>,
}
/// B0521: how the docked layer leaves on a detach, and how the dock returns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FormStyle {
    /// Any compositor: the layer runs its close motion while the compositor opens the window;
    /// docking back, the panel opens with its own motion.
    #[default]
    Slide,
    /// A compositor that floats the window at the docked rectangle: the layer stays on top,
    /// unchanged, until `settle` after the window's first presented frame, then goes at once;
    /// docking back, the layer maps at its open pose without a motion.
    Lift { settle: std::time::Duration },
}
/// Stacking policy for a named, input-empty or selectively interactive canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CanvasLayer {
    #[default]
    Desktop,
    /// Above windows, below overlay canvases (drop zones under a drag visual).
    Top,
    Overlay,
}
/// Non-exhaustive: start from `Options::default()` and assign fields.
/// ```compile_fail
/// let options = bead_wayland::Options { namespace: "app".into(), ..Default::default() };
/// ```
#[derive(Clone)]
#[non_exhaustive]
pub struct Options {
    /// Optional per-output primary UI source. When absent the legacy shared UI is used.
    pub primary_factory: Option<PrimaryFactory>,
    /// Lay out primary views in their configured surface instead of the full output.
    pub primary_surface_viewport: bool,
    pub decorations: Option<DecorationFactory>,
    /// Artwork for the lips [`ShellControl::edge_chrome`] describes.
    pub edge_art: Option<EdgeArt>,
    /// Tooltip scene for a hovered lip (B0340): shown 400 ms after hover, host-drawn; `None` shows none.
    pub edge_tip: Option<EdgeTip>,
    /// Standard compositor blur, only if advertised with the blur capability.
    pub background_blur: bool,
    pub namespace: String,
    pub panel_spec: Option<PanelSpec>,
    /// Optional named views sharing the existing one-resident-panel lifecycle.
    pub panels: Option<Panels>,
    /// Total dormant-source admission budget (disabled by default), including
    /// conservative worker-stack charges. Sources
    /// without a trustworthy retained-byte bound always use cold creation.
    pub warm_source_budget: usize,
    /// The panel output's scale in 120ths that a host knows before the first configure; it seeds
    /// the first bake and the configure still overrides it.
    pub panel_scale120: Option<u32>,
    /// B0404: a cold open of a panel with a `fallback_factory` waits up to this long (from the
    /// open) for the worker's first scene before showing the baked fallback. `None`: at once.
    pub panel_fallback_delay_ms: Option<u32>,
    /// B0053: views offered into the overlay slot (see [`UiEvent::CompanionOffer`]).
    pub overlays: Option<Overlays>,
    /// Optional output-sized canvas views, created on first offer per output and name.
    pub canvases: Option<Panels>,
    /// Unlisted canvases stay below windows; transient drag previews can use Overlay.
    pub canvas_layers: std::collections::BTreeMap<String, CanvasLayer>,
    pub command_map: Option<CommandMap>,
    pub report: Option<std::path::PathBuf>,
    pub command_socket: Option<std::path::PathBuf>,
    pub animate: bool,
    /// GPU crossfade of wallpaper changes (needs a hardware GL driver and the previous image,
    /// from the attached buffer or `prepare_transition`); `None` keeps today's cut.
    pub wallpaper_fade: Option<WallpaperFade>,
    pub debug_continuous: bool,
    pub debug_progress: bool,
    pub debug_luau_stall_ms: Option<u64>,
    pub damage: bool,
    pub force_argb: bool,
    pub seconds: Option<f64>,
    pub bar: bool,
    /// Optional static bar thickness and exclusive-zone policy for general hosts.
    pub bar_size: Option<u32>,
    pub bar_exclusive: bool,
    pub edge: bead_core::Edge,
    pub panel: bool,
    pub content_size: bool,
    pub renderer: RendererKind,
    pub output: Option<String>,
    pub auto_fallback: bool,
    pub lazy_gl: bool,
    pub debug_policy_cycle: bool,
    pub started: Instant,
    pub start_open: bool,
    pub memory_usage: bool,
    pub surface_count: usize,
    /// Distinct passive companion scene, sharing this process and GPU transport.
    pub companion: Option<(Scene, RendererKind)>,
    pub interactive: bool,
    pub keyboard_focus: bool,
    pub test_keyboard: bool,
    /// Click-through proof surfaces that reserve no desktop space.
    pub test_passive: bool,
    pub trace_state: bool,
    /// Optional product-owned wallpaper consumer; the framework owns passive surfaces.
    pub wallpaper: Option<std::sync::Arc<dyn WallpaperProvider>>,
    pub control: Option<std::sync::Arc<dyn ShellControl>>,
    /// Optional pre-dwell cue stream from a host-owned edge trigger source.
    pub external_edge_cues: Option<ExternalEdgeCueChannel>,
    /// B0090: leased per-window capture; the hub reports `supported()` once the compositor's
    /// image-copy-capture and foreign-toplevel globals are bound.
    pub capture: Option<std::sync::Arc<CaptureHub>>,
    /// Live presentation palette for a process without a wallpaper consumer (an app process):
    /// its window or panel wears the palette at start and follows every change.
    pub palette_feed: Option<std::sync::Arc<dyn PaletteFeed>>,
    /// On-demand xdg toplevel window (`bead.window open|close`).
    pub window: Option<WindowSpec>,
    /// Detachable panels; none: panels cannot detach.
    pub pearls: Option<PearlOptions>,
    /// B0521: the default style of a window-form detach and dock-back (IPC may name another).
    pub form_style: FormStyle,
    /// On-demand app process (ADR 0005): `Some(args)` opens the window (or the default
    /// panel) with those arguments at start, creates no primary surface, and ends the
    /// process when that window or panel closes.
    pub app: Option<Vec<serde_json::Value>>,
    /// Start a panel app directly in a pearl, through the normal detach/dock lifecycle.
    pub app_as_pearl: bool,
    /// B0512: a parked panel app prepares its default panel at start without opening it, keeps it
    /// built while closed (no release timers) and does not end when it closes, so every open is warm;
    /// SIGTERM, SIGINT or `bead.window close` (B0512b) end it.
    pub app_parked: bool,
    /// B0194: the output the user is working on (compositor focus). Keyboard and IPC opens
    /// without an explicit output use it; pointer opens use the output under the pointer.
    pub focused_output: Option<FocusedOutput>,
    /// B0194: the output a panel app was started for; its first open lands there.
    pub panel_output: Option<String>,
}
pub type FocusedOutput = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;
impl Default for Options {
    fn default() -> Self {
        Self {
            primary_factory: None,
            primary_surface_viewport: false,
            decorations: None,
            edge_art: None,
            edge_tip: None,
            background_blur: false,
            namespace: "bead-dev".into(),
            panel_spec: None,
            panels: None,
            warm_source_budget: 0,
            panel_scale120: None,
            panel_fallback_delay_ms: None,
            overlays: None,
            canvases: None,
            canvas_layers: Default::default(),
            command_map: None,
            command_socket: None,
            report: None,
            animate: false,
            wallpaper_fade: None,
            debug_continuous: false,
            debug_progress: false,
            debug_luau_stall_ms: None,
            damage: true,
            force_argb: false,
            seconds: None,
            bar: false,
            bar_size: None,
            bar_exclusive: true,
            edge: Default::default(),
            panel: false,
            content_size: false,
            renderer: RendererKind::Cpu,
            output: None,
            auto_fallback: false,
            lazy_gl: false,
            debug_policy_cycle: false,
            started: Instant::now(),
            start_open: false,
            memory_usage: false,
            surface_count: 1,
            companion: None,
            interactive: false,
            keyboard_focus: true,
            test_keyboard: false,
            test_passive: false,
            trace_state: false,
            wallpaper: None,
            control: None,
            external_edge_cues: None,
            capture: None,
            palette_feed: None,
            window: None,
            pearls: None,
            form_style: FormStyle::Slide,
            app: None,
            app_as_pearl: false,
            app_parked: false,
            focused_output: None,
            panel_output: None,
        }
    }
}
#[derive(Clone)]
struct FrameData {
    surface: wl_surface::WlSurface,
    epoch: u64,
    generation: u64,
    source_epoch: u64,
}
struct PresentationData {
    /// A companion frame committed after the open request's first fresh panel scene (B0346).
    content: bool,
    source_epoch: u64,
    visibility: u64,
    update: u64,
    surface: wl_surface::WlSurface,
    generation: u64,
}
struct Reusable {
    buffer: Buffer,
    pending: Vec<Damage>,
    painted: bool,
}
struct Surface {
    pointer_visual: Option<pointer_motion::Visual>,
    decorations: Option<decorations::Tiles>,
    background:Option<wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>,
    background_size:Option<(i32,i32)>,
    logical_size:(u32,u32),
    background_visible:bool,
    companion: bool,
    output: wl_output::WlOutput,
    output_name: String,
    layer: layer_role::LayerRole,
    layer_motion: Option<LayerMotionController>,
    layer_promotion: Option<LayerPromotionController>,
    layer_promoted: bool,
    promotion_serial: u32,
    promotion_state: layer_promote::PromotionState,
    promoted_body_origin: Option<(i32, i32)>,
    promoted_size: Option<(u32, u32)>,
    promoted_body_size: Option<(u32, u32)>,
    promotion_reset_motion: bool,
    layer_motion_active: bool,
    layer_motion_open: Option<bool>,
    layer_motion_plan: Option<bead_render::layer_motion::LayerMotionPlan>,
    layer_motion_ui_serial: u64,
    layer_motion_resting_offset: Option<(f32, f32)>,
    /// The companion layer has no attached buffer after its close animation completes.
    panel_unmapped: bool,
    /// Fresh xdg role used while detached. The layer role remains available for
    /// docking because Wayland surfaces cannot change roles.
    native: Option<smithay_client_toolkit::shell::xdg::window::Window>,
    prepared_native: Option<pearls::PreparedNative>,
    handoff: Option<pearls::Handoff>,
    pool: SlotPool,
    #[cfg(feature = "wgpu")]
    gpu: Option<bead_render::gpu::Surface>,
    #[cfg(feature = "native-gl")]
    gl: Option<bead_render::gl::Surface>,
    #[cfg(feature = "native-gl")]
    gl_prepared: bool,
    #[cfg(feature = "native-gl")]
    gl_prepare_pending: bool,
    buffers: Vec<Reusable>,
    width: u32,
    height: u32,
    native_configure_size: Option<(u32, u32)>,
    scale120: u32,
    configured: bool,
    ready: bool,
    callbacks: policy::Callbacks,
    input_visible: Option<bool>,
    input_rect: Option<[i32; 4]>,
    /// The rects last applied as a bar's `input = "children"` region (B0321).
    input_islands: Option<Vec<[i32; 4]>>,
    keyboard_visible: Option<KeyboardInteractivity>,
    redraw: bool,
    fractional: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    geometry: (i32, i32),
    offset: (f32, f32),
    /// The renderer-only slide applied to reveal content; UI hit boxes remain in layout coordinates.
    input_content_offset: (f32, f32),
    format: PixelFormat,
    previous: Option<Rect>,
    visual_damage: bead_render::damage::FrameDamage,
    /// B0422: a slide's pose prepared ahead of the callback that presents it.
    ahead: Option<rendering::Ahead>,
    allocations: usize,
    shm_trim_pending: bool,
    heap_trimmed_ui_serial: u64,
    heap_trim_generation: Option<(u64, u64)>,
    frames: usize,
    render_ms: Vec<f64>,
    frame_ms: Vec<f64>,
    acquire_ms: Vec<f64>,
    swap_ms: Vec<f64>,
    activate_ms: Vec<f64>,
    callbacks_ms: Vec<f64>,
    last_callback: Option<Instant>,
    /// B0408: seconds from the compositor's stamp on the last frame callback to its dispatch.
    callback_sent_ago: f64,
    presented_ms: Vec<f64>,
    last_presented: Option<u64>,
    refresh_ns: u32,
    presentation_kind: u32,
    discarded: usize,
    presented_generation: Option<u64>,
    recovered_generation: Option<(u64, u64)>,
    ui_serial: u64,
    last_submitted_ui_serial: u64,
    scale_relayout_pending: bool,
    resources_retry_pending: bool,
    /// B0545: draws in a row that left out an image a budget refused.
    refused_draws: u32,
}
impl Surface {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        self.native
            .as_ref()
            .map_or_else(|| self.layer.wl_surface(), |window| window.wl_surface())
    }
    fn commit(&self) {
        self.wl_surface().commit();
    }
    /// A buffer is attached: drawn at least once and not unmapped since.
    fn shows_buffer(&self) -> bool {
        self.frames > 0 && !self.panel_unmapped
    }
    /// Unmaps the layer role; it accepts buffers again only after a fresh configure.
    fn unmap_layer(&mut self) {
        if self.layer_promoted {
            if let Some(promotion) = &self.layer_promotion {
                self.promotion_serial = self.promotion_serial.wrapping_add(1).max(1);
                self.promotion_state.stage_cancel(self.promotion_serial);
                promotion.cancel(self.promotion_serial);
                self.layer.wl_surface().commit();
            }
            self.layer_promoted = false;
            self.promoted_body_origin = None;
            self.promoted_size = None;
            self.promoted_body_size = None;
            self.promotion_reset_motion = true;
            self.promotion_state.invalidate();
        }
        self.layer.unmap();
        if self.native.is_none() {
            self.configured = false;
            self.callbacks.invalidate();
        }
    }
    fn owns_surface(&self, surface: &wl_surface::WlSurface) -> bool {
        self.wl_surface() == surface
            || self.prepared_native.as_ref().is_some_and(|prepared| {
                prepared
                    .window
                    .as_ref()
                    .is_some_and(|window| window.wl_surface() == surface)
            })
    }
}
struct WallpaperSurface {
    palette: Option<bead_render::Palette>,
    output: wl_output::WlOutput,
    name: String,
    width: u32,
    height: u32,
    revision: u64,
    release_wait_ms: u32,
    release_timer_pending: bool,
    scale_factor: i32,
    #[cfg(feature = "native-gl")]
    fade: Option<wallpaper_fade::FadeRun>,
    /// Index of the buffer the compositor shows, while it is still retained.
    attached: Option<usize>,
    layer: LayerSurface,
    pool: SlotPool,
    buffers: Vec<Buffer>,
    /// B0403: the token of the upload thread's job that uses a slot of `pool` in place. Until
    /// its answer nothing writes or grows the pool (`wallpaper_slot`), the release poll keeps
    /// it, and whoever drops or replaces it flushes the thread first (`flush_shm_jobs`).
    pin: Option<u64>,
    staged: Option<StagedWallpaperBuffer>,
    viewport: Option<WpViewport>,
    viewport_destination: Option<(i32, i32)>,
    pixels: Option<Vec<u8>>,
    transition: Option<WallpaperTransition>,
}
impl WallpaperSurface {
    fn fade_running(&self) -> bool {
        #[cfg(feature = "native-gl")]
        return self.fade.is_some();
        #[cfg(not(feature = "native-gl"))]
        false
    }
}
struct StagedWallpaperBuffer {
    revision: u64,
    token: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    width: u32,
    height: u32,
    index: usize,
}
impl StagedWallpaperBuffer {
    fn matches(
        &self,
        revision: u64,
        token: &std::sync::Arc<dyn std::any::Any + Send + Sync>,
        width: u32,
        height: u32,
    ) -> bool {
        self.revision == revision
            && self.width == width
            && self.height == height
            && std::sync::Arc::ptr_eq(&self.token, token)
    }
}
struct WallpaperTransition {
    commit: Option<(u64, std::sync::Arc<dyn std::any::Any + Send + Sync>)>,
    palette: bead_render::Palette,
    pixels: Vec<u8>,
    // None retains an already-final snap while both SHM buffers are busy.
    target: Option<Vec<u8>>,
    remaining: u8,
    uploaded: bool,
}
impl Drop for Surface {
    fn drop(&mut self) {
        drop(self.prepared_native.take());
        // A pending cover can still own EGL resources for the original layer.
        drop(self.handoff.take());
        if let Some(effect) = self.background.take() {
            println!("BACKGROUND_EFFECT destroyed={}", effect.id().protocol_id());
            effect.destroy();
        }
        #[cfg(feature = "wgpu")]
        drop(self.gpu.take());
        #[cfg(feature = "native-gl")]
        drop(self.gl.take());
        if let Some(f) = &self.fractional {
            f.destroy();
        }
        if let Some(v) = &self.viewport {
            v.destroy();
        }
    }
}
pub fn run(options: Options, scene: Scene) -> Result<(), Box<dyn Error>> {
    let renderer = bead_render::renderer(options.renderer)?;
    run_with_renderer(options, scene, renderer)
}
/// Shell widgets supply Scene commands; they never call the rasterizer.
pub fn run_with_renderer(
    options: Options,
    scene: Scene,
    renderer: Box<dyn Renderer>,
) -> Result<(), Box<dyn Error>> {
    run_runtime(options, scene, renderer, None)
}
fn percentile(samples: &[f64], p: f64) -> f64 {
    if samples.is_empty() {
        return f64::NAN;
    }
    let mut v = samples.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * p).ceil() as usize]
}
fn buffer_dimensions(
    w: u32,
    h: u32,
    scale120: u32,
) -> Result<(i32, i32, i32, usize), Box<dyn Error>> {
    if w == 0 || h == 0 || scale120 == 0 {
        return Err("empty geometry or scale".into());
    }
    // Ceil ensures every edge pixel is covered; viewporter maps to logical size.
    let w = (u64::from(w) * u64::from(scale120)).div_ceil(120);
    let h = (u64::from(h) * u64::from(scale120)).div_ceil(120);
    let stride = w.checked_mul(4).ok_or("stride overflow")?;
    let size = stride.checked_mul(h).ok_or("size overflow")?;
    if size > 64 * 1024 * 1024 {
        return Err("surface buffer exceeds 64 MiB".into());
    }
    Ok((
        i32::try_from(w)?,
        i32::try_from(h)?,
        i32::try_from(stride)?,
        usize::try_from(size)?,
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_dimensions_cover_edges_without_integer_inflation() {
        assert_eq!(
            buffer_dimensions(1920, 1200, 180).unwrap(),
            (2880, 1800, 11520, 20736000)
        );
        assert_eq!(
            buffer_dimensions(641, 719, 180).unwrap(),
            (962, 1079, 3848, 4151992)
        );
    }
    #[test]
    fn rejects_unbounded_geometry() {
        for (w, h, s) in [
            (0, 32, 120),
            (512, 0, 120),
            (512, 32, 0),
            (u32::MAX, 32, 240),
            (3840, 2160, 960),
        ] {
            assert!(buffer_dimensions(w, h, s).is_err());
        }
    }
}
