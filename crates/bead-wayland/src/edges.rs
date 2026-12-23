// SPDX-License-Identifier: MIT
//! Edge-anchored chrome (B0047): reserved screen edges and hover/click lips.
//!
//! The product describes both through [`ShellControl::edge_chrome`]; this module owns the
//! surfaces. A reserved edge is a thin input-less layer surface whose exclusive zone keeps
//! windows off a frame side. A lip is a small strip on an edge that opens a named panel
//! after the pointer rests on it (or on click); the product supplies its artwork as a
//! static SVG per state. Nothing here knows which panels exist or what a frame looks like.
use super::*;
use crate::intent::{Dwell, Gate, Lip, Start, may_dwell};
use std::sync::Arc;
use std::sync::Mutex;
use wl_subsurface::WlSubsurface;

/// One pre-dwell update from a host-owned edge trigger source.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalEdgeCue {
    /// Compositor output identity.
    pub output: String,
    /// Screen edge on that output.
    pub edge: Edge,
    /// Output-local logical pointer coordinates.
    pub position: (f32, f32),
    /// Native dwell fill in the inclusive range 0..1.
    pub progress: f32,
    /// Current native cue lifecycle phase.
    pub phase: ExternalEdgePhase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalEdgePhase {
    /// Pointer entered the native trigger band; no local dwell starts.
    Approach,
    /// Native dwell progress or pointer position changed.
    Hover,
    /// Native dwell completed; Bead may request the matching panel once.
    Triggered,
    /// Pointer left the native cue band.
    Left,
}

/// Cloneable bridge between a host edge adapter and Bead's Wayland event loop.
#[derive(Clone)]
pub struct ExternalEdgeCueChannel(Arc<Mutex<Option<calloop::channel::Channel<ExternalEdgeCue>>>>);

/// Cloneable handle that sends cues into the channel passed in [`Options`].
#[derive(Clone)]
pub struct ExternalEdgeCueSender(calloop::channel::Sender<ExternalEdgeCue>);
impl ExternalEdgeCueChannel {
    /// Create the retained sender and the channel to pass into [`Options`].
    pub fn channel() -> (ExternalEdgeCueSender, Self) {
        let (sender, receiver) = calloop::channel::channel();
        (
            ExternalEdgeCueSender(sender),
            Self(Arc::new(Mutex::new(Some(receiver)))),
        )
    }
    /// Take the one receiver owned by this channel. This supports alternate event loops and
    /// integration tests; production runtime calls it once when it starts.
    pub fn take_receiver(&self) -> Option<calloop::channel::Channel<ExternalEdgeCue>> {
        self.0.lock().ok()?.take()
    }
}
impl ExternalEdgeCueSender {
    /// Send one pre-dwell or terminal edge cue into Bead's event loop.
    pub fn send(&self, cue: ExternalEdgeCue) -> Result<(), ExternalEdgeCue> {
        self.0.send(cue).map_err(|error| error.0)
    }
}

/// What the product wants at the screen edges. Compared by value: a change rebuilds only
/// the surfaces whose geometry differs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeChrome {
    /// Exclusive zones in pixels as `[top, right, bottom, left]`; 0 creates no surface.
    pub reserved: [u32; 4],
    pub lips: Vec<Lip>,
    /// Lips another process (a child app's parent shell) draws at the edge. Here they only attach as
    /// the docked tab on this process's own panel named `opens`: no free surface, no input strip, no dwell.
    pub tab_lips: Vec<Lip>,
    /// Hover rest time before a lip opens its panel.
    pub hover_delay_ms: u32,
    /// Open on click only (`clickEdgeMenus`).
    pub click_to_open: bool,
    /// The host receives hover cues from another source. Bead keeps lip artwork as an
    /// input-less surface; click-only mode still keeps the stock click target.
    pub external_source: bool,
    /// Per lip id: how deep (px, exposed side) the docked tab takes the pointer; absent = the lip's
    /// whole thickness. A host whose tab art fills only a band of a thicker lip sets it.
    pub docked_input_depth: std::collections::BTreeMap<String, f32>,
}
impl EdgeChrome {
    /// The docked tab's input band: the exposed side (facing the desktop) of the lip's rect,
    /// `docked_input_depth` deep, in the tab's own coordinates (B0556: the tab sits inside the body).
    fn docked_input_band(&self, lip: &Lip) -> Rect {
        let (length, thickness) = (lip.length.max(0.), lip.thickness.max(0.));
        let depth = self
            .docked_input_depth
            .get(&lip.id)
            .map_or(thickness, |d| d.clamp(0., thickness));
        match lip.edge {
            // The docked tab's exposed side is the one facing away from the screen edge.
            Edge::Top => Rect::new(0., thickness - depth, length, depth),
            Edge::Bottom => Rect::new(0., 0., length, depth),
            Edge::Left => Rect::new(thickness - depth, 0., depth, length),
            Edge::Right => Rect::new(0., 0., depth, length),
        }
    }
    /// The lip that docks as the tab of the local panel `name` on `edge`: ours or another process's.
    fn tab_lip_for(&self, name: &str, edge: Edge) -> Option<&Lip> {
        self.lips
            .iter()
            .chain(&self.tab_lips)
            .find(|lip| lip.opens == name && lip.edge == edge)
    }
    fn maps_lip_surfaces(&self) -> bool {
        !self.external_source || self.click_to_open
    }

    /// Output-space regions that backdrops must leave available for the lips.
    pub fn input_regions(&self, output: (i32, i32)) -> Vec<Rect> {
        if !self.maps_lip_surfaces() {
            return Vec::new();
        }
        self.lips
            .iter()
            .map(|lip| {
                let g = lip_geometry(lip, output);
                let x = if g.anchor.contains(Anchor::RIGHT) {
                    output.0 - g.size.0 as i32 - g.margin[1]
                } else {
                    g.margin[3]
                };
                let y = if g.anchor.contains(Anchor::BOTTOM) {
                    output.1 - g.size.1 as i32 - g.margin[2]
                } else {
                    g.margin[0]
                };
                Rect::new(x as f32, y as f32, g.size.0 as f32, g.size.1 as f32)
            })
            .collect()
    }

    /// Rendered lip geometry; native hover takeover retains artwork while making the
    /// surface input-less. Click-only mode keeps the stock click hit region.
    fn lip_surface_geometry(&self, lip: &Lip, output: (i32, i32)) -> Geometry {
        let mut geometry = lip_geometry(lip, output);
        if self.external_source && !self.click_to_open {
            geometry.input = false;
        }
        geometry
    }

    /// Find the configured lip under an output-local pointer position. Hosts using an
    /// external edge event stream use this to route an event to the matching lip.
    pub fn lip_at(&self, edge: Edge, output: (i32, i32), position: (f32, f32)) -> Option<&Lip> {
        self.lips.iter().find(|lip| {
            lip.edge == edge
                && lip.contains((output.0 as f32, output.1 as f32), position.0, position.1)
        })
    }
}
/// The artwork inputs for one lip. Construct with `..Default::default()` for the free rest state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LipState {
    /// Dwell fill, 0..1.
    pub progress: f32,
    /// Its panel is open on this output.
    pub active: bool,
    /// 0 = the free lip at the screen edge; 1 = docked on its panel's inner edge as the panel's tab;
    /// between = the panel's eased open progress in this very frame (B0279). The art may morph.
    pub attach: f32,
    /// The pointer is on the lip or its tab.
    pub hovered: bool,
}
/// Static SVG for a lip of the given logical size and state; `None` draws nothing. The
/// SVG's own size must be that logical size.
pub type EdgeArt = Arc<dyn Fn(&Lip, (f32, f32), LipState) -> Option<Arc<[u8]>> + Send + Sync>;

/// A tooltip to show: its lip, scene, output and the output's logical size.
type TipPlan = (Lip, Scene, wl_output::WlOutput, (i32, i32));
/// The host's tooltip scene for a hovered lip (B0340), or `None` for none. Its width and height are
/// the tip surface's logical size: the host draws everything, margins and shadow included; Bead only places it.
pub type EdgeTip = Arc<dyn Fn(&Lip) -> Option<Scene> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Reserved(usize),
    Lip(String),
}
#[derive(Clone, Debug, PartialEq)]
struct Geometry {
    anchor: Anchor,
    size: (u32, u32),
    margin: [i32; 4],
    exclusive: i32,
    input: bool,
}
pub(super) struct EdgeSurface {
    output: wl_output::WlOutput,
    output_name: String,
    kind: Kind,
    geometry: Geometry,
    pub(super) layer: LayerSurface,
    viewport: WpViewport,
    fractional: Option<WpFractionalScaleV1>,
    pool: SlotPool,
    buffer: Option<Buffer>,
    size: (u32, u32),
    scale120: u32,
    configured: bool,
    drawn: Option<(u32, (u32, u32), u32)>,
}
impl Drop for EdgeSurface {
    fn drop(&mut self) {
        if let Some(f) = &self.fractional {
            f.destroy();
        }
        self.viewport.destroy();
    }
}
/// The hover tooltip (B0340): an input-less overlay layer surface holding the host's scene, rendered
/// once and faded by scaling its premultiplied pixels.
pub(super) struct Tip {
    key: String,
    output: wl_output::WlOutput,
    layer: LayerSurface,
    viewport: WpViewport,
    pool: SlotPool,
    buffer: Option<Buffer>,
    pixels: Vec<u8>,
    size: (u32, u32),
    scale120: u32,
    configured: bool,
    fade: f32,
    target: f32,
}
impl Tip {
    fn present(&mut self) {
        if !self.configured {
            return;
        }
        let scale = self.scale120 as f32 / 120.;
        let (w, h) = (
            (self.size.0 as f32 * scale).ceil() as u32,
            (self.size.1 as f32 * scale).ceil() as u32,
        );
        let Ok((buffer, bytes)) =
            self.pool
                .create_buffer(w as i32, h as i32, (w * 4) as i32, wl_shm::Format::Argb8888)
        else {
            return;
        };
        let alpha = (self.fade.clamp(0., 1.) * 255.) as u16;
        for (out, px) in bytes.iter_mut().zip(&self.pixels) {
            *out = (u16::from(*px) * alpha / 255) as u8;
        }
        self.viewport
            .set_destination(self.size.0 as i32, self.size.1 as i32);
        let surface = self.layer.wl_surface();
        if buffer.attach_to(surface).is_ok() {
            surface.damage_buffer(0, 0, w as i32, h as i32);
            surface.commit();
            self.buffer = Some(buffer);
        }
    }
}
impl Drop for Tip {
    fn drop(&mut self) {
        self.viewport.destroy();
    }
}
/// The lip riding its open panel as that panel's tab (B0279): a subsurface of the panel surface.
/// Its position is applied with the parent's commit, so it moves in the same frame as the panel's
/// pose; its content (hover, attach morph) commits desynchronised, right after the panel frame it
/// belongs to (B0517: `Handover`).
pub(super) struct LipTab {
    key: String,
    lip: Lip,
    output: wl_output::WlOutput,
    /// The lip's rest rectangle on the output: the tab keeps its size and its place along the edge.
    rest: Rect,
    /// B0497: the tab on the output as the last panel frame posed it.
    pub(super) posed: Rect,
    surface: wl_surface::WlSurface,
    role: WlSubsurface,
    viewport: WpViewport,
    pool: SlotPool,
    buffer: Option<Buffer>,
    drawn: Option<(u32, u32)>,
    /// B0557: the subsurface position the last pose set, and the one the tab's last commit carried.
    at: (i32, i32),
    placed: Option<(i32, i32)>,
    attach: f32,
    active: bool,
    scale120: u32,
    /// The pointer is on the tab surface itself; the free strip's hover (which holds the panel) never glows it.
    hovered: bool,
}
impl Drop for LipTab {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.role.destroy();
        self.surface.destroy();
    }
}
/// B0517: a lip's hand-over to its panel's tab, apart from the Wayland objects. A draw's pose says
/// whether its frame carries the tab; only that frame's commit makes it so (a draw that returns
/// before committing changes nothing), and the lip follows in the same dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Handover {
    /// Since the open request: None before the panel's first committed frame, then whether one has
    /// moved past progress 0. The free pill is held until then; the 16 ms open kick runs only before.
    pub(super) moved: Option<bool>,
    /// The last pose carries the tab; the tab has a buffer.
    want: bool,
    /// B0529: whether this frame's pose (if any) left the lip's rest box visibly.
    posed: Option<bool>,
    pub(super) shown: bool,
}
impl Handover {
    /// The panel's open request.
    pub(super) fn request(&mut self) {
        self.moved = None;
    }
    /// A draw posed the tab; `visible`: it lies inside the visible body (`tab_in_body`). A lip
    /// another process draws (`tab_lips`, B0309) has no pill here to hold, so its tab shows from the
    /// first frame.
    fn pose(&mut self, visible: bool, foreign: bool) {
        self.posed = Some(visible);
        self.want = visible || foreign;
    }
    /// A panel frame committed at `progress` (None: not posed, a prepared first frame): the tab takes
    /// the pose. True when the lip redraws now: the tab came or went, or the body first moved (which
    /// releases the pill even when no tab ever shows).
    fn commit(&mut self, progress: Option<f32>) -> bool {
        let posed = self.posed.take();
        let moved = progress.is_some_and(|p| posed.unwrap_or(tab_shows(p)));
        let first = moved && self.moved != Some(true);
        self.moved = Some(moved || self.moved == Some(true));
        let flipped = self.want != self.shown;
        self.shown = self.want;
        flipped || first
    }
    /// No committed frame has moved since the open request.
    fn held(&self) -> bool {
        self.moved != Some(true)
    }
    /// No frame has committed since the open request.
    pub(super) fn fresh(&self) -> bool {
        self.moved.is_none()
    }
}
/// The host art of a bar-hosted lip (B0304): a subsurface of that output's bar surface at the lip's
/// box, input-less (the bar keeps the pointer), so it stacks above the bar and moves with it.
pub(super) struct BarArt {
    key: String,
    lip: Lip,
    output: wl_output::WlOutput,
    parent: wl_surface::WlSurface,
    /// The lip's box in bar-surface coordinates.
    rect: Rect,
    surface: wl_surface::WlSurface,
    role: WlSubsurface,
    viewport: WpViewport,
    pool: SlotPool,
    buffer: Option<Buffer>,
    drawn: Option<(u32, u32)>,
    scale120: u32,
}
impl Drop for BarArt {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.role.destroy();
        self.surface.destroy();
    }
}
/// The bar surface's top-left on the output, from the bar's edge and thickness.
fn bar_origin(edge: Edge, output: (i32, i32), thickness: f32) -> (f32, f32) {
    match edge {
        Edge::Top | Edge::Left => (0., 0.),
        Edge::Bottom => (0., output.1 as f32 - thickness),
        Edge::Right => (output.0 as f32 - thickness, 0.),
    }
}
/// Where the tab sits in panel-surface coordinates (B0556): inside the posed body, flush with its
/// inner edge (the edge facing the desktop), at the lip's rest place along the edge (`rest` on the
/// output, `origin` = the surface's output position). A reveal's cut body and a slide's moved body
/// are already the posed body, so the tab rides them with no easing of its own.
fn tab_rect(edge: Edge, body: Rect, rest: Rect, origin: (i32, i32)) -> Rect {
    let (ox, oy) = (origin.0 as f32, origin.1 as f32);
    match edge {
        Edge::Right => Rect::new(body.x, rest.y - oy, rest.w, rest.h),
        Edge::Left => Rect::new(body.x + body.w - rest.w, rest.y - oy, rest.w, rest.h),
        Edge::Top => Rect::new(rest.x - ox, body.y + body.h - rest.h, rest.w, rest.h),
        Edge::Bottom => Rect::new(rest.x - ox, body.y, rest.w, rest.h),
    }
}
/// A layer surface's output position from its anchor, margins and size (unanchored axes centre).
pub(super) fn surface_origin(
    anchor: Anchor,
    margin: [i32; 4],
    size: (u32, u32),
    output: (i32, i32),
) -> (i32, i32) {
    let axis = |near: bool, far: bool, near_margin: i32, far_margin: i32, size: i32, span: i32| {
        if near {
            near_margin
        } else if far {
            span - size - far_margin
        } else {
            (span - size) / 2
        }
    };
    (
        axis(
            anchor.contains(Anchor::LEFT),
            anchor.contains(Anchor::RIGHT),
            margin[3],
            margin[1],
            size.0 as i32,
            output.0,
        ),
        axis(
            anchor.contains(Anchor::TOP),
            anchor.contains(Anchor::BOTTOM),
            margin[0],
            margin[2],
            size.1 as i32,
            output.1,
        ),
    )
}
/// Rasterise lip art (or clear) into a surface and commit it. Returns the attached buffer.
fn present_art(
    surface: &wl_surface::WlSurface,
    viewport: &WpViewport,
    pool: &mut SlotPool,
    svg: Option<&[u8]>,
    size: (u32, u32),
    scale120: u32,
    trace: impl FnOnce() -> (String, &'static str, Rect, Option<(f32, bool)>),
) -> Option<Buffer> {
    let scale = scale120 as f32 / 120.;
    // A clear keeps the surface's buffer size: a 1x1 shrink after an art commit the compositor has
    // not rendered yet leaves its accumulated damage outside the new buffer.
    let (w, h) = (
        (size.0 as f32 * scale).ceil() as u32,
        (size.1 as f32 * scale).ceil() as u32,
    );
    let (buffer, bytes) =
        match pool.create_buffer(w as i32, h as i32, (w * 4) as i32, wl_shm::Format::Argb8888) {
            Ok(created) => created,
            Err(error) => {
                eprintln!("EDGE_SURFACE_ERROR {error}");
                return None;
            }
        };
    match svg {
        Some(svg) => {
            if let Err(error) = bead_render::svg_into(
                svg,
                ShmTarget {
                    bytes,
                    width: w,
                    height: h,
                    scale,
                    format: PixelFormat::Bgra,
                },
            ) {
                eprintln!("EDGE_ART_ERROR {error}");
                return None;
            }
        }
        None => bytes.fill(0),
    }
    viewport.set_destination(size.0 as i32, size.1 as i32);
    buffer.attach_to(surface).ok()?;
    surface.damage_buffer(0, 0, w as i32, h as i32);
    surface.commit();
    if bead_core::profile::panel_frames() {
        let ((n, k, r, p), px) = (trace(), (w as i32, h as i32)); // B0497: built only while tracing
        super::overlay::panel_geom(true, (&n, k), (r, px), None, p, None, (0, false));
    }
    Some(buffer)
}
/// The free lip rests (no pill) while its panel is open, while its own tab is attached (until the
/// panel's close ends), or while another process's tab for it is still docked, even though that
/// panel already reported closed at the start of its close (B0309): the pill is never in two places.
fn lip_docked(active: bool, attached: bool, docked_elsewhere: bool) -> bool {
    active || attached || docked_elsewhere
}
/// B0517: a panel frame carries the tab only past progress 0: the tab appears with the body's first
/// move and goes with its last.
fn tab_shows(progress: f32) -> bool {
    progress > 0.
}
/// B0556 (replaces B0529's `tab_left_rest`): a posed tab (surface coordinates) lies wholly inside
/// the visible body (along the edge too: the body must span the lip): the body's depth on screen (cut by a reveal, or moved past the screen edge by a
/// slide; the lip's rest box ends at the screen edge) has reached the tab's own thickness. Before
/// that the tab would show over the desktop or ahead of the body, so the pill stays; at that pose
/// the tab is exactly the pill's box, and on close the pill comes back as the depth drops below it.
fn tab_in_body(edge: Edge, tab: Rect, body: Rect, rest: Rect, origin: (i32, i32)) -> bool {
    let (ox, oy) = (origin.0 as f32, origin.1 as f32);
    const EPS: f32 = 1e-3;
    let depth = match edge {
        Edge::Right => tab.x + tab.w <= (body.x + body.w).min(rest.x + rest.w - ox) + EPS,
        Edge::Left => tab.x >= body.x.max(rest.x - ox) - EPS,
        Edge::Top => tab.y >= body.y.max(rest.y - oy) - EPS,
        Edge::Bottom => tab.y + tab.h <= (body.y + body.h).min(rest.y + rest.h - oy) + EPS,
    };
    // Along the edge the tab keeps the lip's place: a body that does not span it leaves the tab on the desktop.
    let across = match edge {
        Edge::Left | Edge::Right => tab.y >= body.y - EPS && tab.y + tab.h <= body.y + body.h + EPS,
        Edge::Top | Edge::Bottom => tab.x >= body.x - EPS && tab.x + tab.w <= body.x + body.w + EPS,
    };
    depth && across
}
/// B0557: a shown tab whose art is unchanged still commits when it moved. niri applies a desync
/// subsurface's position only on that surface's own commit, not its parent's, so a tab whose art
/// stays the same while it rides the body (any attach above 0 is one pill) kept its first pose.
fn tab_moved(placed: Option<(i32, i32)>, at: (i32, i32)) -> bool {
    placed != Some(at)
}
/// B0517: the free lip counts as active (no pill) once its panel is open and no longer holds it.
fn free_active(open: bool, held: bool) -> bool {
    open && !held
}
/// The free lip's art. While its panel is open (it rides it as the tab, or another process draws
/// the tab), its rest box is drawn as an active lip
/// at rest (`attach` 0, never hovered or charging): the host's frame material, no pill, so a hole
/// the open panel leaves for the lip stays filled and only the tab glows.
fn free_lip_art(
    docked: bool,
    art: Option<&EdgeArt>,
    lip: &Lip,
    size: (u32, u32),
    state: LipState,
) -> Option<Arc<[u8]>> {
    let state = if docked {
        LipState {
            progress: 0.,
            active: true,
            attach: 0.,
            hovered: false,
        }
    } else {
        state
    };
    art?(lip, (size.0 as f32, size.1 as f32), state)
}
/// Skip identical frames: the art is a pure function of the state.
fn art_stamp(svg: Option<&Arc<[u8]>>) -> u32 {
    use std::hash::{Hash, Hasher};
    svg.map_or(0, |s| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        h.finish() as u32
    })
}
#[derive(Default)]
pub(super) struct EdgeState {
    chrome: EdgeChrome,
    dwell: Dwell,
    gate: Gate,
    /// `output/lip id` of the lip under the pointer.
    hovered: Option<String>,
    /// The lip whose dwell is running.
    dwelling: Option<String>,
    dwell_epoch: u64,
    /// The bar-hosted dwell cue's opacity (0..1) and its fade timer.
    cue_fade: f32,
    cue_epoch: u64,
    external: ExternalCueTracker,
    /// A fired external open is in flight for this lip: it keeps the dwell-complete look
    /// until the panel reports open, so the lip never drops to the rest bar in between.
    /// Per lip, not per panel: it is set before any panel exists and only lip drawing reads it.
    opening: Option<String>,
    /// Per-fire id, so a stale expiry timer cannot clear a newer fire.
    opening_epoch: u64,
    /// The parent shell's lip hover for this process's panel (hover-open/enter/leave requests).
    /// Per lip, not per panel: it mirrors the parent's lip and no panel close resets it.
    pub(super) parent_anchor: bool,
    /// The hovered lip whose externally owned panel was last seen open.
    external_open: Option<String>,
    /// Host art of the bar-hosted lips, one per output.
    bar_arts: Vec<BarArt>,
    /// The cursor last sent for a lip surface: pointer (a button) or the default arrow.
    strip_button: bool,
    /// The visible (or fading) hover tooltip, and the epoch that guards its pending show timer and fade.
    tip: Option<Tip>,
    tip_epoch: u64,
    tip_fade_epoch: u64,
    /// The last `LIP_TAB` outcome printed, so the line appears only when it changes.
    tab_outcome: String,
}
impl PanelState {
    /// The lip's tab is docked on this panel and showing (B0517: not on a progress-0 frame).
    fn attached(&self, key: &str) -> bool {
        self.handover.shown && self.tab.as_ref().is_some_and(|tab| tab.key == key)
    }
}
impl EdgeState {
    /// The panel's anchor: the parent's lip hover or the docked tab's own. Two inputs, because the
    /// parent's leave (over IPC) can arrive after the tab's enter as the tab rides over its lip.
    pub(super) fn anchor(&self, panel: &PanelState) -> bool {
        self.parent_anchor || panel.tab.as_ref().is_some_and(|tab| tab.hovered)
    }
    fn tab_outcome(&mut self, outcome: String) {
        if self.tab_outcome != outcome {
            bead_core::vprintln!("LIP_TAB {outcome}");
            self.tab_outcome = outcome;
        }
    }
    /// The lip's live dwell/external progress (a pending open holds the completed dwell).
    fn progress(&self, key: &str) -> f32 {
        let raw = if let Some((external_key, progress)) = &self.external.progress
            && external_key == key
        {
            *progress
        } else if self.dwelling.as_deref() == Some(key) {
            self.dwell.progress()
        } else {
            0.
        };
        drawn_progress(self.opening.as_deref(), key, raw)
    }
    /// Start a tip show timer: it fires only while this epoch is current.
    fn tip_arm(&mut self) -> u64 {
        self.tip_epoch = self.tip_epoch.wrapping_add(1);
        self.tip_epoch
    }
    fn tip_cancel(&mut self) {
        self.tip_epoch = self.tip_epoch.wrapping_add(1);
    }
    fn tip_current(&self, epoch: u64) -> bool {
        self.tip_epoch == epoch
    }
    /// Pose the tab for this panel frame, before the parent commits: `body` is the panel body as
    /// drawn (surface coordinates), `origin` the panel surface's output position. Its buffer
    /// follows in `lip_tab_handover`, once the frame committed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pose_tab(
        &self,
        slot: &mut Option<LipTab>,
        handover: &mut Handover,
        body: Rect,
        progress: f32,
        origin: (i32, i32),
        active: bool,
        scale120: u32,
    ) {
        let Some(tab) = slot.as_mut() else {
            return;
        };
        let rect = tab_rect(tab.lip.edge, body, tab.rest, origin);
        tab.at = (rect.x.round() as i32, rect.y.round() as i32);
        tab.role.set_position(tab.at.0, tab.at.1);
        tab.posed = rect.translated(origin.0 as f32, origin.1 as f32);
        tab.attach = progress.clamp(0., 1.);
        tab.active = active;
        tab.scale120 = scale120;
        handover.pose(
            tab_shows(progress) && tab_in_body(tab.lip.edge, rect, body, tab.rest, origin),
            self.chrome.tab_lips.contains(&tab.lip),
        );
    }
    fn draw_tab(&self, slot: &mut Option<LipTab>, art: Option<&EdgeArt>) {
        let Some(tab) = slot.as_ref() else {
            return;
        };
        let state = LipState {
            progress: self.progress(&tab.key),
            active: tab.active,
            // Never 0: `active` at `attach` 0 means the docked rest box (no pill), and the tab's
            // held first pose must still draw the pill.
            attach: tab.attach.max(0.001),
            hovered: tab.hovered,
        };
        let size = (
            tab.rest.w.round().max(1.) as u32,
            tab.rest.h.round().max(1.) as u32,
        );
        let svg = art.and_then(|art| art(&tab.lip, (size.0 as f32, size.1 as f32), state));
        let stamp = (art_stamp(svg.as_ref()), tab.scale120);
        let tab = slot.as_mut().unwrap();
        if tab.drawn == Some(stamp) {
            if tab_moved(tab.placed, tab.at) {
                tab.surface.commit();
                tab.placed = Some(tab.at);
            }
            return;
        }
        let pose = Some((tab.attach, tab.active));
        tab.buffer = present_art(
            &tab.surface,
            &tab.viewport,
            &mut tab.pool,
            svg.as_deref(),
            size,
            tab.scale120,
            || (tab.key.clone(), "tab", tab.posed, pose),
        );
        tab.drawn = Some(stamp);
        tab.placed = Some(tab.at);
    }
}
/// Progress a lip is drawn with: a pending open holds the completed dwell.
fn drawn_progress(opening: Option<&str>, key: &str, raw: f32) -> f32 {
    if opening == Some(key) { 1. } else { raw }
}
/// How long a fired open may stay pending: a host that never reports active (child down or
/// slow) must not leave the lip swollen. Not cleared on pointer leave: it often moves to the panel.
const OPENING_EXPIRY: Duration = Duration::from_secs(1);
/// The expiry timer fired for the pending open: false = stale, ignore; true = clear the mark and
/// redraw, so the lip falls back to rest, or shows the active state an external host reported
/// (nothing redraws on that report, so the held look would stay).
fn opening_expired(epoch: u64, fired: u64, pending: bool) -> bool {
    pending && epoch == fired
}
fn cancel_for_external_source(edge: &mut EdgeState) -> Option<String> {
    edge.dwelling = None;
    edge.dwell.cancel();
    edge.dwell_epoch = edge.dwell_epoch.wrapping_add(1);
    edge.cue_epoch = edge.cue_epoch.wrapping_add(1);
    edge.cue_fade = 0.;
    edge.external = ExternalCueTracker::default();
    edge.hovered.take()
}
/// Cursor and press meaning on a lip surface. The tab is always a button; the free strip is one
/// only while its panel is closed (open: default arrow, and a press neither closes nor reopens).
fn lip_button(on_tab: bool, active: bool) -> bool {
    on_tab || !active
}
fn lip_shape(button: bool) -> wp_cursor_shape_device_v1::Shape {
    if button {
        wp_cursor_shape_device_v1::Shape::Pointer
    } else {
        wp_cursor_shape_device_v1::Shape::Default
    }
}
/// The tab glows only while the pointer is on the tab surface itself.
/// The lip to gate shut: its externally owned panel was seen open and is closed now while the lip
/// is still hovered (`now` = the hovered lip and whether its panel is open).
fn external_closed(was_open: Option<&str>, now: Option<(&str, bool)>) -> Option<String> {
    match now {
        Some((k, false)) if was_open == Some(k) => Some(k.to_owned()),
        _ => None,
    }
}
fn tab_hovered(current: bool, kind: &PointerEventKind) -> bool {
    match kind {
        PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => true,
        PointerEventKind::Leave { .. } => false,
        _ => current,
    }
}
/// The bar-hosted cue shows while the dwell fills or an open is pending, never while the lip is
/// the panel's tab: the cue and the tab would be two pills (a pending open holds progress at 1).
fn cue_target(progress: f32, attached: bool) -> f32 {
    f32::from(progress > 0. && !attached)
}
fn complete_edge_cue(edge: &mut EdgeState) {
    edge.cue_fade = 0.;
    edge.cue_epoch = edge.cue_epoch.wrapping_add(1);
}
fn release_external_hover(control: &dyn ShellControl, previous: Option<(String, Lip)>) {
    if let Some((output, lip)) = previous {
        control.external_panel_hover(&lip.opens, &output, false);
    }
}
fn key(output: &str, lip: &str) -> String {
    format!("{output}/{lip}")
}
const SIDES: [Edge; 4] = [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left];
/// Delay between pointer leave and closing a hover-opened panel: the panel profile's leave delay,
/// for bar-hosted and docked panels alike.
fn exit_grace() -> Duration {
    Duration::from_millis(bead_core::animation::PANEL.leave_ms)
}
/// A press or key on the hover-opened panel pins it: it then closes only on Escape, a lip
/// click or a click outside.
fn pin(panel: &mut PanelState) {
    panel.hover_opened = None;
    panel.exit = Default::default();
}
const FRAME: Duration = Duration::from_millis(16);
/// The hover tooltip appears after this long on a lip and fades over `TIP_FADE_S` (B0340).
const TIP_DELAY: Duration = Duration::from_millis(400);
const TIP_FADE_S: f32 = 0.12;

/// Why a tooltip may not show now (None = it may): the hover moved, a button is held, the lip's panel
/// is open, docked or opening (or another panel of the process is), or the host offers no scene.
fn tip_block(hovered: bool, pressed: bool, open: bool, has_scene: bool) -> Option<&'static str> {
    if !hovered {
        Some("leave")
    } else if pressed {
        Some("press")
    } else if open {
        Some("open")
    } else if !has_scene {
        Some("chrome")
    } else {
        None
    }
}
/// One fade step toward `target` (linear, `step` = elapsed / fade time); reduced motion jumps.
fn tip_fade(fade: f32, target: f32, step: f32, reduced: bool) -> f32 {
    if reduced || target > fade && fade + step >= target || target < fade && fade - step <= target {
        target
    } else if target > fade {
        fade + step
    } else {
        fade - step
    }
}
/// The tip surface's anchor and margin: on the lip's screen edge at margin 0, centred on the lip along
/// it, kept inside the output.
fn tip_placement(lip: &Lip, output: (i32, i32), size: (u32, u32)) -> (Anchor, [i32; 4]) {
    let g = lip_geometry(lip, output);
    let (w, h) = (size.0 as i32, size.1 as i32);
    match lip.edge {
        Edge::Left | Edge::Right => {
            let y = (g.margin[0] + g.size.1 as i32 / 2 - h / 2).clamp(0, (output.1 - h).max(0));
            (g.anchor, [y, 0, 0, 0])
        }
        Edge::Top | Edge::Bottom => {
            let x = (g.margin[3] + g.size.0 as i32 / 2 - w / 2).clamp(0, (output.0 - w).max(0));
            (g.anchor, [0, 0, 0, x])
        }
    }
}
/// The host's scene for a lip, if the tooltip may show: the callback runs only when nothing else blocks it.
fn tip_resolve(
    tip: &EdgeTip,
    lip: &Lip,
    hovered: bool,
    pressed: bool,
    open: bool,
) -> Result<Scene, &'static str> {
    if let Some(reason) = tip_block(hovered, pressed, open, true) {
        return Err(reason);
    }
    tip(lip).ok_or("chrome")
}
/// Render a tip scene once at the output scale into premultiplied BGRA, with the CPU scene renderer.
fn render_tip(scene: &Scene, size: (u32, u32), scale120: u32) -> Option<Vec<u8>> {
    let scale = scale120 as f32 / 120.;
    let (w, h) = (
        (size.0 as f32 * scale).ceil() as u32,
        (size.1 as f32 * scale).ceil() as u32,
    );
    let mut bytes = vec![0; (w * h * 4) as usize];
    let mut renderer = bead_render::renderer(RendererKind::Cpu).ok()?;
    let target = ShmTarget {
        bytes: &mut bytes,
        width: w,
        height: h,
        scale,
        format: PixelFormat::Bgra,
    };
    let done = renderer
        .prepare(scene, scale)
        .and_then(|()| renderer.render(scene, target, Damage::full(w, h)));
    if let Err(error) = done {
        eprintln!("EDGE_TIP_ERROR {error}");
        return None;
    }
    Some(bytes)
}
/// The cue box fades in and out linearly over this long.
const CUE_FADE_S: f32 = 0.12;

fn strip_geometry(edge: Edge, extent: u32) -> Geometry {
    let (anchor, size) = match edge {
        Edge::Top => (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, extent)),
        Edge::Bottom => (Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT, (0, extent)),
        Edge::Left => (Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM, (extent, 0)),
        Edge::Right => (Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM, (extent, 0)),
    };
    Geometry {
        anchor,
        size,
        margin: [0; 4],
        exclusive: extent as i32,
        input: false,
    }
}
fn lip_geometry(lip: &Lip, output: (i32, i32)) -> Geometry {
    let rect = lip.rect((output.0 as f32, output.1 as f32));
    let (w, h) = (rect.w.round().max(1.) as u32, rect.h.round().max(1.) as u32);
    let (x, y) = (rect.x.round() as i32, rect.y.round() as i32);
    let (anchor, margin) = match lip.edge {
        Edge::Top => (Anchor::TOP | Anchor::LEFT, [0, 0, 0, x]),
        Edge::Bottom => (Anchor::BOTTOM | Anchor::LEFT, [0, 0, 0, x]),
        Edge::Left => (Anchor::LEFT | Anchor::TOP, [y, 0, 0, 0]),
        Edge::Right => (Anchor::RIGHT | Anchor::TOP, [y, 0, 0, 0]),
    };
    Geometry {
        anchor,
        size: (w, h),
        margin,
        exclusive: -1,
        input: true,
    }
}

fn external_cue_lip(chrome: &EdgeChrome, cue: &ExternalEdgeCue, output: (i32, i32)) -> Option<Lip> {
    (cue.phase != ExternalEdgePhase::Left)
        .then(|| chrome.lip_at(cue.edge, output, cue.position).cloned())
        .flatten()
}
fn external_cue_fires(phase: ExternalEdgePhase, entered: bool, latched: bool) -> bool {
    phase == ExternalEdgePhase::Triggered || (entered && latched)
}
fn request_external_panel(control: &dyn ShellControl, lip: &Lip, output: &str) -> bool {
    if control.external_panel_open(&lip.opens, output).is_some() {
        control.external_panel_request(&lip.opens, output, false);
        true
    } else {
        false
    }
}

#[derive(Default)]
struct ExternalCueTracker {
    hovered: Option<String>,
    latched: Option<(String, Edge)>,
    progress: Option<(String, f32)>,
    fired: bool,
}
struct ExternalCueTransition {
    left: Option<String>,
    entered: Option<String>,
    fires: bool,
}
impl ExternalCueTracker {
    fn update(&mut self, cue: &ExternalEdgeCue, target: Option<String>) -> ExternalCueTransition {
        let target = (cue.phase != ExternalEdgePhase::Left)
            .then_some(target)
            .flatten();
        let left = self
            .hovered
            .clone()
            .filter(|old| target.as_ref() != Some(old));
        let entered = target
            .clone()
            .filter(|new| self.hovered.as_ref() != Some(new));
        if cue.phase == ExternalEdgePhase::Triggered {
            self.latched = Some((cue.output.clone(), cue.edge));
            self.fired = true;
        } else if cue.phase == ExternalEdgePhase::Approach {
            self.latched = None;
            self.fired = false;
        }
        let latched = self
            .latched
            .as_ref()
            .is_some_and(|(output, edge)| output == &cue.output && *edge == cue.edge);
        let fires = target.is_some() && external_cue_fires(cue.phase, entered.is_some(), latched);
        if cue.phase == ExternalEdgePhase::Left
            && self
                .latched
                .as_ref()
                .is_some_and(|(output, edge)| output == &cue.output && *edge == cue.edge)
        {
            self.latched = None;
            self.fired = false;
        }
        self.hovered = target.clone();
        self.progress = target.as_ref().map(|key| {
            (
                key.clone(),
                if self.fired {
                    0.
                } else {
                    cue.progress.clamp(0., 1.)
                },
            )
        });
        ExternalCueTransition {
            left,
            entered,
            fires,
        }
    }
    fn close(&mut self) -> Option<String> {
        self.latched = None;
        self.progress = None;
        self.fired = false;
        self.hovered.take()
    }
}
use bead_core::Edge;

impl App {
    fn edge_namespace(&self) -> String {
        format!("{}-edge", self.options.namespace)
    }
    /// A lip on the bar's own edge lives inside the bar surface (its hit test uses the
    /// bar's pointer events); every other lip, and every lip while the bar is off, is a
    /// strip surface.
    fn bar_hosts(&self, lip: &Lip) -> bool {
        self.options.bar && !self.bar_off && lip.edge == self.options.edge
    }
    /// Bar-surface rects of the lips the bar hosts. They take the bar's pointer, so a children-only
    /// bar (B0321) keeps them reachable.
    pub(super) fn bar_lip_input(&self, output: &wl_output::WlOutput) -> Vec<[i32; 4]> {
        let Some((w, h)) = self.output.info(output).and_then(|i| i.logical_size) else {
            return Vec::new();
        };
        let origin = bar_origin(self.options.edge, (w, h), self.bar_thickness() as f32);
        self.edge
            .chrome
            .lips
            .iter()
            .filter(|l| self.bar_hosts(l))
            .map(|lip| {
                let r = lip.rect((w as f32, h as f32));
                rendering::outer_rect(Rect::new(r.x - origin.0, r.y - origin.1, r.w, r.h))
            })
            .collect()
    }
    pub(super) fn bar_thickness(&self) -> u32 {
        self.options.bar_size.unwrap_or_else(|| {
            self.options
                .control
                .as_ref()
                .and_then(|c| c.bar_thickness())
                .unwrap_or(50)
        })
    }
    /// The bar's layer size: zero spans the edge it is anchored along.
    pub(super) fn bar_size(&self) -> (u32, u32) {
        let thickness = self.bar_thickness();
        match self.options.edge {
            bead_core::Edge::Left | bead_core::Edge::Right => (thickness, 0),
            bead_core::Edge::Top | bead_core::Edge::Bottom => (0, thickness),
        }
    }
    /// Reconcile edge surfaces with what the product now asks for.
    pub(super) fn sync_edges(&mut self) {
        let Some(control) = self.options.control.clone() else {
            return;
        };
        let chrome = control.edge_chrome();
        let external_takeover = !self.edge.chrome.external_source && chrome.external_source;
        let external_release = self.edge.chrome.external_source && !chrome.external_source;
        let previous_hover = self.edge.hovered.as_deref().and_then(|key| {
            let (output, id) = key.split_once('/')?;
            self.lip_named(id).map(|lip| (output.to_owned(), lip))
        });
        self.edge.chrome = chrome;
        if external_takeover {
            let hovered = cancel_for_external_source(&mut self.edge);
            for panel in pearls::groups::docked_mut(&mut self.panel, &mut self.slots) {
                pin(panel);
            }
            release_external_hover(control.as_ref(), previous_hover);
            if let Some(key) = hovered {
                self.publish_cue_values(&key);
                self.redraw_lip(&key);
            }
        }
        if external_release {
            self.external_edge_cues_closed();
        }
        if self.hidden {
            self.tip_hide("chrome", false);
            self.edge_surfaces.clear();
            self.edge.bar_arts.clear();
            return;
        }
        let chrome = self.edge.chrome.clone();
        let mut wanted: Vec<(wl_output::WlOutput, String, Kind, Geometry)> = Vec::new();
        for output in self.output.outputs() {
            let Some(info) = self.output.info(&output) else {
                continue;
            };
            let (Some(name), Some((w, h))) = (
                info.name.clone(),
                info.logical_size.filter(|(w, h)| *w > 0 && *h > 0),
            ) else {
                continue;
            };
            for (index, edge) in SIDES.into_iter().enumerate() {
                if chrome.reserved[index] > 0 {
                    wanted.push((
                        output.clone(),
                        name.clone(),
                        Kind::Reserved(index),
                        strip_geometry(edge, chrome.reserved[index]),
                    ));
                }
            }
            for lip in chrome.lips.iter().filter(|l| !self.bar_hosts(l)) {
                let geometry = chrome.lip_surface_geometry(lip, (w, h));
                wanted.push((
                    output.clone(),
                    name.clone(),
                    Kind::Lip(lip.id.clone()),
                    geometry,
                ));
            }
        }
        self.edge_surfaces.retain(|s| {
            wanted
                .iter()
                .any(|(o, _, k, _)| *o == s.output && *k == s.kind)
        });
        for (output, name, kind, geometry) in wanted {
            let existing = self
                .edge_surfaces
                .iter()
                .position(|s| s.output == output && s.kind == kind);
            match existing {
                Some(i) if self.edge_surfaces[i].geometry == geometry => {}
                Some(i) => {
                    let s = &mut self.edge_surfaces[i];
                    s.layer.set_anchor(geometry.anchor);
                    s.layer.set_size(geometry.size.0, geometry.size.1);
                    let [t, r, b, l] = geometry.margin;
                    s.layer.set_margin(t, r, b, l);
                    s.layer.set_exclusive_zone(geometry.exclusive);
                    if s.geometry.input != geometry.input {
                        if geometry.input {
                            s.layer.wl_surface().set_input_region(None);
                        } else {
                            match Region::new(&self.compositor) {
                                Ok(empty) => s
                                    .layer
                                    .wl_surface()
                                    .set_input_region(Some(empty.wl_region())),
                                Err(error) => {
                                    eprintln!("EDGE_INPUT_REGION_ERROR {error}");
                                    continue;
                                }
                            }
                        }
                    }
                    s.geometry = geometry;
                    s.drawn = None;
                    s.layer.commit();
                }
                None => match self.create_edge(&output, &name, kind, geometry) {
                    Ok(surface) => self.edge_surfaces.push(surface),
                    Err(error) => eprintln!("EDGE_SURFACE_ERROR {error}"),
                },
            }
        }
        self.sync_bar_arts();
        self.redraw_lips();
    }
    fn create_edge(
        &mut self,
        output: &wl_output::WlOutput,
        name: &str,
        kind: Kind,
        geometry: Geometry,
    ) -> Result<EdgeSurface, String> {
        let manager = self
            .viewporter
            .as_ref()
            .ok_or("edge chrome needs wp_viewporter")?;
        let surface = self.compositor.create_surface(&self.qh);
        if !geometry.input {
            let empty = Region::new(&self.compositor).map_err(|e| e.to_string())?;
            surface.set_input_region(Some(empty.wl_region()));
        }
        let viewport = manager.get_viewport(&surface, &self.qh, ());
        let fractional = self
            .fractional
            .as_ref()
            .map(|m| m.get_fractional_scale(&surface, &self.qh, surface.clone()));
        let layer = self.layers.create_layer_surface(
            &self.qh,
            surface,
            // Keep lips with the bar/frame: normal windows sit below Top, while
            // fullscreen windows cover it (including pointer hit testing). Overlay
            // would leave the arrows interactive above fullscreen content.
            Layer::Top,
            Some(&self.edge_namespace()),
            Some(output),
        );
        layer.set_anchor(geometry.anchor);
        layer.set_size(geometry.size.0, geometry.size.1);
        let [t, r, b, l] = geometry.margin;
        layer.set_margin(t, r, b, l);
        layer.set_exclusive_zone(geometry.exclusive);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        let scale120 = self
            .output
            .info(output)
            .map_or(120, |i| i.scale_factor.max(1) as u32 * 120);
        Ok(EdgeSurface {
            output: output.clone(),
            output_name: name.to_owned(),
            kind,
            geometry,
            layer,
            viewport,
            fractional,
            pool: SlotPool::new(4096, &self.shm).map_err(|e| e.to_string())?,
            buffer: None,
            size: (0, 0),
            scale120,
            configured: false,
            drawn: None,
        })
    }
    pub(super) fn edge_configure(&mut self, layer: &LayerSurface, size: (u32, u32)) -> bool {
        if let Some(tip) = self.edge.tip.as_mut().filter(|t| t.layer == *layer) {
            tip.configured = true;
            tip.present();
            return true;
        }
        let Some(i) = self.edge_surfaces.iter().position(|s| s.layer == *layer) else {
            return false;
        };
        let s = &mut self.edge_surfaces[i];
        s.size = size;
        s.configured = true;
        // The stamp carries size and scale: a repeated configure of the same size draws nothing.
        self.draw_edge(i);
        true
    }
    pub(super) fn edge_closed(&mut self, layer: &LayerSurface) -> bool {
        if self.edge.tip.as_ref().is_some_and(|t| t.layer == *layer) {
            self.edge.tip = None;
            return true;
        }
        let before = self.edge_surfaces.len();
        self.edge_surfaces.retain(|s| s.layer != *layer);
        before != self.edge_surfaces.len()
    }
    pub(super) fn edge_scale(&mut self, surface: &wl_surface::WlSurface, scale120: u32) -> bool {
        // A bar's own scale handler still runs (false below); its lip art follows the new scale.
        for i in 0..self.edge.bar_arts.len() {
            if self.edge.bar_arts[i].parent == *surface {
                self.edge.bar_arts[i].scale120 = scale120.max(1);
                self.draw_bar_art(i);
            }
        }
        let Some(i) = self
            .edge_surfaces
            .iter()
            .position(|s| s.layer.wl_surface() == surface)
        else {
            return false;
        };
        self.edge_surfaces[i].scale120 = scale120.max(1);
        self.edge_surfaces[i].drawn = None;
        self.draw_edge(i);
        true
    }
    pub(super) fn edge_output_removed(&mut self, output: &wl_output::WlOutput) {
        if let Some(name) = self
            .edge_surfaces
            .iter()
            .find(|s| s.output == *output)
            .map(|s| s.output_name.clone())
        {
            self.edge.gate.forget_prefix(&format!("{name}/"));
            if self
                .edge
                .hovered
                .as_deref()
                .is_some_and(|k| k.starts_with(&format!("{name}/")))
            {
                self.edge.hovered = None;
            }
        }
        if self.edge.tip.as_ref().is_some_and(|t| t.output == *output) {
            self.tip_hide("output", false);
        }
        self.edge_surfaces.retain(|s| s.output != *output);
        self.edge.bar_arts.retain(|a| a.output != *output);
    }
    fn lip_named(&self, id: &str) -> Option<Lip> {
        self.edge.chrome.lips.iter().find(|l| l.id == id).cloned()
    }
    /// The lip's panel is open on this output.
    fn lip_active(&self, output: &wl_output::WlOutput, lip: &Lip) -> bool {
        if let Some(open) =
            self.options.control.as_ref().and_then(|control| {
                control.external_panel_open(&lip.opens, &self.output_id(output))
            })
        {
            return open;
        }
        self.docked_panels().any(|panel| {
            panel.target
                && panel.name.as_deref() == Some(lip.opens.as_str())
                && panel.output.as_ref() == Some(output)
        })
    }
    /// B0518: the lip's tab is docked on its panel (the resident's or a group's).
    fn lip_attached(&self, k: &str) -> bool {
        self.docked_panels().any(|panel| panel.attached(k))
    }
    /// B0517: an open local panel here will dock this lip as its tab (`panel_lip`'s pick, by the
    /// view's motion edge, known from the open request) and has not committed a moved frame yet.
    fn lip_held(&self, output: &wl_output::WlOutput, lip: &Lip) -> bool {
        self.docked_panels().any(|panel| {
            let edge = |scene: &Scene| scene.motion.as_ref().map(|m| m.edge);
            let edge = (panel.spec.as_ref().and_then(|spec| edge(&spec.fallback))).or_else(|| {
                panel
                    .companion
                    .as_ref()
                    .and_then(|(scene, _, _)| edge(scene))
            });
            panel.target
                && panel.handover.held()
                && !panel.detached()
                && panel.output.as_ref() == Some(output)
                && (panel.name.as_deref().zip(edge))
                    .and_then(|(name, edge)| self.edge.chrome.tab_lip_for(name, edge))
                    .is_some_and(|tab_lip| tab_lip.id == lip.id)
        })
    }
    fn lip_progress(&self, key: &str) -> f32 {
        self.edge.progress(key)
    }
    /// The lip that attaches to the resident panel as its tab: it opens that view, sits on the
    /// edge the panel docks at, and the panel is local (not host-owned) and not a pearl.
    fn panel_lip(&self) -> Result<(wl_output::WlOutput, Lip), &'static str> {
        let name = self.panel.name.as_deref().ok_or("no_panel_name")?;
        let output = self.panel.output.clone().ok_or("no_panel_output")?;
        let edge = self
            .panel
            .companion
            .as_ref()
            .and_then(|(scene, _, _)| scene.motion.as_ref())
            .ok_or("no_motion")?
            .edge;
        if self.panel.detached() {
            return Err("pearl");
        }
        let control = self.options.control.as_ref().ok_or("no_control")?;
        if control
            .external_panel_open(name, &self.output_id(&output))
            .is_some()
        {
            return Err("external_panel");
        }
        let lip = self
            .edge
            .chrome
            .tab_lip_for(name, edge)
            .ok_or("no_lip_for_panel_edge")?
            .clone();
        Ok((output, lip))
    }
    /// Before a panel frame: attach the panel's lip as its tab (or drop a tab of another lip).
    /// While a tab exists the panel's motion stays on the client frame path: a subsurface is not
    /// part of a compositor-driven atlas, so the compositor could not move the tab with the body.
    pub(super) fn lip_tab_prepare(&mut self, parent: &wl_surface::WlSurface) {
        let (output, lip) = match self.panel_lip() {
            Ok(found) => found,
            Err(reason) => {
                self.lip_tab_detach();
                let panel = self.panel.name.as_deref().unwrap_or("-");
                self.edge
                    .tab_outcome(format!("skipped panel={panel} reason={reason}"));
                return;
            }
        };
        let key = key(&self.output_id(&output), &lip.id);
        if self.panel.tab.as_ref().is_some_and(|tab| tab.key != key) {
            self.lip_tab_detach();
        }
        if self.panel.tab.is_some() {
            return;
        }
        let (Some(subcompositor), Some(viewporter)) =
            (self.subcompositor.as_ref(), self.viewporter.as_ref())
        else {
            self.edge
                .tab_outcome("skipped reason=no_subcompositor_or_viewporter".into());
            return;
        };
        let Some(size) = self.output.info(&output).and_then(|info| info.logical_size) else {
            self.edge
                .tab_outcome("skipped reason=no_logical_size".into());
            return;
        };
        let Ok(pool) = SlotPool::new(4096, &self.shm) else {
            self.edge.tab_outcome("skipped reason=pool".into());
            return;
        };
        self.edge
            .tab_outcome(format!("attached key={key} edge={:?}", lip.edge));
        let surface = self.compositor.create_surface(&self.qh);
        if let Ok(region) = Region::new(&self.compositor) {
            if self.edge.chrome.lip_surface_geometry(&lip, size).input {
                let band = self.edge.chrome.docked_input_band(&lip);
                region.add(band.x as i32, band.y as i32, band.w as i32, band.h as i32);
            }
            surface.set_input_region(Some(region.wl_region()));
        }
        let role = subcompositor.get_subsurface(&surface, parent, &self.qh, ());
        role.set_desync();
        let viewport = viewporter.get_viewport(&surface, &self.qh, ());
        if let Some(control) = &self.options.control {
            control.lip_tab_docked(&lip.id, &self.output_id(&output), true);
        }
        self.panel.tab = Some(LipTab {
            key,
            rest: lip.rect((size.0 as f32, size.1 as f32)),
            posed: lip.rect((size.0 as f32, size.1 as f32)),
            lip,
            output,
            surface,
            role,
            viewport,
            pool,
            buffer: None,
            drawn: None,
            at: (0, 0),
            placed: None,
            attach: 0.,
            active: true,
            scale120: 120,
            hovered: false,
        });
    }
    /// After a panel frame committed at `progress` (B0517): the tab takes the state that frame posed,
    /// and the lips that open this panel redraw in the same dispatch when it came or went or the
    /// body first moved. The pill goes with the body's first move and comes back with its last.
    pub(super) fn lip_tab_handover(&mut self, progress: Option<f32>) {
        let redraw = self.panel.handover.commit(progress);
        if self.panel.handover.shown {
            self.edge
                .draw_tab(&mut self.panel.tab, self.options.edge_art.as_ref());
        } else if let Some(tab) = self.panel.tab.as_mut()
            && tab.drawn.take().is_some()
        {
            tab.buffer = None;
            tab.surface.attach(None, 0, 0);
            tab.surface.commit();
        }
        // A pearl or guide redraws no lips: it would draw them without the resident's tab (B0297).
        let (true, false, Some(name), Some(output)) = (
            redraw,
            self.panel.detached(),
            &self.panel.name,
            &self.panel.output,
        ) else {
            return;
        };
        let output = self.output_id(output);
        let keys: Vec<_> = (self.edge.chrome.lips.iter())
            .filter(|lip| lip.opens == *name)
            .map(|lip| key(&output, &lip.id))
            .collect();
        for k in keys {
            self.redraw_lip(&k);
        }
    }
    /// The panel surface unmaps or goes: the edge lip takes over first, then the tab goes.
    pub(super) fn lip_tab_detach(&mut self) {
        if let Some(tab) = self.panel.tab.take() {
            (self.panel.handover.want, self.panel.handover.shown) = (false, false);
            let key = tab.key.clone();
            drop(tab);
            if let (Some(control), Some((output, id))) =
                (&self.options.control, key.split_once('/'))
            {
                control.lip_tab_docked(id, output, false);
            }
            // The tab's surface is gone, so its Leave never comes: hover it held ends here.
            if self.edge.hovered.as_deref() == Some(key.as_str()) {
                self.edge.hovered = None;
            }
            self.redraw_lip(&key);
        }
    }

    pub(super) fn external_edge_cue(&mut self, cue: ExternalEdgeCue) {
        if !cue.position.0.is_finite() || !cue.position.1.is_finite() || !cue.progress.is_finite() {
            return;
        }
        if cue.phase != ExternalEdgePhase::Left
            && (!self.edge.chrome.external_source || self.edge.chrome.click_to_open)
        {
            return;
        }
        let belongs = |key: &str| {
            let Some((output, id)) = key.split_once('/') else {
                return false;
            };
            output == cue.output
                && self
                    .edge
                    .chrome
                    .lips
                    .iter()
                    .any(|lip| lip.id == id && lip.edge == cue.edge)
        };
        if cue.phase == ExternalEdgePhase::Left
            && !self.edge.external.hovered.as_deref().is_some_and(belongs)
            && !self
                .edge
                .external
                .latched
                .as_ref()
                .is_some_and(|(output, edge)| output == &cue.output && *edge == cue.edge)
        {
            return;
        }
        let output_size = self
            .output
            .outputs()
            .into_iter()
            .find_map(|output| {
                self.output.info(&output).and_then(|info| {
                    (info.name.as_deref() == Some(cue.output.as_str()))
                        .then_some(info.logical_size)
                        .flatten()
                })
            })
            .unwrap_or((0, 0));
        let found = external_cue_lip(&self.edge.chrome, &cue, output_size);
        let target = found.as_ref().map(|lip| key(&cue.output, &lip.id));
        let transition = self.edge.external.update(&cue, target);
        if let Some(old) = transition.left {
            if let Some((output, id)) = old.split_once('/')
                && let Some(lip) = self.lip_named(id)
                && let Some(control) = &self.options.control
            {
                control.external_panel_hover(&lip.opens, output, false);
            }
            self.edge.hovered = None;
            self.edge.gate.rearm(&old);
            self.redraw_lip(&old);
            self.settle_edge_exit();
        }
        if cue.phase == ExternalEdgePhase::Left {
            return;
        }
        let Some(lip) = found else {
            return;
        };
        let k = key(&cue.output, &lip.id);
        if cue.phase == ExternalEdgePhase::Approach {
            self.edge.opening = None;
        }
        self.edge.hovered = Some(k.clone());
        self.settle_edge_exit();
        if transition.entered.is_some()
            && let Some(control) = &self.options.control
        {
            control.external_panel_hover(&lip.opens, &cue.output, true);
        }
        if transition.fires {
            self.external_lip_fire(&cue.output, &lip);
        }
        self.redraw_lip(&k);
    }

    pub(super) fn external_edge_cues_closed(&mut self) {
        let had_external_state = self.edge.external.progress.is_some()
            || self.edge.external.latched.is_some()
            || self.edge.external.hovered.is_some()
            || (self.edge.chrome.external_source && self.edge.hovered.is_some());
        if !had_external_state {
            return;
        }
        let k = self.edge.external.close();
        if let Some(k) = &k
            && let Some((output, id)) = k.split_once('/')
            && let Some(lip) = self.lip_named(id)
            && let Some(control) = &self.options.control
        {
            control.external_panel_hover(&lip.opens, output, false);
        }
        self.edge.hovered = None;
        self.edge.external = ExternalCueTracker::default();
        if let Some(k) = k {
            self.edge.gate.rearm(&k);
            self.redraw_lip(&k);
        }
        self.settle_edge_exit();
    }

    fn external_lip_fire(&mut self, output: &str, lip: &Lip) {
        complete_edge_cue(&mut self.edge);
        let k = key(output, &lip.id);
        if self.lip_active_on(output, lip) || !self.lip_allowed(lip) || !self.edge.gate.can_open(&k)
        {
            return;
        }
        self.edge.opening = Some(k);
        self.edge.opening_epoch = self.edge.opening_epoch.wrapping_add(1);
        let epoch = self.edge.opening_epoch;
        let (out, id) = (output.to_owned(), lip.id.clone());
        let _ = self.loop_handle.insert_source(
            Timer::from_duration(OPENING_EXPIRY),
            move |_, _, app| {
                let k = key(&out, &id);
                let pending = app.edge.opening.as_deref() == Some(&k);
                if opening_expired(epoch, app.edge.opening_epoch, pending) {
                    app.edge.opening = None;
                    app.redraw_lips();
                }
                TimeoutAction::Drop
            },
        );
        self.open_lip(output, lip);
    }
    fn lip_active_on(&self, output: &str, lip: &Lip) -> bool {
        self.output
            .outputs()
            .into_iter()
            .find_map(|wl_output| {
                self.output.info(&wl_output).and_then(|info| {
                    (info.name.as_deref() == Some(output)).then(|| self.lip_active(&wl_output, lip))
                })
            })
            .unwrap_or(false)
    }

    /// B0499b: on the panel's output, what a `reveal_from = "trigger"` panel grows out of: a pointer open's bar
    /// `region` (its footprint on the bar's inner edge, so the pill stays drawn), else the panel's lip (B0505: its
    /// footprint on the frame's inner edge), else that region; zero-depth, so square.
    pub(super) fn trigger(&self, region: Option<Rect>, pressed: bool) -> Option<(Rect, f32)> {
        let info = self.output.info(self.panel.output.as_ref()?)?;
        let (w, h) = info.logical_size?;
        let (w, h, t) = (w as f32, h as f32, self.bar_thickness() as f32);
        // Along its edge the bar surface starts at the output's origin (`bar_origin`).
        let footprint = region.map(|r| match self.options.edge {
            Edge::Top => Rect::new(r.x, t, r.w, 0.),
            Edge::Bottom => Rect::new(r.x, h - t, r.w, 0.),
            Edge::Left => Rect::new(t, r.y, 0., r.h),
            Edge::Right => Rect::new(w - t, r.y, 0., r.h),
        });
        let name = self.panel.name.as_deref()?;
        let (mine, docking) = (&self.edge.chrome.lips, &self.edge.chrome.tab_lips);
        let lip = mine.iter().chain(docking).find(|lip| lip.opens == name);
        let lip = lip.map(|lip| lip.inner_edge((w, h)));
        let r = footprint.filter(|_| pressed).or(lip).or(footprint)?;
        Some((r, r.w.min(r.h) / 2.))
    }
    fn open_lip(&mut self, output: &str, lip: &Lip) {
        self.tip_hide("open", false);
        if self
            .options
            .control
            .as_deref()
            .is_some_and(|control| request_external_panel(control, lip, output))
        {
            return;
        }
        // B0518: the hover ownership goes to the panel that serves the lip's view.
        self.in_view(Some(&lip.opens), true, |app| {
            app.panel.exit = Default::default();
            app.panel.hover_opened = Some(key(output, &lip.id));
            if let Err(error) = app.request_panel_at(Some(&lip.opens), Some(output), true, None) {
                eprintln!("EDGE_OPEN_ERROR {error}");
                app.panel.hover_opened = None;
                app.edge.opening = None;
            }
        });
    }
    fn draw_edge(&mut self, index: usize) {
        let s = &self.edge_surfaces[index];
        if !s.configured || s.size.0 == 0 || s.size.1 == 0 {
            return;
        }
        let (size, scale120) = (s.size, s.scale120);
        let mut opened = false;
        let svg = match &s.kind {
            Kind::Reserved(_) => None,
            Kind::Lip(id) => self.lip_named(id).and_then(|lip| {
                let k = key(&s.output_name, id);
                let state = self.free_lip_state(&s.output, &k, &lip);
                if state.active && self.edge.opening.as_deref() == Some(k.as_str()) {
                    opened = true;
                }
                free_lip_art(
                    lip_docked(
                        state.active,
                        self.lip_attached(&k),
                        self.docked_elsewhere(&k),
                    ),
                    self.options.edge_art.as_ref(),
                    &lip,
                    size,
                    state,
                )
            }),
        };
        if opened {
            self.edge.opening = None;
        }
        let stamp = art_stamp(svg.as_ref());
        let s = &mut self.edge_surfaces[index];
        if s.drawn == Some((stamp, size, scale120)) {
            return;
        }
        let Some(buffer) = present_art(
            s.layer.wl_surface(),
            &s.viewport,
            &mut s.pool,
            svg.as_deref(),
            size,
            scale120,
            || {
                let (g, output) = (&s.geometry, self.output.info(&s.output));
                let output = output.and_then(|i| i.logical_size).unwrap_or_default();
                let (x, y) = surface_origin(g.anchor, g.margin, size, output);
                let id: &str = if let Kind::Lip(id) = &s.kind { id } else { "-" };
                let rect = Rect::new(x as f32, y as f32, size.0 as f32, size.1 as f32);
                (key(&s.output_name, id), "lip", rect, None)
            },
        ) else {
            return;
        };
        s.buffer = Some(buffer);
        s.drawn = Some((stamp, size, scale120));
    }
    fn free_lip_state(&self, output: &wl_output::WlOutput, k: &str, lip: &Lip) -> LipState {
        LipState {
            progress: self.lip_progress(k),
            active: free_active(self.lip_active(output, lip), self.lip_held(output, lip)),
            attach: 0.,
            hovered: self.edge.hovered.as_deref() == Some(k),
        }
    }
    /// Keep one art subsurface per output for each bar-hosted lip, on the current bar surface: a
    /// rebuilt bar (bar toggled, hotplug) has a new surface, so the old art goes with it.
    fn sync_bar_arts(&mut self) {
        let mut wanted = Vec::new();
        if self.options.edge_art.is_some() && !self.hidden {
            let thickness = self.bar_thickness() as f32;
            for output in self.output.outputs() {
                let Some((w, h)) = self
                    .output
                    .info(&output)
                    .and_then(|i| i.logical_size)
                    .filter(|(w, h)| *w > 0 && *h > 0)
                else {
                    continue;
                };
                let Some(bar) = self
                    .surfaces
                    .iter()
                    .find(|s| !s.companion && s.output == output)
                else {
                    continue;
                };
                let (parent, scale120) = (bar.wl_surface().clone(), bar.scale120.max(1));
                let origin = bar_origin(self.options.edge, (w, h), thickness);
                for lip in self.edge.chrome.lips.iter().filter(|l| self.bar_hosts(l)) {
                    let r = lip.rect((w as f32, h as f32));
                    let rect = Rect::new(
                        r.x - origin.0,
                        r.y - origin.1,
                        r.w.round().max(1.),
                        r.h.round().max(1.),
                    );
                    wanted.push((
                        key(&self.output_id(&output), &lip.id),
                        lip.clone(),
                        output.clone(),
                        parent.clone(),
                        rect,
                        scale120,
                    ));
                }
            }
        }
        self.edge.bar_arts.retain(|a| {
            wanted
                .iter()
                .any(|(k, _, _, p, _, _)| *k == a.key && *p == a.parent)
        });
        for (k, lip, output, parent, rect, scale120) in wanted {
            if let Some(a) = self.edge.bar_arts.iter_mut().find(|a| a.key == k) {
                if a.rect != rect || a.lip != lip {
                    a.role
                        .set_position(rect.x.round() as i32, rect.y.round() as i32);
                    a.rect = rect;
                    a.lip = lip;
                    a.drawn = None;
                    a.parent.commit();
                }
                continue;
            }
            let (Some(subcompositor), Some(viewporter), Ok(pool), Ok(empty)) = (
                self.subcompositor.as_ref(),
                self.viewporter.as_ref(),
                SlotPool::new(4096, &self.shm),
                Region::new(&self.compositor),
            ) else {
                continue;
            };
            let surface = self.compositor.create_surface(&self.qh);
            surface.set_input_region(Some(empty.wl_region()));
            let role = subcompositor.get_subsurface(&surface, &parent, &self.qh, ());
            role.set_desync();
            role.set_position(rect.x.round() as i32, rect.y.round() as i32);
            let viewport = viewporter.get_viewport(&surface, &self.qh, ());
            self.edge.bar_arts.push(BarArt {
                key: k,
                lip,
                output,
                parent,
                rect,
                surface,
                role,
                viewport,
                pool,
                buffer: None,
                drawn: None,
                scale120,
            });
            // The position applies with the bar's next commit.
            if let Some(a) = self.edge.bar_arts.last() {
                a.parent.commit();
            }
        }
    }
    fn draw_bar_art(&mut self, index: usize) {
        let a = &self.edge.bar_arts[index];
        let state = self.free_lip_state(&a.output, &a.key, &a.lip);
        let size = (a.rect.w as u32, a.rect.h as u32);
        let svg = free_lip_art(
            lip_docked(
                state.active,
                self.lip_attached(&a.key),
                self.docked_elsewhere(&a.key),
            ),
            self.options.edge_art.as_ref(),
            &a.lip,
            size,
            state,
        );
        let stamp = (art_stamp(svg.as_ref()), a.scale120);
        let pose = Some((state.progress, state.active));
        let a = &mut self.edge.bar_arts[index];
        if a.drawn == Some(stamp) {
            return;
        }
        a.buffer = present_art(
            &a.surface,
            &a.viewport,
            &mut a.pool,
            svg.as_deref(),
            size,
            a.scale120,
            || {
                let o = self.output.info(&a.output).and_then(|i| i.logical_size);
                let o = o.map_or((0., 0.), |(w, h)| (w as f32, h as f32));
                (a.key.clone(), "bar-lip", a.lip.rect(o), pose)
            },
        );
        a.drawn = Some(stamp);
    }
    /// Any panel of this process is open or opening on the output (resident, pearl or guide), or the
    /// host owns an open one for the lip.
    fn tip_panel_open(&self, output: &wl_output::WlOutput, lip: &Lip) -> bool {
        (self.panel.target && self.panel.output.as_ref() == Some(output))
            || self.panel.pearl.is_some()
            || self.open_groups_on(output).next().is_some()
            || self.options.control.as_ref().is_some_and(|control| {
                control.external_panel_open(&lip.opens, &self.output_id(output)) == Some(true)
            })
    }
    /// The tooltip's lip, scene, output and output size, if it may show for `k` now.
    fn tip_scene(&self, k: &str) -> Result<TipPlan, &'static str> {
        let (name, id) = k.split_once('/').ok_or("chrome")?;
        let lip = self.lip_named(id).ok_or("chrome")?;
        let output = self
            .output
            .outputs()
            .into_iter()
            .find(|o| self.output_id(o) == name)
            .ok_or("output")?;
        let size = self
            .output
            .info(&output)
            .and_then(|i| i.logical_size)
            .ok_or("output")?;
        let open = self.free_lip_state(&output, k, &lip).active
            || self.lip_attached(k)
            || self.tip_panel_open(&output, &lip);
        let art = self.options.edge_tip.as_ref().ok_or("chrome")?;
        let hovered = self.edge.hovered.as_deref() == Some(k);
        let scene = tip_resolve(art, &lip, hovered, self.pointer_pressed, open)?;
        Ok((lip, scene, output, size))
    }
    /// The scale the tip renders at: the fractional scale of the hovered lip's own surface, else of a
    /// bar art on the output, else the output's integer scale.
    fn tip_scale120(&self, output: &wl_output::WlOutput, lip: &str) -> u32 {
        self.edge_surfaces
            .iter()
            .find(|s| s.output == *output && s.kind == Kind::Lip(lip.to_owned()))
            .map(|s| s.scale120)
            .or_else(|| {
                (self.edge.bar_arts.iter())
                    .find(|a| a.output == *output)
                    .map(|a| a.scale120)
            })
            .unwrap_or_else(|| {
                self.output
                    .info(output)
                    .map_or(120, |i| i.scale_factor.max(1) as u32 * 120)
            })
    }
    /// The pointer entered a lip: after 400 ms still there, show its tooltip.
    fn tip_begin(&mut self, k: &str) {
        self.tip_hide("leave", true);
        if self.options.edge_tip.is_none() {
            return;
        }
        let epoch = self.edge.tip_arm();
        let k = k.to_owned();
        let _ =
            self.loop_handle
                .insert_source(Timer::from_duration(TIP_DELAY), move |_, _, app| {
                    if app.edge.tip_current(epoch) {
                        app.tip_show(&k);
                    }
                    TimeoutAction::Drop
                });
    }
    fn tip_show(&mut self, k: &str) {
        let Ok((lip, scene, output, out_size)) = self.tip_scene(k) else {
            return;
        };
        let size = (
            scene.bounds.w.ceil().max(1.) as u32,
            scene.bounds.h.ceil().max(1.) as u32,
        );
        let scale120 = self.tip_scale120(&output, &lip.id);
        let Some(pixels) = render_tip(&scene, size, scale120) else {
            return;
        };
        self.edge.tip = None;
        let (Some(manager), Ok(pool), Ok(empty)) = (
            self.viewporter.as_ref(),
            SlotPool::new(4096, &self.shm),
            Region::new(&self.compositor),
        ) else {
            return;
        };
        let surface = self.compositor.create_surface(&self.qh);
        surface.set_input_region(Some(empty.wl_region()));
        let viewport = manager.get_viewport(&surface, &self.qh, ());
        let layer = self.layers.create_layer_surface(
            &self.qh,
            surface,
            Layer::Overlay,
            Some(&format!("{}-tip", self.edge_namespace())),
            Some(&output),
        );
        let (anchor, [t, r, b, l]) = tip_placement(&lip, out_size, size);
        layer.set_anchor(anchor);
        layer.set_size(size.0, size.1);
        layer.set_margin(t, r, b, l);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        let fade = tip_fade(0., 1., 0., bead_core::animation::reduced_motion());
        self.edge.tip = Some(Tip {
            key: k.to_owned(),
            output,
            layer,
            viewport,
            pool,
            buffer: None,
            pixels,
            size,
            scale120,
            configured: false,
            fade,
            target: 1.,
        });
        bead_core::vprintln!("EDGE_TIP lip={k} shown");
        if fade < 1. {
            self.tip_fade_timer();
        }
    }
    /// Hide the tooltip and cancel a pending show: a fade (leave) or at once (press, open, chrome, output).
    fn tip_hide(&mut self, reason: &str, fade: bool) {
        self.edge.tip_cancel();
        let Some(tip) = self.edge.tip.as_mut() else {
            return;
        };
        if tip.target > 0. {
            bead_core::vprintln!("EDGE_TIP lip={} hidden reason={reason}", tip.key);
        }
        tip.target = 0.;
        tip.fade = if fade {
            tip_fade(tip.fade, 0., 0., bead_core::animation::reduced_motion())
        } else {
            0.
        };
        if tip.fade > 0. {
            self.tip_fade_timer();
        } else {
            self.edge.tip = None;
            self.edge.tip_fade_epoch = self.edge.tip_fade_epoch.wrapping_add(1);
        }
    }
    fn tip_fade_timer(&mut self) {
        self.edge.tip_fade_epoch = self.edge.tip_fade_epoch.wrapping_add(1);
        let (epoch, mut last) = (self.edge.tip_fade_epoch, Instant::now());
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(FRAME), move |_, _, app| {
                let Some(tip) = app.edge.tip.as_mut() else {
                    return TimeoutAction::Drop;
                };
                if app.edge.tip_fade_epoch != epoch {
                    return TimeoutAction::Drop;
                }
                let now = Instant::now();
                let step = now.duration_since(last).as_secs_f32() / TIP_FADE_S;
                last = now;
                let reduced = bead_core::animation::reduced_motion();
                tip.fade = tip_fade(tip.fade, tip.target, step, reduced);
                if tip.fade == 0. && tip.target == 0. {
                    app.edge.tip = None;
                    return TimeoutAction::Drop;
                }
                tip.present();
                if tip.fade == tip.target {
                    TimeoutAction::Drop
                } else {
                    TimeoutAction::ToDuration(FRAME)
                }
            });
    }
    /// A lip redraw (palette, state or chrome change) with a visible tooltip: ask the host again, then
    /// re-render, or hide when the tip may no longer show.
    fn tip_refresh(&mut self) {
        let Some(tip) = self.edge.tip.as_ref().filter(|t| t.target > 0.) else {
            return;
        };
        let k = tip.key.clone();
        match self.tip_scene(&k) {
            Err("leave") => self.tip_hide("leave", true),
            Err(reason) => self.tip_hide(reason, false),
            Ok((lip, scene, output, out_size)) => {
                let scale120 = self.tip_scale120(&output, &lip.id);
                let Some(tip) = self.edge.tip.as_mut() else {
                    return;
                };
                let size = (
                    scene.bounds.w.ceil().max(1.) as u32,
                    scene.bounds.h.ceil().max(1.) as u32,
                );
                let Some(pixels) = render_tip(&scene, size, scale120) else {
                    return;
                };
                let (anchor, [t, r, b, l]) = tip_placement(&lip, out_size, size);
                tip.layer.set_anchor(anchor);
                tip.layer.set_size(size.0, size.1);
                tip.layer.set_margin(t, r, b, l);
                (tip.pixels, tip.size, tip.scale120) = (pixels, size, scale120);
                tip.present();
            }
        }
    }
    pub(super) fn redraw_lips(&mut self) {
        self.gate_external_close();
        self.tip_refresh();
        for i in 0..self.edge.bar_arts.len() {
            self.draw_bar_art(i);
        }
        self.refresh_strip_cursor();
        for i in 0..self.edge_surfaces.len() {
            if matches!(self.edge_surfaces[i].kind, Kind::Lip(_)) {
                self.draw_edge(i);
            }
        }
    }
    /// An externally owned panel that closes under its resting lip must not reopen until the pointer
    /// leaves, as `edges_panel_changed` does for a local one. Runs with every lip redraw: the hover
    /// and the host's open state change there.
    fn gate_external_close(&mut self) {
        let now = self.edge.hovered.clone().and_then(|k| {
            let (output, id) = k.split_once('/')?;
            let lip = self.lip_named(id)?;
            let open = self
                .options
                .control
                .as_ref()?
                .external_panel_open(&lip.opens, output)?;
            Some((k, open))
        });
        let now = now.as_ref().map(|(k, open)| (k.as_str(), *open));
        if let Some(k) = external_closed(self.edge.external_open.as_deref(), now) {
            self.edge.gate.dismiss(&k);
        }
        self.edge.external_open = now.filter(|(_, open)| *open).map(|(k, _)| k.to_owned());
    }
    /// Another process's tab for this lip (`output/id`) is still docked on its panel.
    fn docked_elsewhere(&self, k: &str) -> bool {
        k.split_once('/')
            .zip(self.options.control.as_ref())
            .is_some_and(|((output, id), control)| control.external_tab_docked(id, output))
    }
    fn lip_allowed(&self, lip: &Lip) -> bool {
        let Some(control) = &self.options.control else {
            return false;
        };
        // B0520: every open docked panel is asked, the resident and each app group.
        let open = self.docked_panels().filter(|p| p.target);
        let open = open.map(|p| p.name.as_deref());
        pearls::groups::hover_allowed(open, |open| control.edge_hover_allowed(open))
            && control.panel_allowed(&lip.opens)
    }
    /// The pointer is on a lip (enter or motion).
    fn lip_approach(&mut self, output: &str, lip: &Lip, wl_output: Option<&wl_output::WlOutput>) {
        if self.edge.chrome.external_source && !self.edge.chrome.click_to_open {
            return;
        }
        let k = key(output, &lip.id);
        let entered = self.edge.hovered.as_deref() != Some(k.as_str());
        self.edge.hovered = Some(k.clone());
        self.settle_edge_exit();
        if entered {
            if let Some(control) = &self.options.control {
                control.external_panel_hover(&lip.opens, output, true);
            }
            self.redraw_lip(&k);
            self.tip_begin(&k);
        }
        let active = wl_output.is_some_and(|o| self.lip_active(o, lip));
        let chrome = &self.edge.chrome;
        if active
            || self.edge.dwell.waiting()
            || !may_dwell(
                self.pointer_pressed,
                chrome.click_to_open,
                self.lip_allowed(lip),
                self.edge.gate.can_open(&k),
            )
        {
            return;
        }
        let delay = chrome.hover_delay_ms;
        let motion = !bead_core::animation::reduced_motion();
        self.edge.dwelling = Some(k.clone());
        self.edge.dwell_epoch = self.edge.dwell_epoch.wrapping_add(1);
        let epoch = self.edge.dwell_epoch;
        match self.edge.dwell.start(delay, motion) {
            Start::Fire => self.lip_fire(),
            Start::Frames => {
                self.schedule_dwell_frames(epoch);
                self.redraw_lip(&k);
            }
            Start::Timer(ms) => {
                self.schedule_dwell_timer(epoch, ms);
                self.redraw_lip(&k);
            }
        }
    }
    fn schedule_dwell_frames(&mut self, epoch: u64) {
        let mut last = Instant::now();
        let _ = self
            .loop_handle
            .insert_source(Timer::from_duration(FRAME), move |_, _, app| {
                if app.edge.dwell_epoch != epoch {
                    return TimeoutAction::Drop;
                }
                let now = Instant::now();
                let seconds = now.duration_since(last).as_secs_f32();
                last = now;
                if app.edge.dwell.advance(seconds) {
                    app.lip_fire();
                    TimeoutAction::Drop
                } else {
                    if let Some(k) = app.edge.dwelling.clone() {
                        app.redraw_lip(&k);
                    }
                    TimeoutAction::ToDuration(FRAME)
                }
            });
    }
    fn schedule_dwell_timer(&mut self, epoch: u64, ms: u32) {
        let _ = self.loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(u64::from(ms))),
            move |_, _, app| {
                if app.edge.dwell_epoch == epoch && app.edge.dwell.elapse() {
                    app.lip_fire();
                }
                TimeoutAction::Drop
            },
        );
    }
    /// A dwell completed: open the panel if the pointer is still there and still allowed.
    fn lip_fire(&mut self) {
        let Some(k) = self.edge.dwelling.take() else {
            return;
        };
        self.edge.dwell.cancel();
        // The cue closes with the panel so it does not remain visible over the opened surface.
        complete_edge_cue(&mut self.edge);
        let Some((output, id)) = k.split_once('/') else {
            return;
        };
        let (output, id) = (output.to_owned(), id.to_owned());
        let still = self.edge.hovered.as_deref() == Some(k.as_str());
        let Some(lip) = self.lip_named(&id) else {
            return;
        };
        if !self.edge.chrome.maps_lip_surfaces()
            || !still
            || self.edge.chrome.click_to_open
            || !self.lip_allowed(&lip)
            || !self.edge.gate.can_open(&k)
        {
            self.redraw_lip(&k);
            return;
        }
        self.open_lip(&output, &lip);
        self.redraw_lip(&k);
    }
    /// Tell the bar's view how far the hover dwell of its own lip has filled (`bead.edge.dwell`, 0..1) and how
    /// visible its cue is (`bead.edge.fade`, a 120 ms linear fade): the view draws them.
    fn publish_cue(&mut self, k: &str) {
        let Some((_, id)) = k.split_once('/') else {
            return;
        };
        if !self
            .edge
            .chrome
            .lips
            .iter()
            .any(|l| l.id == id && self.bar_hosts(l))
        {
            return;
        }
        let target = cue_target(self.lip_progress(k), self.lip_attached(k));
        self.publish_cue_values(k);
        if self.edge.cue_fade != target {
            self.edge.cue_epoch = self.edge.cue_epoch.wrapping_add(1);
            let epoch = self.edge.cue_epoch;
            let (k, mut last) = (k.to_owned(), Instant::now());
            let _ =
                self.loop_handle
                    .insert_source(Timer::from_duration(FRAME), move |_, _, app| {
                        if app.edge.cue_epoch != epoch {
                            return TimeoutAction::Drop;
                        }
                        let now = Instant::now();
                        let step = now.duration_since(last).as_secs_f32() / CUE_FADE_S;
                        last = now;
                        let target = cue_target(app.lip_progress(&k), app.lip_attached(&k));
                        let fade = app.edge.cue_fade;
                        app.edge.cue_fade = if target > fade {
                            (fade + step).min(target)
                        } else {
                            (fade - step).max(target)
                        };
                        let done = app.edge.cue_fade == target;
                        app.publish_cue_values(&k);
                        if done {
                            TimeoutAction::Drop
                        } else {
                            TimeoutAction::ToDuration(FRAME)
                        }
                    });
        }
    }
    fn publish_cue_values(&mut self, k: &str) {
        let Some((output, _)) = k.split_once('/') else {
            return;
        };
        let values = std::collections::BTreeMap::from([
            (
                "bead.edge.dwell".to_owned(),
                bead_core::Value::Number(f64::from(self.lip_progress(k))),
            ),
            (
                "bead.edge.fade".to_owned(),
                bead_core::Value::Number(f64::from(self.edge.cue_fade)),
            ),
        ]);
        let event = UiEvent::Model(values);
        match self.output_sessions.get(output) {
            Some(session) => {
                let epoch = session.epoch;
                self.ui(UiEvent::Output(epoch, output.to_owned(), Box::new(event)));
            }
            None => self.ui(event),
        }
    }
    fn redraw_lip(&mut self, k: &str) {
        self.gate_external_close();
        self.refresh_strip_cursor();
        self.publish_cue(k);
        if let Some(panel) = pearls::groups::docked_mut(&mut self.panel, &mut self.slots)
            .find(|panel| panel.attached(k))
        {
            self.edge
                .draw_tab(&mut panel.tab, self.options.edge_art.as_ref());
        }
        let Some((output, id)) = k.split_once('/') else {
            return;
        };
        if let Some(i) = self.edge.bar_arts.iter().position(|a| a.key == k) {
            self.draw_bar_art(i);
        }
        if let Some(i) = self
            .edge_surfaces
            .iter()
            .position(|s| s.output_name == output && s.kind == Kind::Lip(id.to_owned()))
        {
            self.draw_edge(i);
        }
    }
    fn lip_leave(&mut self, output: &str, lip: &Lip) {
        if let Some(control) = &self.options.control {
            control.external_panel_hover(&lip.opens, output, false);
        }
        let k = key(output, &lip.id);
        if self.edge.dwelling.as_deref() == Some(k.as_str()) {
            self.edge.dwelling = None;
            self.edge.dwell.cancel();
            self.edge.dwell_epoch = self.edge.dwell_epoch.wrapping_add(1);
        }
        if self.edge.hovered.as_deref() == Some(k.as_str()) {
            self.edge.hovered = None;
        }
        self.edge.gate.rearm(&k);
        self.tip_hide("leave", true);
        self.redraw_lip(&k);
        self.settle_edge_exit();
    }
    fn lip_click(&mut self, output: &str, lip: &Lip, wl_output: &wl_output::WlOutput) {
        if self.edge.chrome.external_source && !self.edge.chrome.click_to_open {
            return;
        }
        let k = key(output, &lip.id);
        self.tip_hide("press", false);
        if self.options.trace_state {
            println!(
                "EDGE_CLICK lip={k} active={} allowed={}",
                self.lip_active(wl_output, lip),
                self.lip_allowed(lip)
            );
        }
        self.edge.dwelling = None;
        self.edge.dwell.cancel();
        self.edge.dwell_epoch = self.edge.dwell_epoch.wrapping_add(1);
        if !self.lip_allowed(lip) {
            self.panel.hover_opened = None;
            return;
        }
        if let Some(control) = &self.options.control
            && control.external_panel_open(&lip.opens, output).is_some()
        {
            self.panel.hover_opened = None;
            control.external_panel_request(&lip.opens, output, true);
        } else {
            // B0518: the click toggles the panel that serves the lip's view, its app's group.
            self.in_view(Some(&lip.opens), true, |app| {
                app.panel.hover_opened = None;
                if app.lip_active(wl_output, lip) {
                    app.close_panel();
                } else if let Err(error) =
                    app.request_panel_at(Some(&lip.opens), Some(output), true, None)
                {
                    eprintln!("EDGE_OPEN_ERROR {error}");
                }
            });
        }
        self.redraw_lip(&k);
    }
    /// A hover-opened panel closes shortly after the pointer leaves both it and its lip.
    pub(super) fn settle_edge_exit(&mut self) {
        // B0518: from the top level, every hover-opened group settles its own exit too.
        if self.panel.pearl.is_none() {
            for id in self.groups_where(|panel| panel.hover_opened.is_some()) {
                self.in_slot(id, |app| app.settle_edge_exit());
            }
        }
        let Some(opened) = self.panel.hover_opened.clone() else {
            return;
        };
        let held = self.edge.hovered.as_deref() == Some(opened.as_str());
        let focused = self
            .panel
            .runtime
            .as_ref()
            .is_some_and(|r| r.surrounding_text().is_some() || !r.outside_dismiss());
        let enabled = self.panel.target && !self.panel.detached();
        if self.options.trace_state {
            println!(
                "EDGE_HOVER lip={held} body={} focused={focused} enabled={enabled}",
                self.panel.body_hovered
            );
        }
        let delay = exit_grace();
        if self.panel.exit.update(
            enabled,
            (held, self.panel.body_hovered),
            focused,
            Instant::now(),
            delay,
        ) {
            self.panel.hover_opened = None;
            self.close_panel();
            return;
        }
        let Some(deadline) = self.panel.exit.deadline() else {
            return;
        };
        // B0518: the timer finds its own panel (by epoch) and counts only while the deadline it
        // was armed for still stands, so another panel's hover never cancels it.
        let epoch = self.panel.epoch;
        let _ = self.loop_handle.insert_source(
            Timer::from_duration(deadline.saturating_duration_since(Instant::now())),
            move |_, _, app| {
                app.with_epoch(epoch, |app| {
                    let focused =
                        app.panel.runtime.as_ref().is_some_and(|r| {
                            r.surrounding_text().is_some() || !r.outside_dismiss()
                        });
                    if app.panel.exit.deadline() == Some(deadline)
                        && app.panel.exit.update(
                            app.panel.target
                                && app.panel.hover_opened.as_deref() == Some(opened.as_str())
                                && !app.panel.detached(),
                            (
                                app.edge.hovered.as_deref() == Some(opened.as_str()),
                                app.panel.body_hovered,
                            ),
                            focused,
                            Instant::now(),
                            delay,
                        )
                    {
                        app.panel.hover_opened = None;
                        app.close_panel();
                    }
                });
                TimeoutAction::Drop
            },
        );
    }
    /// A pointer press or key on the panel surface: a hover-opened panel stays until dismissed.
    pub(super) fn edge_panel_pin(&mut self) {
        if self.panel.hover_opened.is_some() {
            pin(&mut self.panel);
        }
    }
    /// The pointer entered or left a companion (panel) surface.
    pub(super) fn edge_panel_hover(&mut self, inside: bool) {
        if self.panel.detached() {
            return;
        }
        self.panel.body_hovered = inside;
        self.settle_edge_exit();
    }
    /// A panel opened or closed: lips redraw their active state; a panel dismissed under a
    /// resting pointer must not reopen until the pointer leaves.
    pub(super) fn edges_panel_changed(&mut self, closed: bool) {
        if !closed {
            self.tip_hide("open", false);
        }
        // A pearl or guide starting in its slot sees no resident tab: redrawing lips there would
        // show the resident's free pill beside its attached tab. A docked group resets its own
        // hover here and redraws the lips from the top level (`groups_changed`).
        if self.options.control.is_none() || self.panel.detached() {
            return;
        }
        if closed {
            self.panel.exit = Default::default();
            self.panel.body_hovered = false;
            self.panel.hover_opened = None;
            if let Some(k) = self.edge.hovered.clone() {
                self.edge.gate.dismiss(&k);
            }
            self.edge.dwelling = None;
            self.edge.dwell.cancel();
            self.edge.dwell_epoch = self.edge.dwell_epoch.wrapping_add(1);
        }
        if !self.panel.docked() {
            self.redraw_lips();
        }
    }
    /// Pointer events on a lip strip surface or on the panel's tab. Returns false for any other
    /// surface. The tab is the lip: hovering it holds the panel open, clicking it closes it.
    pub(super) fn edge_pointer(&mut self, event: &PointerEvent) -> bool {
        let mut on_tab = false;
        let mut anchor = false;
        let (lip, output, wl_output) = if let Some(tab) = self
            .panel
            .tab
            .as_mut()
            .filter(|tab| tab.surface == event.surface)
        {
            on_tab = true;
            let was = tab.hovered;
            tab.hovered = tab_hovered(tab.hovered, &event.kind);
            anchor = was != tab.hovered;

            let (lip, wl_output) = (tab.lip.clone(), tab.output.clone());
            (lip, self.output_id(&wl_output), wl_output)
        } else {
            let Some(i) = self
                .edge_surfaces
                .iter()
                .position(|s| s.layer.wl_surface() == &event.surface)
            else {
                return false;
            };
            let s = &self.edge_surfaces[i];
            let Kind::Lip(id) = s.kind.clone() else {
                return true;
            };
            let (output, wl_output) = (s.output_name.clone(), s.output.clone());
            let Some(lip) = self.lip_named(&id) else {
                return true;
            };
            (lip, output, wl_output)
        };
        // The tab is part of the panel's hover region: a panel session that closes on leave (a child
        // process's hover-opened panel, whose lip lives in another process) sees the anchor held.
        if anchor {
            self.panel_ui(UiEvent::PanelHover {
                opened: None,
                anchor: self.edge.anchor(&self.panel),
            });
        }
        let button = lip_button(on_tab, self.lip_active(&wl_output, &lip));
        match event.kind {
            PointerEventKind::Enter { serial } => {
                self.cursor_enter_serial = serial;
                if let Some(device) = &self.cursor_device {
                    if cursor_shape_due(&mut self.cursor_sent, serial, lip_shape(button)) {
                        device.set_shape(serial, lip_shape(button));
                    }
                    self.edge.strip_button = button;
                }
                self.lip_approach(&output, &lip, Some(&wl_output));
            }
            PointerEventKind::Motion { .. } => {
                self.lip_approach(&output, &lip, Some(&wl_output));
            }
            PointerEventKind::Leave { .. } => self.lip_leave(&output, &lip),
            PointerEventKind::Press { button: 0x110, .. } if button => {
                self.lip_click(&output, &lip, &wl_output)
            }
            _ => {}
        }
        true
    }
    /// A free strip's cursor follows its panel opening or closing under a resting pointer.
    /// Sent only when the wanted shape changes, so per-frame redraws cost nothing.
    fn refresh_strip_cursor(&mut self) {
        let (Some(device), Some(k)) = (&self.cursor_device, self.edge.hovered.as_deref()) else {
            return;
        };
        let Some((output, id)) = k.split_once('/') else {
            return;
        };
        let (Some(lip), Some(wl_output)) = (
            self.lip_named(id),
            self.edge_surfaces
                .iter()
                .find(|s| s.output_name == output && s.kind == Kind::Lip(id.to_owned()))
                .map(|s| s.output.clone()),
        ) else {
            return;
        };
        let on_tab = self.panel.tab.as_ref().is_some_and(|t| t.hovered);
        let button = lip_button(on_tab, self.lip_active(&wl_output, &lip));
        if self.cursor_enter_serial != 0 && button != self.edge.strip_button {
            let (serial, shape) = (self.cursor_enter_serial, lip_shape(button));
            if cursor_shape_due(&mut self.cursor_sent, serial, shape) {
                device.set_shape(serial, shape);
            }
            self.edge.strip_button = button;
        }
    }
    /// A press on a dismiss catcher that lies over an open panel's free strip (the catcher's holes
    /// are skipped when the host disallows edge hover): not a button, so it neither closes nor
    /// lets the resting pointer's dwell reopen the panel.
    pub(super) fn dismiss_press_on_open_strip(
        &mut self,
        wl_output: &wl_output::WlOutput,
        position: (f64, f64),
    ) -> bool {
        let output = self.output_id(wl_output);
        let Some((w, h)) = self.output.info(wl_output).and_then(|i| i.logical_size) else {
            return false;
        };
        let hit = self.edge.chrome.lips.iter().find(|l| {
            !self.bar_hosts(l)
                && l.contains((w as f32, h as f32), position.0 as f32, position.1 as f32)
        });
        let Some(lip) = hit.cloned() else {
            return false;
        };
        if !self.lip_active(wl_output, &lip) {
            return false;
        }
        self.edge.gate.dismiss(&key(&output, &lip.id));
        true
    }
    /// Pointer events on the bar surface: a bar-hosted lip counts only where the bar has
    /// no control of its own under the pointer.
    pub(super) fn edge_bar_pointer(&mut self, bar: usize, event: &PointerEvent) {
        // B0586: a bar that hosts no lip returns before it copies its output's name and info.
        if !self.edge.chrome.lips.iter().any(|l| self.bar_hosts(l))
            || self.options.control.is_none()
        {
            return;
        }
        if !self.edge.chrome.maps_lip_surfaces()
            && !matches!(event.kind, PointerEventKind::Press { button: 0x110, .. })
        {
            return;
        }
        let s = &self.surfaces[bar];
        let (output, wl_output) = (s.output_name.clone(), s.output.clone());
        let Some((w, h)) = self
            .output
            .info(&s.output)
            .and_then(|i| i.logical_size)
            .filter(|(w, h)| *w > 0 && *h > 0)
        else {
            return;
        };
        // Surface coordinates to output coordinates for the bar's edge.
        let origin = match self.options.edge {
            Edge::Top | Edge::Left => (0., 0.),
            Edge::Bottom => (0., h as f32 - s.height as f32),
            Edge::Right => (w as f32 - s.width as f32, 0.),
        };
        let (x, y) = (
            event.position.0 as f32 + origin.0,
            event.position.1 as f32 + origin.1,
        );
        let lips: Vec<Lip> = self
            .edge
            .chrome
            .lips
            .iter()
            .filter(|l| self.bar_hosts(l))
            .cloned()
            .collect();
        for lip in lips {
            let k = key(&output, &lip.id);
            let free = !matches!(event.kind, PointerEventKind::Leave { .. })
                && lip.contains((w as f32, h as f32), x, y)
                && self.bar_cursor_is_default(&output, event);
            if free {
                match event.kind {
                    PointerEventKind::Press { button: 0x110, .. } => {
                        self.lip_click(&output, &lip, &wl_output)
                    }
                    _ => self.lip_approach(&output, &lip, Some(&wl_output)),
                }
            } else if self.edge.hovered.as_deref() == Some(k.as_str()) {
                self.lip_leave(&output, &lip);
            }
        }
    }
    fn bar_cursor_is_default(&self, output: &str, event: &PointerEvent) -> bool {
        let source = if self.options.primary_factory.is_some() {
            self.output_sessions
                .get(output)
                .and_then(|s| s.source.as_ref())
        } else {
            self.runtime.as_ref()
        };
        source.is_none_or(|r| {
            r.allows_edge_hover(
                event.position.0 as f32 - self.bar_offset(output).0,
                event.position.1 as f32 - self.bar_offset(output).1,
            )
        })
    }
    fn bar_offset(&self, output: &str) -> (f32, f32) {
        self.surfaces
            .iter()
            .find(|s| !s.companion && s.output_name == output)
            .map_or((0., 0.), |s| s.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct HoverSpy(std::sync::Mutex<Vec<(String, String, bool)>>);
    impl ShellControl for HoverSpy {
        fn watch(&self, _: Box<dyn Fn() + Send + Sync>) {}
        fn external_panel_hover(&self, view: &str, output: &str, inside: bool) {
            self.0
                .lock()
                .unwrap()
                .push((view.into(), output.into(), inside));
        }
    }

    #[derive(Default)]
    struct ExternalPanelSpy(std::sync::Mutex<Vec<(String, String, bool)>>);
    impl ShellControl for ExternalPanelSpy {
        fn watch(&self, _: Box<dyn Fn() + Send + Sync>) {}
        fn external_panel_open(&self, _: &str, _: &str) -> Option<bool> {
            Some(false)
        }
        fn external_panel_request(&self, view: &str, output: &str, toggle: bool) {
            self.0
                .lock()
                .unwrap()
                .push((view.into(), output.into(), toggle));
        }
    }

    #[test]
    fn reserved_strips_reserve_their_side_only() {
        let left = strip_geometry(Edge::Left, 10);
        assert_eq!(left.anchor, Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM);
        assert_eq!(
            (left.size, left.exclusive, left.input),
            ((10, 0), 10, false)
        );
        let bottom = strip_geometry(Edge::Bottom, 12);
        assert_eq!(bottom.anchor, Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        assert_eq!((bottom.size, bottom.exclusive), ((0, 12), 12));
    }
    #[test]
    fn lip_strips_sit_on_the_lip_rectangle_and_ignore_other_exclusive_zones() {
        let lip = |edge, length, thickness| Lip {
            id: "l".into(),
            edge,
            length,
            thickness,
            opens: "p".into(),
        };
        let left = lip_geometry(&lip(Edge::Left, 144., 10.), (1920, 1200));
        assert_eq!(left.anchor, Anchor::LEFT | Anchor::TOP);
        assert_eq!((left.size, left.margin), ((10, 144), [528, 0, 0, 0]));
        assert!(left.input && left.exclusive == -1);
        let right = lip_geometry(&lip(Edge::Right, 144., 10.), (1920, 1200));
        assert_eq!(right.anchor, Anchor::RIGHT | Anchor::TOP);
        assert_eq!((right.size, right.margin), ((10, 144), [528, 0, 0, 0]));
        let top = lip_geometry(&lip(Edge::Top, 208., 10.), (1920, 1200));
        assert_eq!(top.anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!((top.size, top.margin), ((208, 10), [0, 0, 0, 856]));
        // Odd output sizes round to whole pixels and never produce a zero-sized strip.
        let odd = lip_geometry(&lip(Edge::Left, 0., 0.), (1919, 1081));
        assert_eq!(odd.size, (1, 1));
    }
    #[test]
    fn docked_tab_input_is_the_exposed_side_band() {
        let lip = |edge, thickness| Lip {
            id: "l".into(),
            edge,
            length: 208.,
            thickness,
            opens: "p".into(),
        };
        let mut chrome = EdgeChrome::default();
        let top = lip(Edge::Top, 50.);
        assert_eq!(chrome.docked_input_band(&top), Rect::new(0., 0., 208., 50.));
        chrome.docked_input_depth.insert("l".into(), 32.);
        // A top tab sits at the body's bottom edge: its exposed side is its bottom.
        assert_eq!(
            chrome.docked_input_band(&top),
            Rect::new(0., 18., 208., 32.)
        );
        assert_eq!(
            chrome.docked_input_band(&lip(Edge::Bottom, 50.)),
            Rect::new(0., 0., 208., 32.)
        );
        assert_eq!(
            chrome.docked_input_band(&lip(Edge::Right, 50.)),
            Rect::new(0., 0., 32., 208.)
        );
        assert_eq!(
            chrome.docked_input_band(&lip(Edge::Left, 50.)),
            Rect::new(18., 0., 32., 208.)
        );
        // Deeper than the lip clamps; side lips (10 px) are unchanged.
        assert_eq!(chrome.docked_input_band(&lip(Edge::Right, 10.)).w, 10.);
    }
    #[test]
    fn input_exclusions_match_rounded_layer_placement() {
        let lip = |edge, length, thickness| Lip {
            id: "test".into(),
            opens: "panel".into(),
            edge,
            length,
            thickness,
        };
        let chrome = EdgeChrome {
            lips: vec![lip(Edge::Right, 144., 10.6), lip(Edge::Left, 144., 10.6)],
            ..Default::default()
        };
        assert_eq!(
            chrome.input_regions((1920, 1200)),
            vec![
                Rect::new(1909., 528., 11., 144.),
                Rect::new(0., 528., 11., 144.)
            ]
        );
    }

    #[test]
    fn external_edge_source_leaves_lip_hit_testing_to_the_host() {
        let chrome = EdgeChrome {
            lips: vec![Lip {
                id: "assistant".into(),
                edge: Edge::Left,
                length: 144.,
                thickness: 10.,
                opens: "assistant".into(),
            }],
            external_source: true,
            ..Default::default()
        };
        assert!(!chrome.maps_lip_surfaces());
        assert!(chrome.input_regions((1920, 1200)).is_empty());

        let internal = EdgeChrome {
            external_source: false,
            ..chrome.clone()
        };
        assert!(internal.maps_lip_surfaces());
        assert_eq!(internal.input_regions((1920, 1200)).len(), 1);

        let click_only = EdgeChrome {
            click_to_open: true,
            ..chrome
        };
        assert!(click_only.maps_lip_surfaces());
        assert_eq!(click_only.input_regions((1920, 1200)).len(), 1);
    }

    #[test]
    fn native_hover_keeps_visual_lips_but_removes_every_input_region() {
        let lip = Lip {
            id: "left".into(),
            edge: Edge::Left,
            length: 144.,
            thickness: 10.,
            opens: "panel".into(),
        };
        let chrome = EdgeChrome {
            lips: vec![lip.clone()],
            external_source: true,
            ..Default::default()
        };
        let geometry = chrome.lip_surface_geometry(&lip, (1920, 1200));
        assert!(!geometry.input);
        assert_eq!(geometry.size, (10, 144));
        assert!(chrome.input_regions((1920, 1200)).is_empty());
        let click = EdgeChrome {
            click_to_open: true,
            ..chrome
        };
        assert!(click.lip_surface_geometry(&lip, (1920, 1200)).input);
        assert_eq!(click.input_regions((1920, 1200)).len(), 1);
    }

    #[test]
    fn native_cues_map_enter_motion_trigger_and_leave_without_local_dwell() {
        let chrome = EdgeChrome {
            external_source: true,
            lips: vec![Lip {
                id: "left".into(),
                edge: Edge::Left,
                length: 144.,
                thickness: 10.,
                opens: "panel".into(),
            }],
            ..Default::default()
        };
        let cue = |phase, y, progress| ExternalEdgeCue {
            output: "DP-1".into(),
            edge: Edge::Left,
            position: (4., y),
            progress,
            phase,
        };
        let approach = cue(ExternalEdgePhase::Approach, 600., 0.);
        let hover = cue(ExternalEdgePhase::Hover, 600., 0.5);
        let trigger = cue(ExternalEdgePhase::Triggered, 600., 1.);
        assert_eq!(
            external_cue_lip(&chrome, &approach, (1920, 1200))
                .unwrap()
                .id,
            "left"
        );
        assert_eq!(
            external_cue_lip(&chrome, &hover, (1920, 1200)).unwrap().id,
            "left"
        );
        assert!(!external_cue_fires(approach.phase, true, false));
        assert!(
            !external_cue_fires(hover.phase, false, false),
            "progress alone cannot open"
        );
        assert!(external_cue_fires(trigger.phase, false, false));
        let outside = cue(ExternalEdgePhase::Hover, 100., 0.7);
        assert!(external_cue_lip(&chrome, &outside, (1920, 1200)).is_none());
        let left = cue(ExternalEdgePhase::Left, 600., 0.);
        assert!(external_cue_lip(&chrome, &left, (1920, 1200)).is_none());
        assert!(!external_cue_fires(ExternalEdgePhase::Left, false, true));

        let mut tracker = ExternalCueTracker::default();
        let first = tracker.update(&approach, Some("DP-1/left".into()));
        assert_eq!(first.entered.as_deref(), Some("DP-1/left"));
        assert!(!first.fires);
        assert_eq!(
            tracker.progress.as_ref().map(|(_, progress)| *progress),
            Some(0.)
        );
        let moving = tracker.update(&hover, Some("DP-1/left".into()));
        assert!(moving.entered.is_none() && !moving.fires);
        assert_eq!(
            tracker.progress.as_ref().map(|(_, progress)| *progress),
            Some(0.5)
        );
        let fired = tracker.update(&trigger, Some("DP-1/left".into()));
        assert!(fired.fires);
        assert_eq!(tracker.latched, Some(("DP-1".into(), Edge::Left)));
        let full = cue(ExternalEdgePhase::Hover, 600., 1.);
        assert!(!tracker.update(&full, Some("DP-1/left".into())).fires);
        assert_eq!(
            tracker.progress.as_ref().map(|(_, progress)| *progress),
            Some(0.)
        );
        let out = cue(ExternalEdgePhase::Hover, 100., 1.);
        assert_eq!(
            tracker.update(&out, None).left.as_deref(),
            Some("DP-1/left")
        );
        let reentered = tracker.update(&full, Some("DP-1/other".into()));
        assert_eq!(reentered.entered.as_deref(), Some("DP-1/other"));
        assert!(
            reentered.fires,
            "latched dwell applies to a lip reached later on the cue band"
        );
        assert!(
            !tracker.update(&full, Some("DP-1/other".into())).fires,
            "one trigger per lip entry"
        );
        assert_eq!(tracker.close().as_deref(), Some("DP-1/other"));
        assert!(
            tracker.hovered.is_none() && tracker.progress.is_none() && tracker.latched.is_none()
        );
        let left = cue(ExternalEdgePhase::Left, 100., 0.);
        assert!(
            tracker.update(&left, None).left.is_none(),
            "EOF already released the active hover"
        );
        assert!(tracker.latched.is_none());
    }

    #[test]
    fn externally_owned_panel_request_does_not_claim_local_hover_close_ownership() {
        let control = ExternalPanelSpy::default();
        let lip = Lip {
            id: "assistant".into(),
            edge: Edge::Left,
            length: 144.,
            thickness: 10.,
            opens: "assistant".into(),
        };
        assert!(request_external_panel(&control, &lip, "DP-1"));
        assert_eq!(
            *control.0.lock().unwrap(),
            [("assistant".into(), "DP-1".into(), false)]
        );
    }

    #[test]
    fn external_cue_channel_delivers_messages_and_reports_sender_eof() {
        let (sender, channel) = ExternalEdgeCueChannel::channel();
        let receiver = channel.take_receiver().expect("single channel receiver");
        let cue = ExternalEdgeCue {
            output: "DP-1".into(),
            edge: Edge::Top,
            position: (120., 4.),
            progress: 0.25,
            phase: ExternalEdgePhase::Hover,
        };
        sender.send(cue.clone()).unwrap();
        assert_eq!(receiver.try_recv().unwrap(), cue);
        drop(sender);
        assert!(
            receiver.try_recv().is_err(),
            "sender drop closes the cue stream"
        );
    }

    #[test]
    fn external_source_takeover_cancels_pending_hover_and_cue_state() {
        let mut edge = EdgeState::default();
        edge.hovered = Some("DP-1/assistant".into());
        edge.dwelling = edge.hovered.clone();
        edge.dwell.start(350, false);
        edge.dwell_epoch = 7;
        edge.cue_epoch = 9;
        edge.cue_fade = 0.8;

        assert_eq!(
            cancel_for_external_source(&mut edge).as_deref(),
            Some("DP-1/assistant")
        );
        assert!(!edge.dwell.waiting());
        assert_eq!(edge.dwelling, None);
        assert_eq!(edge.hovered, None);
        assert_eq!(edge.dwell_epoch, 8);
        assert_eq!(edge.cue_epoch, 10);
        assert_eq!(edge.cue_fade, 0.);
        let control = HoverSpy::default();
        release_external_hover(
            &control,
            Some((
                "DP-1".into(),
                Lip {
                    id: "assistant".into(),
                    edge: Edge::Left,
                    length: 144.,
                    thickness: 10.,
                    opens: "assistant".into(),
                },
            )),
        );
        assert_eq!(
            *control.0.lock().unwrap(),
            [("assistant".into(), "DP-1".into(), false)]
        );
    }

    #[test]
    fn completed_hover_cue_hides_immediately_and_invalidates_its_fade_timer() {
        let mut edge = EdgeState {
            cue_fade: 0.75,
            cue_epoch: 41,
            ..Default::default()
        };
        complete_edge_cue(&mut edge);
        assert_eq!(edge.cue_fade, 0.);
        assert_eq!(edge.cue_epoch, 42);
    }

    #[test]
    fn pending_open_holds_the_completed_dwell_instead_of_the_rest_bar() {
        let mut tracker = ExternalCueTracker::default();
        let cue = |phase, progress| ExternalEdgeCue {
            output: "DP-1".into(),
            edge: Edge::Left,
            phase,
            position: (0., 10.),
            progress,
        };
        let k = "DP-1/l".to_string();
        tracker.update(&cue(ExternalEdgePhase::Approach, 1.), Some(k.clone()));
        tracker.update(&cue(ExternalEdgePhase::Triggered, 1.), Some(k.clone()));
        let raw = tracker.progress.as_ref().unwrap().1;
        assert_eq!(raw, 0., "fired cue drops to 0 before the panel is active");
        assert_eq!(drawn_progress(Some(&k), &k, raw), 1., "pending open holds");
        tracker.close();
        assert_eq!(drawn_progress(Some(&k), &k, 0.), 1., "cue close keeps it");
        assert_eq!(drawn_progress(None, &k, 0.), 0., "no open: rest");
        assert_eq!(drawn_progress(Some("DP-1/other"), &k, 0.), 0.);
    }

    #[test]
    fn free_strip_is_a_button_only_while_its_panel_is_closed() {
        assert!(lip_button(false, false));
        assert!(!lip_button(false, true));
        assert!(lip_button(true, true) && lip_button(true, false));
        assert_eq!(lip_shape(false), wp_cursor_shape_device_v1::Shape::Default);
        assert_eq!(lip_shape(true), wp_cursor_shape_device_v1::Shape::Pointer);
    }
    #[test]
    fn tab_lips_dock_but_never_get_a_surface_or_input() {
        let lip = |id: &str, edge| Lip {
            id: id.into(),
            edge,
            length: 144.,
            thickness: 10.,
            opens: "chat".into(),
        };
        let chrome = EdgeChrome {
            tab_lips: vec![lip("assistant", Edge::Left)],
            ..Default::default()
        };
        assert!(chrome.input_regions((1920, 1080)).is_empty());
        assert_eq!(
            chrome.tab_lip_for("chat", Edge::Left).unwrap().id,
            "assistant"
        );
        assert!(chrome.tab_lip_for("chat", Edge::Right).is_none());
        assert!(chrome.tab_lip_for("other", Edge::Left).is_none());
        let own = EdgeChrome {
            lips: vec![lip("own", Edge::Left)],
            ..chrome
        };
        assert_eq!(own.tab_lip_for("chat", Edge::Left).unwrap().id, "own");
    }
    #[test]
    fn bar_art_origin_places_the_lip_box_inside_the_bar_surface() {
        let output = (1920, 1080);
        let top = Lip {
            id: "top".into(),
            edge: Edge::Top,
            length: 208.,
            thickness: 50.,
            opens: "peek".into(),
        };
        let r = top.rect((1920., 1080.));
        let o = bar_origin(Edge::Top, output, 40.);
        assert_eq!((r.x - o.0, r.y - o.1), (856., 0.));
        assert_eq!(bar_origin(Edge::Bottom, output, 40.), (0., 1040.));
        assert_eq!(bar_origin(Edge::Right, output, 40.), (1880., 0.));
    }
    /// Rapid open/close sequences across two processes, one 8 ms frame at a time: the parent's free
    /// pill and the child's docked tab are never both visible once the tab has left the lip.
    #[test]
    fn rapid_toggles_never_show_the_parent_pill_beside_the_child_tab() {
        const FRAME: u32 = 8;
        const IPC: u32 = 3; // child -> parent report latency, under one frame
        const CLOSE: u32 = 180;
        // (open at, close at, reopen at): Esc right away, mid-open, at rest; reopen mid-close.
        for (open, close, reopen) in [
            (0, 0, None),
            (0, 50, None),
            (0, 150, None),
            (0, 300, None),
            (0, 100, Some(160)),
        ] {
            // The child: visible from the open request until its close starts; its tab attaches on
            // its first panel frame and goes when a close runs to its end without a reopen.
            let child_open = |t: u32| t >= open && (t < close || reopen.is_some_and(|r| t >= r));
            let tab = |t: u32| {
                t >= open + FRAME && (reopen.is_some() || t < close.max(open + FRAME) + CLOSE)
            };
            for t in (0..close + CLOSE + 100).step_by(FRAME as usize) {
                // The parent sees each child report IPC ms late; it attaches no tab of its own.
                let seen = t.saturating_sub(IPC);
                let pill = !lip_docked(child_open(seen) && t >= IPC, false, tab(seen) && t >= IPC);
                // The tab's first frame sits on the lip itself (the hand-over), so one place.
                let tab_away = tab(t) && t > open + FRAME;
                assert!(
                    !(pill && tab_away),
                    "open {open} close {close} reopen {reopen:?}: two pills at {t} ms"
                );
            }
        }
        // A local panel: its own attached tab keeps the free lip at rest, open or closing.
        assert!(lip_docked(false, true, false));
        assert!(!lip_docked(false, false, false));
    }
    #[test]
    fn an_external_panel_closing_under_its_hovered_lip_gates_the_dwell() {
        let k = "DP-1/assistant";
        assert_eq!(
            external_closed(Some(k), Some((k, false))).as_deref(),
            Some(k)
        );
        // Still open, closed after the pointer left, or never seen open: no gate.
        assert_eq!(external_closed(Some(k), Some((k, true))), None);
        assert_eq!(external_closed(Some(k), None), None);
        assert_eq!(external_closed(None, Some((k, false))), None);
        assert_eq!(
            external_closed(Some(k), Some(("DP-1/controls", false))),
            None
        );
    }
    #[test]
    fn tab_glow_follows_only_the_tab_surface_pointer() {
        let (enter, leave) = (
            PointerEventKind::Enter { serial: 0 },
            PointerEventKind::Leave { serial: 0 },
        );
        assert!(tab_hovered(false, &enter));
        assert!(tab_hovered(false, &PointerEventKind::Motion { time: 0 }));
        assert!(!tab_hovered(true, &leave));
        let press = PointerEventKind::Press {
            time: 0,
            button: 0x110,
            serial: 0,
        };
        assert!(tab_hovered(true, &press) && !tab_hovered(false, &press));
        // The strip's hover (`edge.hovered`) never reaches `draw_tab`: it reads `tab.hovered` only.
    }

    #[test]
    fn opening_expiry_redraws_a_pending_open_and_ignores_stale() {
        assert!(opening_expired(3, 3, true), "pending");
        assert!(!opening_expired(2, 3, true), "stale epoch");
        assert!(!opening_expired(3, 3, false), "already cleared");
    }

    /// B0556: the tab sits inside the posed body, flush with its inner edge, at the lip's place along
    /// the edge, for every anchor edge, whatever the body's depth (open, closing, mid-slide).
    #[test]
    fn tab_sits_inside_the_posed_body_inner_edge_on_every_anchor() {
        let output = (1920., 1200.);
        let lip = |edge| Lip {
            id: "l".into(),
            edge,
            length: 144.,
            thickness: 10.,
            opens: "p".into(),
        };
        let inside = |tab: Rect, body: Rect| {
            tab.x >= body.x
                && tab.y >= body.y
                && tab.x + tab.w <= body.x + body.w
                && tab.y + tab.h <= body.y + body.h
        };
        // A 400 x 1200 right dock, 32 px shadow margin inside; revealed (cut) or slid (moved) by p.
        let right = lip(Edge::Right);
        let rest = right.rect(output);
        let origin = surface_origin(
            Anchor::RIGHT | Anchor::TOP,
            [0; 4],
            (432, 1264),
            (1920, 1200),
        );
        assert_eq!(origin, (1488, 0));
        for p in [0.1, 0.3, 1.] {
            let reveal = Rect::new(32. + 400. * (1. - p), 32., 400. * p, 1200.);
            let slid = Rect::new(32. + 400. * (1. - p), 32., 400., 1200.);
            for body in [reveal, slid] {
                let tab = tab_rect(Edge::Right, body, rest, origin);
                assert_eq!(tab, Rect::new(body.x, 528., 10., 144.), "right p={p}");
                assert!(inside(tab, body), "right p={p}");
            }
        }
        let left = lip(Edge::Left);
        let body = Rect::new(32., 32., 400. * 0.5, 1200.);
        let tab = tab_rect(Edge::Left, body, left.rect(output), (-32, 0));
        assert_eq!(tab, Rect::new(222., 528., 10., 144.));
        assert!(inside(tab, body));
        let top = lip(Edge::Top);
        let body = Rect::new(32., 32., 600., 300. * 0.25);
        // A top panel centred by the compositor (anchor TOP only).
        let origin = surface_origin(Anchor::TOP, [0; 4], (664, 364), (1920, 1200));
        assert_eq!(origin, (628, 0));
        let tab = tab_rect(Edge::Top, body, top.rect(output), origin);
        assert_eq!(tab, Rect::new(1920. / 2. - 72. - 628., 97., 144., 10.));
        assert!(inside(tab, body));
        let bottom = lip(Edge::Bottom);
        let body = Rect::new(32., 32. + 300. * 0.5, 1000., 150.);
        let origin = surface_origin(
            Anchor::BOTTOM | Anchor::LEFT,
            [0, 0, 0, 100],
            (664, 364),
            (1920, 1200),
        );
        assert_eq!(origin, (100, 836));
        let tab = tab_rect(Edge::Bottom, body, bottom.rect(output), origin);
        assert_eq!(tab, Rect::new(888. - 100., 182., 144., 10.));
        assert!(inside(tab, body));
    }

    /// B0556: on every edge, inset or flush, revealed or slid, open and close alike (the pose is a
    /// pure function of progress), the tab shows only when it lies wholly inside the visible body and
    /// inside the screen: never over the desktop, never ahead of the body; and where it first shows
    /// on a flush body it is exactly the free lip's box (the pill hands over with no step).
    #[test]
    fn the_tab_shows_only_inside_the_visible_body_on_every_edge() {
        let output = (1920., 1200.);
        for (slide_distance, thickness) in [None, Some(400.), Some(32.)]
            .into_iter()
            .flat_map(|d| [(d, 10.), (d, 50.)])
        {
            for inset in [0., 10., 24.] {
                for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
                    let lip = Lip {
                        id: "l".into(),
                        edge,
                        length: 144.,
                        thickness,
                        opens: "p".into(),
                    };
                    let rest = lip.rect(output);
                    // Surface at the output origin; body 400 deep, `inset` in from the screen edge.
                    let full = match edge {
                        Edge::Left => Rect::new(inset, 0., 400., 1200.),
                        Edge::Right => Rect::new(1920. - inset - 400., 0., 400., 1200.),
                        Edge::Top => Rect::new(0., inset, 1920., 400.),
                        Edge::Bottom => Rect::new(0., 1200. - inset - 400., 1920., 400.),
                    };
                    let out = match edge {
                        Edge::Left => (-1., 0.),
                        Edge::Right => (1., 0.),
                        Edge::Top => (0., -1.),
                        Edge::Bottom => (0., 1.),
                    };
                    let posed = |p: f32| match slide_distance {
                        Some(d) => full.translated(out.0 * d * (1. - p), out.1 * d * (1. - p)),
                        None => {
                            let (cx, cy) = (full.w * (1. - p), full.h * (1. - p));
                            match edge {
                                Edge::Left => Rect::new(full.x, full.y, full.w * p, full.h),
                                Edge::Right => Rect::new(full.x + cx, full.y, full.w * p, full.h),
                                Edge::Top => Rect::new(full.x, full.y, full.w, full.h * p),
                                Edge::Bottom => Rect::new(full.x, full.y + cy, full.w, full.h * p),
                            }
                        }
                    };
                    let tag =
                        format!("{edge:?} inset={inset} slide={slide_distance:?} t={thickness}");
                    // Open and close sample the same poses; 0.4 px steps cross every threshold.
                    for i in 0..=1000 {
                        let body = posed(i as f32 / 1000.);
                        let tab = tab_rect(edge, body, rest, (0, 0));
                        let shows = tab_in_body(edge, tab, body, rest, (0, 0));
                        let body_in = body.intersect(Rect::new(0., 0., 1920., 1200.));
                        let fits = |r: Rect, b: Rect| {
                            r.x >= b.x - 1e-3
                                && r.y >= b.y - 1e-3
                                && r.x + r.w <= b.x + b.w + 1e-3
                                && r.y + r.h <= b.y + b.h + 1e-3
                        };
                        assert_eq!(shows, fits(tab, body_in), "{tag} i={i}: {tab:?} {body:?}");
                    }
                    // A body that does not span the lip (a short panel off its centre) never shows it.
                    for span in [100., 560.] {
                        for i in 0..=100 {
                            let b = posed(i as f32 / 100.);
                            let b = match edge {
                                Edge::Left | Edge::Right => Rect { h: span, ..b },
                                _ => Rect { w: span, ..b },
                            };
                            let tab = tab_rect(edge, b, rest, (0, 0));
                            assert!(
                                !tab_in_body(edge, tab, b, rest, (0, 0)),
                                "{tag} span={span}"
                            );
                        }
                    }
                    if inset == 0. && slide_distance.is_none_or(|d| d >= 400.) {
                        // The first showing pose on a flush body, revealed or slid in whole, is the pill's box.
                        let first = (0..=1000)
                            .map(|i| posed(i as f32 / 1000.))
                            .map(|b| (b, tab_rect(edge, b, rest, (0, 0))))
                            .find(|(b, t)| tab_in_body(edge, *t, *b, rest, (0, 0)))
                            .unwrap();
                        let (dx, dy) = ((first.1.x - rest.x).abs(), (first.1.y - rest.y).abs());
                        assert!(dx.max(dy) <= 0.5, "{tag}: step {dx} {dy}");
                    }
                }
            }
        }
    }

    #[test]
    fn docked_free_lip_draws_its_rest_box_active_and_never_hovered() {
        let lip = Lip {
            id: "right".into(),
            edge: Edge::Right,
            length: 144.,
            thickness: 10.,
            opens: "side".into(),
        };
        let state = LipState {
            hovered: true,
            progress: 1.,
            ..LipState::default()
        };
        // The art only answers for the docked rest state.
        let art: EdgeArt = Arc::new(|_, _, s| {
            (s.active && s.attach == 0. && s.progress == 0. && !s.hovered)
                .then(|| Arc::from(&b"<svg/>"[..]))
        });
        assert!(free_lip_art(true, Some(&art), &lip, (10, 144), state).is_some());
        assert!(free_lip_art(false, Some(&art), &lip, (10, 144), state).is_none());
    }
    #[test]
    fn the_lip_hands_over_to_its_tab_with_the_body_first_move_and_back_with_its_last() {
        // Draws of a lip-docked panel: (panel open, body progress, the draw commits). A draw poses the
        // tab (`pose_tab`); only a committed one runs `lip_tab_handover`, whose redraw request moves
        // the lip in the same dispatch. An open or close request also redraws the lips.
        let draws = [
            (true, None, true), // a prepared first frame: committed, not posed
            (true, Some(0.), true),
            (true, Some(0.01), false), // returns before its commit
            (true, Some(0.02), true),
            (true, Some(0.6), true),
            (false, Some(0.4), true), // a close cut short by a reopen
            (true, Some(0.5), true),
            (false, Some(0.03), true),
            (false, Some(0.), false),
            (false, Some(0.), true),
        ];
        let lip = |h: &Handover, open| !lip_docked(free_active(open, h.held()), h.shown, false);
        let (mut h, mut was_open, mut pill) = (Handover::default(), false, true);
        let mut log = Vec::new();
        for (open, p, commits) in draws {
            if open != was_open {
                if open {
                    h.request();
                }
                (was_open, pill) = (open, lip(&h, open));
                assert!(pill != h.shown, "request: pill {pill}, tab {}", h.shown);
            }
            if let Some(p) = p {
                h.pose(tab_shows(p), false);
            }
            if commits && h.commit(p) {
                pill = lip(&h, open);
            }
            assert!(
                pill != h.shown,
                "{open} {p:?} {commits}: pill {pill}, tab {}",
                h.shown
            );
            log.push(pill);
        }
        // The tab comes (and the pill goes) with the commit of the body's first move, past the
        // uncommitted draw; the pill comes back with the close's progress-0 commit.
        assert_eq!(log.iter().position(|pill| !pill), Some(3));
        assert_eq!(log.iter().rposition(|pill| !pill), Some(8));
    }
    #[test]
    fn a_tab_waits_for_the_body_to_cover_it() {
        // B0529/B0556: a right-edge lip (rest box at x 1906, 16 x 150) and a panel surface at x 1400;
        // the body's outer edge is the screen edge (surface x 522).
        let rest = Rect::new(1906., 465., 16., 150.);
        let origin = (1400, 0);
        let shows = |w: f32| {
            let body = Rect::new(522. - w, 20., w, 600.);
            let tab = tab_rect(Edge::Right, body, rest, origin);
            tab_in_body(Edge::Right, tab, body, rest, origin)
        };
        assert!(!shows(0.), "closed");
        assert!(!shows(0.2), "a sub-pixel pose shows no column");
        assert!(!shows(15.9), "the body is narrower than the tab");
        assert!(shows(16.) && shows(400.));
        // The handover: a frame the body does not cover keeps the pill; the tab comes with the first
        // covering one and goes with the close's last, before its progress reaches 0.
        let mut h = Handover::default();
        h.request();
        h.pose(false, false);
        assert!(!h.commit(Some(0.0004)) && h.held() && !h.shown);
        h.pose(true, false);
        assert!(h.commit(Some(0.002)) && !h.held() && h.shown);
        h.pose(false, false);
        assert!(
            h.commit(Some(0.0003)) && !h.shown,
            "the tab goes with the last column"
        );
    }
    #[test]
    fn a_tab_with_unchanged_art_still_commits_when_it_moves() {
        // B0557: one pill for any attach above 0, so a riding tab's art never changes; only its
        // commit moves it (the rig's control centre tab sat at its first pose, x 1891, all open).
        let placed = Some((472, 345));
        assert!(tab_moved(placed, (474, 345)), "a new place commits");
        assert!(!tab_moved(placed, (472, 345)), "the same place does not");
        assert!(tab_moved(None, (472, 345)), "never committed");
    }
    #[test]
    fn a_lip_whose_tab_never_shows_rests_once_its_panel_moved() {
        // `lip_tab_prepare` bailed, `posed_body` was None, or the scene docks on another edge.
        let mut h = Handover::default();
        h.request();
        assert!(h.fresh() && h.held());
        assert!(!h.commit(None), "a prepared first frame does not move");
        assert!(
            !h.fresh() && h.held(),
            "the open kick stops; the pill holds"
        );
        assert!(!h.commit(Some(0.)));
        assert!(h.commit(Some(0.05)), "the first move redraws the lip");
        assert!(!h.held() && !h.shown);
        assert!(lip_docked(free_active(true, h.held()), h.shown, false));
        assert!(!h.commit(Some(0.3)), "once per open");
        h.request();
        assert!(h.fresh() && h.held(), "a new open holds again");
    }
    #[test]
    fn bar_cue_is_off_while_the_tab_is_attached() {
        assert_eq!(cue_target(0.4, false), 1.);
        assert_eq!(cue_target(1., true), 0., "pending open held at 1");
        assert_eq!(cue_target(0., false), 0.);
    }
    #[test]
    fn tab_input_follows_the_lip_on_the_edge() {
        let lip = Lip {
            id: "t".into(),
            edge: Edge::Top,
            length: 144.,
            thickness: 50.,
            opens: "p".into(),
        };
        let mut chrome = EdgeChrome::default();
        assert!(chrome.lip_surface_geometry(&lip, (1920, 1200)).input);
        chrome.external_source = true;
        assert!(!chrome.lip_surface_geometry(&lip, (1920, 1200)).input);
        chrome.click_to_open = true;
        assert!(chrome.lip_surface_geometry(&lip, (1920, 1200)).input);
    }
    #[test]
    fn lip_state_default_is_the_free_rest_lip() {
        let state = LipState {
            progress: 0.5,
            ..Default::default()
        };
        assert_eq!(
            (state.active, state.attach, state.hovered),
            (false, 0., false)
        );
    }

    #[test]
    fn every_panel_gets_the_profile_exit_grace_and_reentry_cancels_the_close() {
        // Bar-hosted lips, popouts, peeks and docked panels share one delay (B0307).
        let grace = exit_grace();
        assert_eq!(grace, Duration::from_millis(150));
        let mut hover = bead_core::edge_hover::EdgeHover::default();
        let left = Instant::now();
        assert!(!hover.update(true, (false, false), false, left, grace));
        // Overshooting the inner edge for 100 ms and coming back cancels the pending close.
        assert!(!hover.update(
            true,
            (false, true),
            false,
            left + Duration::from_millis(100),
            grace
        ));
        assert!(hover.deadline().is_none());
        let again = left + Duration::from_secs(2);
        assert!(!hover.update(true, (false, false), false, again, grace));
        assert!(!hover.update(true, (false, false), false, again + grace / 2, grace));
        assert!(hover.update(true, (false, false), false, again + grace, grace));
    }

    #[test]
    fn pinning_clears_hover_ownership_and_its_pending_exit() {
        let mut panel = PanelState::empty(0, None, None);
        panel.hover_opened = Some("DP-1/l".into());
        panel
            .exit
            .update(true, (false, false), false, Instant::now(), exit_grace());
        assert!(panel.exit.deadline().is_some());
        pin(&mut panel);
        assert_eq!(
            panel.hover_opened, None,
            "closes only on Escape, lip or outside"
        );
        assert!(
            panel.exit.deadline().is_none(),
            "a pending exit timer is stale"
        );
    }

    #[test]
    fn external_edge_positions_select_the_matching_lip() {
        let chrome = EdgeChrome {
            external_source: true,
            lips: vec![
                Lip {
                    id: "assistant".into(),
                    edge: Edge::Left,
                    length: 100.,
                    thickness: 10.,
                    opens: "assistant".into(),
                },
                Lip {
                    id: "status".into(),
                    edge: Edge::Left,
                    length: 200.,
                    thickness: 10.,
                    opens: "status".into(),
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            chrome
                .lip_at(Edge::Left, (1000, 800), (4., 320.))
                .map(|lip| lip.id.as_str()),
            Some("status")
        );
        assert_eq!(chrome.lip_at(Edge::Left, (1000, 800), (4., 100.)), None);
        assert_eq!(chrome.lip_at(Edge::Right, (1000, 800), (4., 350.)), None);
    }

    fn tip_lip(edge: Edge) -> Lip {
        Lip {
            id: "ai".into(),
            edge,
            length: 100.,
            thickness: 12.,
            opens: "ai".into(),
        }
    }
    #[test]
    fn tip_shows_only_when_hovered_unpressed_closed_and_offered() {
        assert_eq!(tip_block(true, false, false, true), None);
        assert_eq!(tip_block(false, false, false, true), Some("leave"));
        assert_eq!(tip_block(true, true, false, true), Some("press"));
        assert_eq!(tip_block(true, false, true, true), Some("open"));
        assert_eq!(tip_block(true, false, false, false), Some("chrome"));
    }
    #[test]
    fn tip_callback_runs_again_and_none_hides() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let offer = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (c, o) = (calls.clone(), offer.clone());
        let tip: EdgeTip = Arc::new(move |_| {
            c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            o.load(std::sync::atomic::Ordering::SeqCst)
                .then(|| Scene::empty(80., 40.))
        });
        let lip = tip_lip(Edge::Left);
        assert!(tip_resolve(&tip, &lip, true, false, false).is_ok());
        assert!(tip_resolve(&tip, &lip, true, false, false).is_ok());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        offer.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            tip_resolve(&tip, &lip, true, false, false).err(),
            Some("chrome")
        );
        // A blocked tip never asks the host.
        assert_eq!(
            tip_resolve(&tip, &lip, true, true, false).err(),
            Some("press")
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
    #[test]
    fn tip_placement_centres_on_the_lip_and_clamps_to_the_output() {
        let out = (1000, 600);
        let (anchor, margin) = tip_placement(&tip_lip(Edge::Left), out, (120, 40));
        assert_eq!(
            (anchor, margin),
            (Anchor::LEFT | Anchor::TOP, [280, 0, 0, 0])
        );
        let (anchor, margin) = tip_placement(&tip_lip(Edge::Right), out, (120, 40));
        assert_eq!(
            (anchor, margin),
            (Anchor::RIGHT | Anchor::TOP, [280, 0, 0, 0])
        );
        let (anchor, margin) = tip_placement(&tip_lip(Edge::Top), out, (120, 40));
        assert_eq!(
            (anchor, margin),
            (Anchor::TOP | Anchor::LEFT, [0, 0, 0, 440])
        );
        // Taller than the output at one end: clamped inside.
        let mut lip = tip_lip(Edge::Left);
        lip.length = 600.;
        assert_eq!(tip_placement(&lip, out, (120, 700)).1, [0, 0, 0, 0]);
        let mut lip = tip_lip(Edge::Top);
        lip.length = 1000.;
        assert_eq!(tip_placement(&lip, out, (400, 40)).1, [0, 0, 0, 300]);
        lip.length = 100.;
        assert_eq!(tip_placement(&lip, (300, 600), (400, 40)).1, [0, 0, 0, 0]);
    }
    #[test]
    fn tip_leave_before_the_delay_cancels_the_pending_show() {
        let mut edge = EdgeState::default();
        let epoch = edge.tip_arm();
        assert!(edge.tip_current(epoch));
        edge.tip_cancel();
        assert!(!edge.tip_current(epoch));
        assert_eq!(TIP_DELAY, Duration::from_millis(400));
    }
    #[test]
    fn tip_fades_over_120_ms_and_jumps_under_reduced_motion() {
        let step = 0.04 / TIP_FADE_S;
        let mut fade = 0.;
        let mut frames = 0;
        while fade < 1. {
            fade = tip_fade(fade, 1., step, false);
            frames += 1;
        }
        assert!((3..=4).contains(&frames));
        assert_eq!(tip_fade(0.5, 0., step, false), 0.5 - step);
        assert_eq!(tip_fade(0.1, 0., step, false), 0.);
        assert_eq!(tip_fade(0., 1., 0., true), 1.);
        assert_eq!(tip_fade(1., 0., 0., true), 0.);
    }
}
