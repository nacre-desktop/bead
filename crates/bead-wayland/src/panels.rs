// SPDX-License-Identifier: MIT
//! Static view configuration; only the selected factory creates a worker.
use crate::PanelSpec;
use smithay_client_toolkit::shell::wlr_layer::Anchor;
use std::collections::BTreeMap;

/// The layer anchor of a content-sized panel sliding in from `edge`.
pub(crate) fn content_anchor(edge: bead_core::Edge) -> Anchor {
    match edge {
        bead_core::Edge::Left => Anchor::LEFT | Anchor::TOP,
        bead_core::Edge::Right => Anchor::RIGHT | Anchor::TOP,
        bead_core::Edge::Top => Anchor::TOP,
        bead_core::Edge::Bottom => Anchor::BOTTOM,
    }
}

/// The layer size of a content-sized panel: its bounds plus the open slide offset.
pub(crate) fn content_extent(scene: &crate::Scene) -> (u32, u32) {
    let height = scene.bounds.y + scene.bounds.h + scene.slide.map_or(scene.offset.1, |s| s.open_y);
    (
        scene.bounds.w.ceil().max(1.) as u32,
        height.ceil().max(1.) as u32,
    )
}

/// B0412: a companion surface starts at its view's last open extent when known, else as today.
pub(crate) fn initial_extent(scene: &crate::Scene, open: Option<(u32, u32)>) -> (u32, u32) {
    open.unwrap_or_else(|| content_extent(scene))
}

/// B0412/B0413: the open extent a staged panel scene leaves for its view. An open scene records its
/// own; a closed one (a prepared view) fills an unknown only at its open pose: a slide's `open_y`, or
/// `-bounds.y`, the margin the presenter poses an open panel at. A slid-out offset never counts.
pub(crate) fn open_extent(scene: &crate::Scene, known: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let open = scene.motion.as_ref().is_none_or(|m| m.open);
    let at_open_pose = scene.slide.is_some() || scene.offset.1 == -scene.bounds.y;
    if open || (known.is_none() && at_open_pose) {
        Some(content_extent(scene))
    } else {
        known
    }
}

pub(crate) fn anchored_position(
    scene: &crate::Scene,
    anchor: crate::PanelAnchor,
    output: (i32, i32),
) -> (i32, i32) {
    use bead_core::Edge;
    let [bx, by, w, h] = crate::rendering::content_window_rect(scene).unwrap_or([
        0,
        0,
        scene.width as i32,
        scene.bounds.h as i32,
    ]);
    let r = anchor.rect;
    let (x, y) = match anchor.edge {
        Edge::Top => (r.x + (r.w - w as f32) / 2., r.y + r.h),
        Edge::Bottom => (r.x + (r.w - w as f32) / 2., r.y - h as f32),
        Edge::Left => (r.x + r.w, r.y + (r.h - h as f32) / 2.),
        Edge::Right => (r.x - w as f32, r.y + (r.h - h as f32) / 2.),
    };
    (
        x.clamp(0., (output.0 - w).max(0) as f32).round() as i32 - bx,
        y.clamp(0., (output.1 - h).max(0) as f32).round() as i32 - by,
    )
}

pub(crate) fn validate_center(center: Option<f32>) -> Result<(), String> {
    if center.is_some_and(|n| !n.is_finite() || n.abs() > 1_000_000.) {
        return Err("invalid panel center".into());
    }
    Ok(())
}
/// Speculative work must never destroy a mapped view, including its close
/// animation/presentation. An unused, unmapped worker may be replaced.
pub(crate) fn preparation_allowed(
    target_open: bool,
    mapped: bool,
    worker: bool,
    changed: bool,
) -> bool {
    !target_open && !mapped && (!worker || changed)
}

/// A requested center runs along the surface's own edge. Keep legacy placement
/// unchanged when no center is supplied; clamp a popout inside its output.
pub(crate) fn placement(
    edge: bead_core::Edge,
    center: Option<f32>,
    size: (u32, u32),
    available: Option<(i32, i32)>,
) -> (smithay_client_toolkit::shell::wlr_layer::Anchor, [i32; 4]) {
    use bead_core::Edge;
    use smithay_client_toolkit::shell::wlr_layer::Anchor;
    let anchor = match edge {
        Edge::Left => Anchor::LEFT | Anchor::TOP,
        Edge::Right => Anchor::RIGHT | Anchor::TOP,
        Edge::Top => Anchor::TOP,
        Edge::Bottom => Anchor::BOTTOM,
    };
    let Some(center) = center else {
        return (anchor, [70, 0, 0, 0]);
    };
    let horizontal = matches!(edge, Edge::Top | Edge::Bottom);
    let extent = if horizontal { size.0 } else { size.1 } as f32;
    let span = available.map(|(w, h)| if horizontal { w } else { h });
    let limit = span.map_or(1_000_000., |span| (span as f32 - extent).max(0.));
    let start = (center - extent / 2.).clamp(0., limit).round() as i32;
    match edge {
        Edge::Top => (Anchor::TOP | Anchor::LEFT, [70, 0, 0, start]),
        Edge::Bottom => (Anchor::BOTTOM | Anchor::LEFT, [0, 0, 70, start]),
        Edge::Left => (anchor, [start, 0, 0, 70]),
        Edge::Right => (anchor, [start, 70, 0, 0]),
    }
}

/// Keep a return surface at its final clipped extent for the whole motion.
/// Transparent padding may cross an output edge; it must not clamp the body
/// short of its dock and force a resize/jump on the terminal frame.
pub(crate) fn dock_geometry(
    body_offset: (i32, i32),
    extent: (u32, u32),
    output: (i32, i32),
    current: (f64, f64),
    target: (f64, f64),
) -> ((u32, u32), (i32, i32)) {
    let axis = |offset: i32, extent: u32, span: i32, current: f64, target: f64| {
        let target = target.round() as i32 - offset;
        let extent = (span - target).clamp(1, extent.max(1) as i32);
        let origin =
            (current.round() as i32 - offset).clamp(target.min(0), (span - extent).max(target));
        (extent as u32, origin)
    };
    let (width, x) = axis(body_offset.0, extent.0, output.0, current.0, target.0);
    let (height, y) = axis(body_offset.1, extent.1, output.1, current.1, target.1);
    ((width, height), (x, y))
}

#[derive(Clone)]
pub struct Panels {
    default: String,
    views: BTreeMap<String, PanelSpec>,
}
impl Panels {
    pub fn new(default: String, views: BTreeMap<String, PanelSpec>) -> Result<Self, String> {
        if views.is_empty() || views.len() > 64 || !views.contains_key(&default) {
            return Err("panel catalog needs a configured default and at most 64 views".into());
        }
        if views.keys().any(|name| {
            name.is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
        }) {
            return Err("invalid panel view name".into());
        }
        Ok(Self { default, views })
    }
    pub fn default_name(&self) -> &str {
        &self.default
    }
    pub(crate) fn resolve(&self, name: Option<&str>) -> Result<(&str, &PanelSpec), String> {
        let name = name.unwrap_or(&self.default);
        self.views
            .get_key_value(name)
            .map(|(name, spec)| (name.as_str(), spec))
            .ok_or_else(|| "panel view is not configured".into())
    }
}

/// B0194: one rule for the output a panel opens on. An explicit request wins; then the output
/// already routed for this event (the pointer's, for pointer-invoked opens); then the output
/// the compositor says has focus (keyboard and IPC); then the last output with pointer input.
/// Names that are not a current output are skipped.
pub(crate) fn invocation_output(
    known: &[String],
    requested: Option<&str>,
    routed: Option<&str>,
    focused: Option<&str>,
    pointer: Option<&str>,
) -> Option<String> {
    requested.map(str::to_owned).or_else(|| {
        [routed, focused, pointer]
            .into_iter()
            .flatten()
            .find(|name| known.iter().any(|k| k == name))
            .map(str::to_owned)
    })
}

/// B0194: which ready output a panel app opens on at start: the one it was started for; the first
/// when that one is absent and every output is known; none (retry on the next output event)
/// while the wanted one may still be announced.
pub(crate) fn app_start_output(
    ready: &[Option<&str>],
    wanted: Option<&str>,
    all_known: bool,
) -> Option<usize> {
    match wanted.and_then(|w| ready.iter().position(|n| *n == Some(w))) {
        Some(at) => Some(at),
        None if wanted.is_some() && !all_known => None,
        None => (!ready.is_empty()).then_some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn padded_return_reaches_the_dock_without_a_clamped_plateau_or_final_resize() {
        // Bottom/right docks clip the trailing shadow. Top/left docks allow
        // negative margins for the leading shadow, with no body-size change.
        for (from, target) in [
            ((410., 560.), (410., 600.)),
            ((410., 50.), (410., 10.)),
            ((750., 300.), (810., 300.)),
            ((50., 300.), (10., 300.)),
        ] {
            let mut previous = None;
            let final_geometry = dock_geometry((32, 32), (1164, 654), (1920, 1200), target, target);
            for step in 0..=10 {
                let t = step as f64 / 10.;
                let current = (
                    from.0 + (target.0 - from.0) * t,
                    from.1 + (target.1 - from.1) * t,
                );
                let (extent, origin) =
                    dock_geometry((32, 32), (1164, 654), (1920, 1200), current, target);
                assert_eq!(
                    extent, final_geometry.0,
                    "extent must stay fixed throughout return"
                );
                assert_eq!(
                    origin,
                    (current.0.round() as i32 - 32, current.1.round() as i32 - 32)
                );
                if let Some(previous) = previous {
                    assert_ne!(
                        origin, previous,
                        "return cannot stall before the terminal pose"
                    );
                }
                previous = Some(origin);
            }
            assert_eq!(
                final_geometry.1,
                (target.0 as i32 - 32, target.1 as i32 - 32)
            );
        }
    }

    #[test]
    fn a_new_surface_prefers_the_open_extent_and_else_keeps_todays_content_extent() {
        // The launcher's retained closed scene: 654 open, slid out by 590.
        let mut closed = bead_render::Scene::empty(1164., 654.);
        closed.offset.1 = 590.;
        assert_eq!(content_extent(&closed), (1164, 1244));
        assert_eq!(initial_extent(&closed, Some((1164, 654))), (1164, 654));
        assert_eq!(
            initial_extent(&closed, None),
            (1164, 1244),
            "unknown: as today"
        );
    }

    fn panel_motion(open: bool, slide_distance: Option<f32>) -> bead_render::Motion {
        bead_render::Motion {
            id: "panel".into(),
            open,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Bottom,
            slide_distance,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        }
    }

    #[test]
    fn a_closed_scene_at_its_open_pose_records_its_open_scenes_extent() {
        // B0413: a prepared view's staged closed scene carries the layout's margin offset.
        let mut open = bead_render::Scene {
            offset: (32., 32.),
            bounds: bead_render::Rect::new(-32., -32., 544., 1084.),
            ..bead_render::Scene::empty(480., 1020.)
        };
        open.motion = Some(panel_motion(true, Some(480.)));
        let mut closed = open.clone();
        closed.motion = Some(panel_motion(false, Some(480.)));
        assert_eq!(open_extent(&open, None), Some((544, 1084)));
        assert_eq!(open_extent(&closed, None), open_extent(&open, None));
        // A slide names the open pose whatever the offset holds.
        closed.offset.1 = 32. + 480.;
        assert_eq!(open_extent(&closed, None), None, "slid out");
        closed.slide = Some(bead_render::Slide {
            closed_y: 32. + 480.,
            open_y: 32.,
            period_seconds: 2.,
        });
        assert_eq!(open_extent(&closed, None), Some((544, 1084)));
        // An open record is never replaced by a closed one; an open one always records.
        assert_eq!(open_extent(&closed, Some((9, 9))), Some((9, 9)));
        assert_eq!(open_extent(&open, Some((9, 9))), Some((544, 1084)));
    }

    #[test]
    fn a_closed_launcher_like_scene_slid_out_records_nothing() {
        let mut closed = bead_render::Scene::empty(1164., 654.);
        closed.offset.1 = 590.;
        closed.motion = Some(panel_motion(false, Some(590.)));
        assert_eq!(open_extent(&closed, None), None);
        assert_eq!(open_extent(&closed, Some((1164, 654))), Some((1164, 654)));
    }

    #[test]
    fn panels_open_on_the_invoking_output_of_two() {
        let known = ["eDP-1".to_owned(), "DP-1".to_owned()];
        let pick = |req, routed, focus, ptr| invocation_output(&known, req, routed, focus, ptr);
        // Keyboard/IPC: the compositor-focused output, whichever it is.
        assert_eq!(
            pick(None, None, Some("DP-1"), Some("eDP-1")).as_deref(),
            Some("DP-1")
        );
        assert_eq!(
            pick(None, None, Some("eDP-1"), Some("DP-1")).as_deref(),
            Some("eDP-1")
        );
        // Pointer: the output already routed from the pointer's surface.
        assert_eq!(
            pick(None, Some("DP-1"), Some("eDP-1"), None).as_deref(),
            Some("DP-1")
        );
        // Explicit request wins; unknown names are skipped; nothing known gives None.
        assert_eq!(
            pick(Some("eDP-1"), Some("DP-1"), None, None).as_deref(),
            Some("eDP-1")
        );
        assert_eq!(
            pick(None, None, Some("HDMI-9"), Some("DP-1")).as_deref(),
            Some("DP-1")
        );
        assert_eq!(pick(None, None, None, None), None);
    }

    #[test]
    fn a_panel_app_starts_on_the_output_it_was_started_for() {
        let two = [Some("eDP-1"), Some("DP-1")];
        assert_eq!(app_start_output(&two, Some("DP-1"), true), Some(1));
        assert_eq!(app_start_output(&two, Some("eDP-1"), true), Some(0));
        assert_eq!(app_start_output(&two, None, true), Some(0));
        // DP-1 not announced yet: wait; once everything is known, fall back to the first.
        assert_eq!(app_start_output(&two[..1], Some("DP-1"), false), None);
        assert_eq!(app_start_output(&two[..1], Some("DP-1"), true), Some(0));
        assert_eq!(app_start_output(&[], None, true), None);
    }

    #[test]
    fn hover_preserves_a_closing_surface_but_can_replace_unused_preparation() {
        assert!(
            !preparation_allowed(false, true, true, true),
            "Closing sound must present before calendar hover can retire it"
        );
        assert!(!preparation_allowed(true, true, true, true));
        assert!(!preparation_allowed(false, false, true, false));
        assert!(preparation_allowed(false, false, true, true));
        assert!(preparation_allowed(false, false, false, true));
    }
    #[test]
    fn popout_centers_follow_each_edge_and_stay_inside_the_output() {
        use bead_core::Edge;
        use smithay_client_toolkit::shell::wlr_layer::Anchor;
        for (edge, anchor, margins) in [
            (Edge::Top, Anchor::TOP | Anchor::LEFT, [70, 0, 0, 800]),
            (Edge::Bottom, Anchor::BOTTOM | Anchor::LEFT, [0, 0, 70, 800]),
            (Edge::Left, Anchor::LEFT | Anchor::TOP, [780, 0, 0, 70]),
            (Edge::Right, Anchor::RIGHT | Anchor::TOP, [780, 70, 0, 0]),
        ] {
            assert_eq!(
                placement(edge, Some(960.), (320, 240), Some((1920, 1020))),
                (anchor, margins)
            );
        }
        assert_eq!(
            placement(Edge::Top, Some(10.), (320, 240), Some((1920, 1020))).1[3],
            0
        );
        assert_eq!(
            placement(Edge::Top, Some(1910.), (320, 240), Some((1920, 1020))).1[3],
            1600
        );
        assert_eq!(
            placement(Edge::Top, Some(960.), (320, 240), Some((200, 1020))).1[3],
            0
        );
        assert_eq!(
            placement(Edge::Top, None, (320, 240), None),
            (Anchor::TOP, [70, 0, 0, 0])
        );
        for n in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1_000_001.] {
            assert!(validate_center(Some(n)).is_err());
        }
        assert!(validate_center(Some(-20.)).is_ok());
    }
    fn spec(calls: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> PanelSpec {
        PanelSpec {
            position: None,
            engages_decorations: false,
            overlay: false,
            retain_when_closed: false,
            passive: false,
            keyboard_focus: true,
            text_focus_only: false,
            initial_open: false,
            factory: std::sync::Arc::new(move |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err("factory should stay cold in catalog checks".into())
            }),
            fallback: bead_render::Scene::empty(1., 1.),
            fallback_factory: None,
            renderer: bead_render::RendererKind::Cpu,
            app: None,
            window: None,
        }
    }
    #[test]
    fn overlay_fullscreen_coverage_is_per_view_and_keeps_factories_cold() {
        use smithay_client_toolkit::shell::wlr_layer::Layer;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let catalog = crate::overlay::Overlays::new(BTreeMap::from([
            ("cards".into(), spec(calls.clone())),
            ("level".into(), spec(calls.clone())),
        ]))
        .unwrap();
        assert_eq!(catalog.layer("cards"), Layer::Overlay);
        let catalog = catalog.with_fullscreen_covered(&["cards".into()]).unwrap();
        assert_eq!(catalog.layer("cards"), Layer::Top);
        assert_eq!(catalog.layer("level"), Layer::Overlay);
        assert!(
            catalog
                .with_fullscreen_covered(&["missing".into()])
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn named_lookup_keeps_factories_cold_and_rejects_unknown_views() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let panels = Panels::new(
            "launcher".into(),
            BTreeMap::from([
                ("launcher".into(), spec(calls.clone())),
                ("calendar".into(), spec(calls.clone())),
            ]),
        )
        .unwrap();
        assert_eq!(panels.resolve(None).unwrap().0, "launcher");
        assert_eq!(panels.resolve(Some("calendar")).unwrap().0, "calendar");
        assert!(panels.resolve(Some("unconfigured")).is_err());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "configuration must not start workers"
        );
        assert_eq!(panels.resolve(None).unwrap().0, "launcher");
    }
    #[test]
    fn configuration_bounds_and_default_are_checked_before_use() {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for name in ["", "../calendar", "Calendar", "space name"] {
            assert!(
                Panels::new(
                    name.into(),
                    BTreeMap::from([(name.into(), spec(calls.clone()))])
                )
                .is_err()
            );
        }
        assert!(Panels::new("missing".into(), BTreeMap::new()).is_err());
        assert!(
            Panels::new(
                "missing".into(),
                BTreeMap::from([("calendar".into(), spec(calls.clone()))])
            )
            .is_err()
        );
        let catalog = |n: usize| {
            (0..n)
                .map(|i| (format!("view-{i}"), spec(calls.clone())))
                .collect()
        };
        assert!(Panels::new("view-0".into(), catalog(64)).is_ok());
        let error = Panels::new("view-0".into(), catalog(65)).err().unwrap();
        assert!(error.contains("at most 64 views"), "{error}");
    }
}
