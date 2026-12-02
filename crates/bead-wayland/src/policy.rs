// SPDX-License-Identifier: MIT
//! Per-surface CPU-first / warm GPU / idle CPU lifecycle.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreparedFrameKey {
    pub generation: u64,
    pub ui_serial: u64,
    pub size: (u32, u32),
    pub scale120: u32,
}

pub(crate) fn prepared_frame_ready(
    configured: bool,
    placed: bool,
    snapshot: Option<PreparedFrameKey>,
    current: PreparedFrameKey,
) -> bool {
    configured && placed && snapshot == Some(current)
}

/// A fractional-scale relayout holds the draw only while its source can still deliver the frame (B0472).
pub(crate) fn scale_hold(pending: bool, in_flight: bool, baked: bool) -> bool {
    pending && in_flight && !baked
}

/// Run native preparation only for an accepted drag press on the docked panel.
pub(crate) fn prepare_native_for_drag_press<T>(
    accepted_press: bool,
    docked_source: bool,
    prepare: impl FnOnce() -> T,
) -> Option<T> {
    (accepted_press && docked_source).then(prepare)
}

/// Keep hidden xdg preparation exclusively for compositors without the native
/// layer-promotion extension.
pub(crate) fn prepare_legacy_native_for_drag_press<T>(
    promotion_available: bool,
    accepted_press: bool,
    docked_source: bool,
    prepare: impl FnOnce() -> T,
) -> Option<T> {
    (!promotion_available)
        .then(|| prepare_native_for_drag_press(accepted_press, docked_source, prepare))
        .flatten()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeDetachPath {
    Compositor,
    LegacyXdg,
    NotReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandPromotion {
    Immediate,
    FirstConfiguredBuffer,
    LegacyXdg,
}

pub(crate) fn command_promotion(global_available: bool, source_ready: bool) -> CommandPromotion {
    match (global_available, source_ready) {
        (true, true) => CommandPromotion::Immediate,
        (true, false) => CommandPromotion::FirstConfiguredBuffer,
        (false, _) => CommandPromotion::LegacyXdg,
    }
}

pub(crate) fn native_detach_path(global_available: bool, source_ready: bool) -> NativeDetachPath {
    match (global_available, source_ready) {
        (true, true) => NativeDetachPath::Compositor,
        (true, false) => NativeDetachPath::NotReady,
        (false, _) => NativeDetachPath::LegacyXdg,
    }
}

pub(crate) fn panel_viewport_from_output(
    output_logical_size: Option<(i32, i32)>,
    configured_surface: (u32, u32),
) -> (u32, u32) {
    output_logical_size
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map(|(width, height)| (width as u32, height as u32))
        .unwrap_or(configured_surface)
}
/// An initial native frame is hidden until the latest complete geometry was
/// placed. Replies for superseded rectangles cannot uncover an older pose.
#[derive(Default)]
pub(crate) struct Handoff {
    requested: Option<bead_core::pearl::Rect>,
    placed: bool,
}
impl Handoff {
    pub fn request(&mut self, rect: bead_core::pearl::Rect) -> bool {
        if self.requested == Some(rect) {
            return false;
        }
        self.requested = Some(rect);
        self.placed = false;
        true
    }
    pub fn accepts(&self, rect: bead_core::pearl::Rect) -> bool {
        self.requested == Some(rect)
    }
    pub fn placed(&mut self, rect: bead_core::pearl::Rect) {
        if self.accepts(rect) {
            self.placed = true;
        }
    }
    pub fn can_draw(&self) -> bool {
        self.placed
    }
    pub fn finish_frame(&mut self, committed: bool) -> bool {
        if !committed || !self.placed {
            return false;
        }
        self.placed = false;
        true
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::{PreparedFrameKey, prepared_frame_ready};

    #[test]
    fn panel_open_close_without_drag_creates_zero_toplevels() {
        use super::prepare_legacy_native_for_drag_press;
        use std::cell::Cell;

        let creations = Cell::new(0);
        let prepare = || creations.set(creations.get() + 1);

        for _ in 0..20 {
            assert_eq!(
                prepare_legacy_native_for_drag_press(false, false, true, prepare),
                None
            );
        }
        assert_eq!(
            creations.get(),
            0,
            "opening and closing without dragging cannot create a toplevel"
        );
        assert_eq!(
            prepare_legacy_native_for_drag_press(false, true, false, prepare),
            None,
            "a pearl press cannot reserve a second native target"
        );
        assert_eq!(creations.get(), 0);
        assert_eq!(
            prepare_legacy_native_for_drag_press(false, true, true, prepare),
            Some(())
        );
        assert_eq!(creations.get(), 1, "a valid docked drag may prewarm once");
        assert_eq!(
            prepare_legacy_native_for_drag_press(true, true, true, prepare),
            None
        );
        assert_eq!(
            creations.get(),
            1,
            "native promotion never allocates a hidden target"
        );
    }

    #[test]
    fn native_detach_uses_global_and_rejects_unready_compositor_source() {
        use super::{NativeDetachPath, native_detach_path};
        assert_eq!(native_detach_path(true, true), NativeDetachPath::Compositor);
        assert_eq!(native_detach_path(true, false), NativeDetachPath::NotReady);
        assert_eq!(
            native_detach_path(false, false),
            NativeDetachPath::LegacyXdg
        );
    }

    #[test]
    fn command_pearl_defers_on_compositor_and_uses_legacy_only_without_global() {
        use super::{CommandPromotion, command_promotion};
        assert_eq!(
            command_promotion(true, false),
            CommandPromotion::FirstConfiguredBuffer
        );
        assert_eq!(command_promotion(true, true), CommandPromotion::Immediate);
        assert_eq!(command_promotion(false, false), CommandPromotion::LegacyXdg);
    }

    #[test]
    fn panel_layout_viewport_uses_output_dimensions_independent_of_root_extents() {
        use super::panel_viewport_from_output;
        let configured = (1164, 632);
        assert_eq!(
            panel_viewport_from_output(Some((720, 900)), configured),
            (720, 900)
        );
        assert_eq!(panel_viewport_from_output(None, configured), configured);
    }

    #[test]
    fn prewarm_requires_current_placement_configuration_and_snapshot() {
        let current = PreparedFrameKey {
            generation: 3,
            ui_serial: 41,
            size: (1280, 720),
            scale120: 180,
        };
        assert!(!prepared_frame_ready(false, true, Some(current), current));
        assert!(!prepared_frame_ready(true, false, Some(current), current));
        assert!(!prepared_frame_ready(true, true, None, current));
        for stale in [
            PreparedFrameKey {
                generation: 2,
                ..current
            },
            PreparedFrameKey {
                ui_serial: 40,
                ..current
            },
            PreparedFrameKey {
                size: (640, 360),
                ..current
            },
            PreparedFrameKey {
                scale120: 120,
                ..current
            },
        ] {
            assert!(!prepared_frame_ready(true, true, Some(stale), current));
        }
        assert!(prepared_frame_ready(true, true, Some(current), current));
    }

    use super::*;
    use bead_core::pearl::Rect;
    #[test]
    fn content_waits_for_complete_final_geometry_and_stale_replies_do_not_uncover() {
        let mut gate = Handoff::default();
        let drop = Rect::new(410., 250., 1100., 590.);
        let previous = drop.translated(-100., -100.);
        assert!(
            !gate.can_draw(),
            "configure/transparent map cannot retire source"
        );
        assert!(
            !gate.finish_frame(true),
            "a transparent map keeps the cover"
        );
        assert!(gate.request(previous));
        assert!(gate.request(drop));
        gate.placed(previous);
        assert!(!gate.can_draw(), "stale persisted placement cannot uncover");
        assert!(
            !gate.request(drop),
            "configure repeats do not requeue placement"
        );
        assert!(!gate.can_draw(), "failed placement leaves source visible");
        gate.placed(drop);
        assert!(
            gate.can_draw(),
            "only the final content commit may retire source"
        );
        assert!(
            !gate.finish_frame(false),
            "busy buffers and failed draws keep the cover"
        );
        assert!(gate.can_draw());
        assert!(
            gate.finish_frame(true),
            "content commits before the source unmaps"
        );
        assert!(
            !gate.finish_frame(true),
            "late/duplicate frames cannot retire twice"
        );
    }
}
#[derive(Default)]
pub(crate) struct Policy {
    first: bool,
    warmed: bool,
    gpu: bool,
    last_active: f64,
}
impl Policy {
    pub fn needs_warmup(&self) -> bool {
        self.first && !self.warmed
    }
    pub fn frame(&mut self, now: f64, animated: bool) -> bool {
        if !self.first {
            self.first = true;
            return false;
        }
        if animated {
            self.touch(now);
        }
        if !self.gpu && (!self.warmed || animated) {
            self.warmed = true;
            self.gpu = true;
            self.touch(now);
            return true;
        }
        false
    }
    pub fn touch(&mut self, now: f64) {
        if self.gpu {
            self.last_active = now;
        }
    }
    pub fn remaining(&self, now: f64) -> f64 {
        (2. - (now - self.last_active)).max(0.001)
    }
    pub fn expire(&mut self, now: f64) -> bool {
        if self.gpu && now - self.last_active >= 2. {
            self.gpu = false;
            true
        } else {
            false
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_frame_idle_release_and_animated_reopen() {
        let mut p = Policy::default();
        assert!(!p.frame(0., false));
        assert!(p.needs_warmup());
        assert!(p.frame(0.01, false));
        assert!(!p.expire(1.));
        assert!(p.expire(2.02));
        assert!(!p.frame(3., false));
        assert!(p.frame(4., true));
        assert!(!p.frame(5., true));
        assert!(!p.expire(6.));
        assert!(p.expire(7.));
    }

    #[test]
    fn active_gpu_touch_defers_expiry_until_idle() {
        let mut p = Policy::default();
        assert!(!p.frame(0., false));
        assert!(p.frame(0.01, false));
        p.touch(1.99);
        assert!((p.remaining(1.99) - 2.).abs() < f64::EPSILON);
        assert!(!p.expire(3.98));
        assert!(p.expire(4.0));
    }
}

/// Each surface owns one live frame request. Parked callbacks become stale when
/// content reopens or its renderer changes; late replies must not grant a frame.
#[derive(Default)]
pub(crate) struct Callbacks {
    pub pending: bool,
    replacement_used: bool,
    epoch: u64,
}
impl Callbacks {
    pub fn request(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = true;
        self.replacement_used = false;
        self.epoch
    }
    /// Buffer ownership and callback credit are independent: fresh SHM buffers
    /// may commit while the existing callback remains the sole wakeup request.
    pub fn request_if_idle(&mut self) -> Option<u64> {
        if self.pending {
            None
        } else {
            Some(self.request())
        }
    }
    /// A buffer-less commit is never presented, so its callback is never done: on a surface
    /// without a buffer it would hold this credit, which the first GPU draw waits on (B0373).
    pub fn request_if_presentable(&mut self, has_buffer: bool) -> Option<u64> {
        if has_buffer {
            self.request_if_idle()
        } else {
            None
        }
    }
    pub fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = false;
        self.replacement_used = false;
    }
    pub fn accept(&mut self, epoch: u64) -> bool {
        if self.pending && epoch == self.epoch {
            self.pending = false;
            self.replacement_used = false;
            true
        } else {
            false
        }
    }
    pub fn can_replace_pending_ui(&self, ui_serial_changed: bool) -> bool {
        self.pending && !self.replacement_used && ui_serial_changed
    }
    pub fn mark_replacement_used(&mut self) -> bool {
        if !self.pending || self.replacement_used {
            return false;
        }
        self.replacement_used = true;
        true
    }
}
#[cfg(test)]
mod callback_tests {
    use super::*;
    #[test]
    fn pipelined_commits_keep_the_original_callback_valid() {
        let mut callbacks = Callbacks::default();
        let first = callbacks.request_if_idle().unwrap();
        assert_eq!(callbacks.request_if_idle(), None);
        assert!(callbacks.accept(first));
        assert!(!callbacks.accept(first));
        let next = callbacks.request_if_idle().unwrap();
        assert_ne!(first, next);
        assert!(!callbacks.accept(first));
        assert!(callbacks.accept(next));
    }
    #[test]
    fn a_source_request_never_takes_the_credit_of_a_surface_without_a_buffer() {
        let mut c = Callbacks::default();
        // B0373: the first content waits for GL, then a source deadline asks for a frame.
        assert_eq!(c.request_if_presentable(false), None);
        assert!(!c.pending, "the first draw has no callback to wait on");
        let first = c.request();
        assert_eq!(c.request_if_presentable(true), None, "one live request");
        assert!(c.accept(first));
        assert!(
            c.request_if_presentable(true).is_some(),
            "a drawn surface shares it"
        );
    }
    #[test]
    fn reopening_discards_parked_callback_and_never_grants_a_duplicate_frame() {
        let mut c = Callbacks::default();
        let parked = c.request();
        c.invalidate();
        let current = c.request();
        assert!(!c.accept(parked));
        assert!(c.pending);
        assert!(c.accept(current));
        assert!(!c.accept(current));
    }

    #[test]
    fn pending_callback_allows_one_new_ui_replacement_and_keeps_epoch_guards() {
        let mut callbacks = Callbacks::default();
        assert!(!callbacks.can_replace_pending_ui(true));
        let first = callbacks.request();
        assert!(!callbacks.can_replace_pending_ui(false));
        assert!(callbacks.can_replace_pending_ui(true));
        assert!(callbacks.mark_replacement_used());
        assert!(!callbacks.can_replace_pending_ui(true));
        assert!(!callbacks.accept(first.wrapping_add(1)));
        assert!(!callbacks.can_replace_pending_ui(true));
        assert!(callbacks.accept(first));

        let second = callbacks.request();
        assert!(callbacks.can_replace_pending_ui(true));
        assert!(!callbacks.accept(first));
        assert!(callbacks.can_replace_pending_ui(true));
        assert!(callbacks.accept(second));
    }
}
