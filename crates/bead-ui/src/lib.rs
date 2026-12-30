// SPDX-License-Identifier: MIT
//! Replaceable typed views and bounded Luau behavior over durable Rust state.
pub mod accessibility;
pub mod frontend;
mod generation;
mod graph;
mod graph_data;
mod graph_depth;
pub mod i18n;
pub mod input;
mod interaction;
pub mod layout;
mod local_range;
pub use local_range::LocalRangeFeedback;
pub mod markdown;
mod materialized;
pub mod plugins;
pub mod recovery;
pub mod schema;
pub mod script;
mod scroll_feedback;
pub mod scrollbar;
mod session;
pub mod status_pill;
pub mod text_style;
pub mod theme;
mod themed;
pub mod transcript;
#[cfg(test)]
mod transcript_tests;
mod watcher;
use bead_core::{Stores, Value};
use bead_render::{Palette, Primitive, Rect, Scene};
pub use generation::{Generation, UiPackage};
use serde::Deserialize;
pub use session::Session;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub message: String,
}
impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.file, self.line, self.column, self.message
        )
    }
}
impl std::error::Error for Diagnostic {}
impl Diagnostic {
    pub fn new(path: &Path, line: usize, column: usize, message: impl ToString) -> Self {
        Self {
            file: path.to_string_lossy().into_owned(),
            line,
            column,
            message: message.to_string(),
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    /// View-authored, inert host data; it never creates a pointer or keyboard target.
    #[serde(default)]
    pub metadata: Option<Value>,
    #[serde(skip)]
    pub source: Option<(PathBuf, usize, usize)>,
    pub draw: Primitive,
    #[serde(default)]
    pub bind: BTreeMap<String, String>,
    pub visible: Option<String>,
    pub action: Option<String>,
    #[serde(default)]
    pub activate_on_release: bool,
    #[serde(default = "default_true")]
    pub focus_on_pointer: bool,
    #[serde(default = "default_true")]
    pub focus_ring: bool,
    /// Transient numeric feedback, independent of an asynchronous action result.
    #[serde(default)]
    pub preview_key: String,
    #[serde(default)]
    pub preview_inset: f32,
    #[serde(default)]
    pub preview_value: f32,
    /// Authoritative value and acknowledgement tolerance for latched range feedback.
    #[serde(default)]
    pub preview_source: Option<f32>,
    #[serde(default)]
    pub preview_expected: Option<f32>,
    #[serde(default)]
    pub preview_tolerance: f32,
    /// Pointer argument evaluated by the view from its continuous local feedback.
    #[serde(default)]
    pub pointer_arg: Option<Value>,
    /// Allow this interactive region to participate in configured edge hover.
    #[serde(default)]
    pub edge_hover: bool,
    pub icon: Option<String>,
    pub input: Option<String>,
    pub scroll: Option<String>,
    /// B0329: deliver this node's scroll action whole +1/-1 steps.
    #[serde(default)]
    pub scroll_steps: Option<bead_render::ScrollSteps>,
    #[serde(default)]
    pub action_arg: Option<Value>,
    #[serde(default)]
    pub scroll_store: Option<String>,
    /// This node owns a scroll viewport; descendants only inherit its store.
    #[serde(skip)]
    pub scrollable: bool,
    /// Whether the owning scroll viewport displays the framework scrollbar.
    #[serde(skip)]
    pub scrollbar: bool,
    /// Content extent minus viewport, inherited by scrollable descendants.
    #[serde(skip)]
    pub scroll_limit: Option<f64>,
    /// B0419 U5a: that viewport moves along x (`axis="x"`), so it takes horizontal deltas.
    #[serde(skip)]
    pub scroll_horizontal: bool,
    /// B0419 U5a2: a viewport's `on_settle` action.
    #[serde(skip)]
    pub on_settle: Option<String>,
    /// B0419 U5a3: a viewport's `snap` pitch (0: none).
    #[serde(skip)]
    pub snap: f32,
    /// B0419 U5a3b: `motion` (seconds, curve) of a Scroll; None is the 125 ms cubic.
    #[serde(skip)]
    pub motion: Option<(f32, bead_core::animation::Curve)>,
    #[serde(default)]
    pub focusable: bool,
    #[serde(default)]
    pub multiline: bool,
    /// TextInput shows one bullet per character and never exposes its value.
    #[serde(default)]
    pub masked: bool,
    /// TextInput: the action Escape runs while it is focused, and its argument (B0488).
    #[serde(default)]
    pub on_cancel: Option<(String, Option<Value>)>,
    #[serde(default)]
    pub autofocus: bool,
    #[serde(default)]
    pub focus_border_width: f32,
    #[serde(default)]
    pub drag: bool,
    /// Opaque source data captured for pointer-driven surface transfers.
    #[serde(default)]
    pub drag_payload: Option<Value>,
    #[serde(default)]
    pub drag_action: Option<String>,
    #[serde(default)]
    pub drop_action: Option<String>,
    #[serde(default)]
    pub drop_argument: Option<Value>,
    #[serde(skip)]
    pub clip: Option<Rect>,
    #[serde(default)]
    pub hit_polygon: Option<Vec<[f32; 2]>>,
    #[serde(default)]
    pub label: String,
    /// GraphCanvas data this node carries to the session-owned graph engine (spec 0232).
    #[serde(skip)]
    pub graph: Option<std::sync::Arc<graph::GraphData>>,
}

/// A validated drag source captured before the movement threshold is crossed.
pub struct TransferCandidate {
    pub payload: Value,
    pub origin: (f32, f32),
    pub source_rect: (f32, f32, f32, f32),
}
fn default_true() -> bool {
    true
}
impl Node {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.contains_in(rect(&self.draw), x, y)
    }
    pub fn contains_in(&self, r: Rect, x: f32, y: f32) -> bool {
        r.hit_test(x, y, self.clip, self.hit_polygon.as_deref())
    }

    fn diagnostic(&self, message: impl ToString) -> Diagnostic {
        let (path, line, column) =
            self.source
                .clone()
                .unwrap_or((PathBuf::from("ui/main.json"), 1, 1));
        Diagnostic::new(&path, line, column, message)
    }
}
pub fn rect(draw: &Primitive) -> Rect {
    match draw {
        Primitive::Rounded { rect, .. }
        | Primitive::Arc { rect, .. }
        | Primitive::Polyline { rect, .. }
        | Primitive::Text { rect, .. }
        | Primitive::Image { rect, .. }
        | Primitive::Shadow { rect, .. }
        | Primitive::Graph { rect, .. } => *rect,
    }
}
/// The focus ring's corner radius: the focused node's own, so a pill gets a pill ring.
pub(crate) fn ring_radius(draw: &Primitive) -> f32 {
    match draw {
        Primitive::Rounded { radius, .. } => *radius,
        _ => 8.,
    }
}
fn rect_mut(draw: &mut Primitive) -> &mut Rect {
    match draw {
        Primitive::Rounded { rect, .. }
        | Primitive::Arc { rect, .. }
        | Primitive::Polyline { rect, .. }
        | Primitive::Text { rect, .. }
        | Primitive::Image { rect, .. }
        | Primitive::Shadow { rect, .. }
        | Primitive::Graph { rect, .. } => rect,
    }
}
fn valid_rect(r: Rect) -> bool {
    [r.x, r.y, r.w, r.h]
        .iter()
        .all(|v| v.is_finite() && v.abs() <= 20000.)
        && r.w > 0.
        && r.h > 0.
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod markup_tests;

#[cfg(test)]
mod kit_audit_tests;

#[cfg(test)]
mod materialized_tests;
