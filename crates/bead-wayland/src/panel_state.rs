// SPDX-License-Identifier: MIT
//! B0513: every per-panel field in one struct. `App.panel` holds the resident's, each pearl `Group`
//! a slot's, and a swap moves the whole struct, so no field can stay behind or leak to another panel.
//! The few panel-named fields left on `App` and `EdgeState` are process-wide; each says why.
use super::*;

pub(super) struct PanelState {
    pub(super) runtime: Option<Box<dyn SceneSource>>,
    pub(super) epoch: u64,
    pub(super) name: Option<String>,
    pub(super) center: Option<f32>,
    /// B0499b: the trigger (output rect, radius) of the panel's last open, for `reveal_from = "trigger"`.
    pub(super) origin: Option<(Rect, f32)>,
    pub(super) anchor: Option<PanelAnchor>,
    pub(super) canvas_owner: Option<u64>,
    pub(super) close_epoch: u64,
    pub(super) cover: Option<(u64, Vec<Surface>)>,
    pub(super) dock_transition: Option<pearls::DockTransition>,
    /// The panel's own scene has been committed at least once (no dark/empty first frame before).
    pub(super) ready: bool,
    pub(super) resuming: bool,
    /// B0405: the panel source's last staged visibility was a close.
    pub(super) close_heard: bool,
    /// B0412: the current view's last open content extent; None until it has shown content.
    pub(super) open_extent: Option<(u32, u32)>,
    /// B0451: the panel surface's last scale120 and its output, kept when the surface goes.
    pub(super) scale: Option<(wl_output::WlOutput, u32)>,
    /// A validated app snapshot can be shown while its live panel worker starts.
    pub(super) fallback_ready: bool,
    pub(super) reload_pending: bool,
    pub(super) target: bool,
    /// B0346: the open request being timed, until its first content frame is presented.
    pub(super) open: Option<protocols::PanelOpen>,
    pub(super) gpu_suspended: bool,
    #[cfg(feature = "native-gl")]
    pub(super) cpu_cached: bool,
    pub(super) snapshot_pending: bool,
    /// The shown view was offered by a service (see `UiEvent::CompanionOffer`).
    pub(super) ambient: bool,
    pub(super) output: Option<wl_output::WlOutput>,
    pub(super) ui_serial: u64,
    #[cfg(feature = "native-gl")]
    pub(super) gl_prewarm_error: Option<String>,
    pub(super) animations: bead_core::animation::Animations,
    /// Keep requesting compositor frame callbacks through a committed companion slide.
    pub(super) frame_until: Option<f64>,
    /// Last completed panel slide reported to the source; cleared when a new slide begins (B0456).
    pub(super) slide_reported: Option<bool>,
    pub(super) companion: Option<(Scene, Box<dyn Renderer>, RendererKind)>,
    pub(super) policy: policy::Policy,
    pub(super) dismiss: Option<panel::Dismiss>,
    /// The view's spec, and its passive companion scene and lazy-GL choice (taken from `Options`).
    pub(super) spec: Option<PanelSpec>,
    pub(super) option_companion: Option<(Scene, RendererKind)>,
    pub(super) lazy_gl: bool,
    pub(super) release_timer: bool,
    /// Set while a slot (a pearl, a guide or an app's docked group) is swapped in.
    pub(super) pearl: Option<pearls::Info>,
    pub(super) reserved_pearl_id: Option<u32>,
    pub(super) prewarm_attempted: bool,
    pub(super) promotion_pending: bool,
    /// The panel's lip tab: a subsurface of this panel, so it travels with it.
    pub(super) tab: Option<edges::LipTab>,
    /// B0517: the lip's hand-over to that tab, and whether this open has committed and moved.
    pub(super) handover: edges::Handover,
    /// The lip that opened this panel by hover (a click-opened panel stays open).
    pub(super) hover_opened: Option<String>,
    /// The hover-opened panel's exit grace (lip, body and focus).
    pub(super) exit: bead_core::edge_hover::EdgeHover,
    /// The pointer is on this panel's body.
    pub(super) body_hovered: bool,
    /// B0534: a window draws again once its source has answered this many transactions: the
    /// one that carries its new size and every one staged before it (`groups::gate_target`).
    pub(super) window_gate: Option<u64>,
    /// B0533: the output a restored window was remembered on, while it stands on another: the
    /// store keeps it, so the window goes home at the next start.
    pub(super) home: Option<String>,
}

impl PanelState {
    /// B0518: a pearl, a guide, a lifted card or (B0521) a window: off the frame. The resident and
    /// docked groups are not.
    pub(super) fn detached(&self) -> bool {
        self.pearl.is_some() && !self.docked()
    }
    /// B0518: an app's docked group, swapped in as a slot (B0521: or its layer on the way out).
    pub(super) fn docked(&self) -> bool {
        use pearls::Kind::{Docked, Retiring};
        (self.pearl).is_some_and(|info| matches!(info.kind, Docked | Retiring))
    }
    /// B0521: an app's group in its window form.
    pub(super) fn windowed(&self) -> bool {
        (self.pearl).is_some_and(|info| info.kind == pearls::Kind::Window)
    }
    /// B0521: a docked group a Super-drag lifted.
    pub(super) fn lifted(&self) -> bool {
        (self.pearl).is_some_and(|info| info.kind == pearls::Kind::Lifted)
    }
    /// B0521: an app's live group, in any form (a layer on its way out is not one).
    pub(super) fn grouped(&self) -> bool {
        use pearls::Kind::{Docked, Lifted, Window};
        (self.pearl).is_some_and(|info| matches!(info.kind, Docked | Window | Lifted))
    }
    /// B0550: a view selected here is announced as the resident's selection (`PanelSelected`)
    /// by no group in any form, nor a detach's leftover layer (B0518 kept out only docked ones
    /// and that layer). A pearl still announces.
    pub(super) fn announces_selection(&self) -> bool {
        !self.docked() && !self.grouped()
    }
    /// B0546: a new close token from the App-wide epoch sequence `seq`, so none repeats: a group
    /// reopened warm takes its old epoch in a new slot, where a count restarted at 0 matched the
    /// keep-alive and park timers of a close before it.
    pub(super) fn next_close(&mut self, seq: &mut u64) {
        *seq += 1;
        self.close_epoch = *seq;
    }
    /// No panel: the state the resident starts with, and a new slot before its panel starts.
    pub(super) fn empty(epoch: u64, name: Option<String>, spec: Option<PanelSpec>) -> Self {
        Self {
            runtime: None,
            epoch,
            name,
            center: None,
            origin: None,
            anchor: None,
            canvas_owner: None,
            close_epoch: 0,
            cover: None,
            dock_transition: None,
            ready: true,
            resuming: false,
            close_heard: false,
            open_extent: None,
            scale: None,
            fallback_ready: false,
            reload_pending: false,
            target: false,
            open: None,
            gpu_suspended: false,
            #[cfg(feature = "native-gl")]
            cpu_cached: false,
            snapshot_pending: false,
            ambient: false,
            output: None,
            ui_serial: 0,
            #[cfg(feature = "native-gl")]
            gl_prewarm_error: None,
            animations: Default::default(),
            frame_until: None,
            slide_reported: None,
            companion: None,
            policy: Default::default(),
            dismiss: None,
            spec,
            option_companion: None,
            lazy_gl: false,
            release_timer: false,
            pearl: None,
            reserved_pearl_id: None,
            prewarm_attempted: false,
            promotion_pending: false,
            tab: None,
            handover: Default::default(),
            hover_opened: None,
            exit: Default::default(),
            body_hovered: false,
            window_gate: None,
            home: None,
        }
    }
}
