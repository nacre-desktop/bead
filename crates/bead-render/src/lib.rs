// SPDX-License-Identifier: MIT
//! Backend-neutral drawing commands and a CPU renderer over borrowed SHM memory.
use cosmic_text::{
    Attrs, Buffer, Color as TextColor, Family, FontSystem, Metrics, Shaping, SwashCache,
};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    error::Error,
    hash::{BuildHasher, Hash},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Instant,
};
use tiny_skia::{
    FillRule, Mask, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke, Transform,
};
mod compact;
pub mod damage;
pub mod fade_maps;
mod fade_maps_heuristic;
#[cfg(feature = "native-gl")]
pub mod gl;
#[cfg(feature = "wgpu")]
pub mod gpu;
pub mod graph;
#[cfg(feature = "wgpu")]
pub mod graph_gpu;
pub mod layer_motion;
pub mod pointer_paint;
pub mod retained;
pub mod tree;
fn normal_weight() -> u16 {
    400
}
/// OpenType feature settings of a text run: (tag, value), applied in order (B0326).
pub type FontFeatures = Vec<([u8; 4], u16)>;
/// The shaper attributes of a run; paint and every measurement build theirs here so they cannot drift.
fn text_attrs<'a>(family: &'a str, weight: u16, features: &[([u8; 4], u16)]) -> Attrs<'a> {
    let mut set = cosmic_text::FontFeatures::new();
    for (tag, value) in features {
        set.set(cosmic_text::FeatureTag::new(tag), u32::from(*value));
    }
    Attrs::new()
        .family(Family::Name(family))
        .weight(cosmic_text::Weight(weight))
        .font_features(set)
}
pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    /// Rectangular bounds and clip, optionally restricted by a normalized even-odd polygon.
    pub fn hit_test(
        self,
        x: f32,
        y: f32,
        clip: Option<Self>,
        polygon: Option<&[[f32; 2]]>,
    ) -> bool {
        let inside_rect = |r: Rect| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h;
        if !inside_rect(self) || clip.is_some_and(|clip| !inside_rect(clip)) {
            return false;
        }
        let Some(points) = polygon else {
            return true;
        };
        if points.len() < 3 {
            return false;
        }
        let (px, py) = ((x - self.x) / self.w, (y - self.y) / self.h);
        let mut inside = false;
        let mut previous = points.len() - 1;
        for current in 0..points.len() {
            let [xi, yi] = points[current];
            let [xj, yj] = points[previous];
            if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            previous = current;
        }
        inside
    }
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            (self.x + self.w).max(other.x + other.w) - x,
            (self.y + self.h).max(other.y + other.h) - y,
        )
    }
    pub fn intersect(self, o: Self) -> Self {
        let x = self.x.max(o.x);
        let y = self.y.max(o.y);
        Self::new(
            x,
            y,
            ((self.x + self.w).min(o.x + o.w) - x).max(0.),
            ((self.y + self.h).min(o.y + o.h) - y).max(0.),
        )
    }
    pub fn translated(self, x: f32, y: f32) -> Self {
        Self::new(self.x + x, self.y + y, self.w, self.h)
    }
    pub fn pixels(self, scale: f32, width: u32, height: u32) -> Damage {
        let x = (self.x * scale).floor().max(0.).min(width as f32) as u32;
        let y = (self.y * scale).floor().max(0.).min(height as f32) as u32;
        let right = ((self.x + self.w) * scale).ceil().max(0.).min(width as f32) as u32;
        let bottom = ((self.y + self.h) * scale)
            .ceil()
            .max(0.)
            .min(height as f32) as u32;
        Damage {
            x,
            y,
            w: right.saturating_sub(x),
            h: bottom.saturating_sub(y),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Damage {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}
impl Damage {
    pub fn full(w: u32, h: u32) -> Self {
        Self { x: 0, y: 0, w, h }
    }
    pub fn union(self, b: Self) -> Self {
        if self.w == 0 || self.h == 0 {
            return b;
        }
        if b.w == 0 || b.h == 0 {
            return self;
        }
        let x = self.x.min(b.x);
        let y = self.y.min(b.y);
        Self {
            x,
            y,
            w: (self.x + self.w).max(b.x + b.w) - x,
            h: (self.y + self.h).max(b.y + b.h) - y,
        }
    }
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Primitive {
    /// A stroked elliptical arc. Angles are degrees clockwise from the rightmost point.
    /// `rect` is the outer paint bound; the path is inset by half the stroke width.
    Arc {
        rect: Rect,
        start_angle: f32,
        sweep_angle: f32,
        stroke_width: f32,
        color: [u8; 4],
        round_caps: bool,
    },
    /// A bounded normalized polyline, clipped to its viewport.
    Polyline {
        rect: Rect,
        points: Vec<[f32; 2]>,
        closed: bool,
        stroke_width: f32,
        color: [u8; 4],
        round_caps: bool,
        fill: Option<[u8; 4]>,
    },
    /// A rounded box. `radial` layers (B0331) are drawn over `fill`, under `border`, clipped to the
    /// shape; a box with layers is a cached raster item on every renderer (its border is drawn inside the edge).
    Rounded {
        rect: Rect,
        radius: f32,
        fill: [u8; 4],
        border: Option<([u8; 4], f32)>,
        #[serde(default)]
        radial: Option<std::sync::Arc<[RadialLayer]>>,
    },
    Text {
        #[serde(default = "normal_weight")]
        weight: u16,
        #[serde(default)]
        align: Option<TextAlign>,
        rect: Rect,
        text: String,
        family: String,
        size: f32,
        color: [u8; 4],
        #[serde(default)]
        shadow: Option<TextShadow>,
        /// OpenType features such as `tnum`; empty is the font's defaults.
        #[serde(default)]
        features: FontFeatures,
    },
    Image {
        #[serde(default)]
        blur: f32,
        #[serde(default)]
        fit: ImageFit,
        #[serde(default)]
        clip_polygon: Option<Vec<[f32; 2]>>,
        /// Bake the raster at this logical size (B0328) and let the GL draw scale it to `rect`, so a
        /// rect that changes size every frame reuses one raster. Radius and clip_polygon are baked in
        /// this space. The CPU path ignores it.
        #[serde(default)]
        bake_size: Option<(f32, f32)>,
        /// Antialiased rounded-rect clip of the baked pixels, in logical px (0 = none).
        #[serde(default)]
        radius: f32,
        /// Draw the image's alpha as a mask filled with this colour (palette-tinted monochrome icons).
        #[serde(default)]
        tint: Option<[u8; 4]>,
        /// 0..1 multiplier of the drawn alpha, applied at draw time: never part of a raster or cache key.
        #[serde(default = "full_alpha")]
        opacity: f32,
        rect: Rect,
        path: std::path::PathBuf,
    },
    /// `rect` is the whole raster: the box grown by `3 * blur + spread` on every side, then moved down
    /// by `dy`; `radius` already includes `spread` (B0320).
    Shadow {
        rect: Rect,
        radius: f32,
        blur: f32,
        #[serde(default)]
        spread: f32,
        #[serde(default)]
        dy: f32,
        #[serde(default = "full_alpha")]
        alpha: f32,
    },
    /// A graph canvas (spec 0232): shared, versioned world geometry seen through `camera`.
    /// Frames compare the geometry revision, camera, style and interaction, never every edge.
    Graph {
        rect: Rect,
        #[serde(skip)]
        geometry: std::sync::Arc<graph::GraphGeometry>,
        camera: graph::Camera,
        style: graph::GraphStyle,
        hover: Option<u32>,
        selected: Option<u32>,
        focus: Option<u32>,
    },
}
fn full_alpha() -> f32 {
    1.
}
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TextShadow {
    pub color: [u8; 4],
    pub blur: f32,
    pub offset_y: f32,
}
/// One elliptical radial gradient: centre `(cx, cy)` and radii `(rx, ry)` as fractions of the box,
/// colour `stops` as (offset 0..1, straight RGBA); pad spread.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RadialLayer {
    pub cx: f32,
    pub cy: f32,
    pub rx: f32,
    pub ry: f32,
    pub stops: Vec<(f32, [u8; 4])>,
}
impl Primitive {
    /// A rounded box with no border or radial layers, so hosts never break on a new field.
    pub fn rounded(rect: Rect, radius: f32, fill: [u8; 4]) -> Self {
        Self::Rounded {
            rect,
            radius,
            fill,
            border: None,
            radial: None,
        }
    }
    /// A text run with every other field at its default, so hosts never break on a new field.
    pub fn text(
        rect: Rect,
        text: impl Into<String>,
        family: impl Into<String>,
        size: f32,
        color: [u8; 4],
    ) -> Self {
        Self::Text {
            weight: normal_weight(),
            align: None,
            rect,
            text: text.into(),
            family: family.into(),
            size,
            color,
            shadow: None,
            features: Vec::new(),
        }
    }
    /// An image with every other field at its default, so hosts never break on a new field.
    pub fn image(rect: Rect, path: impl Into<std::path::PathBuf>) -> Self {
        Self::Image {
            blur: 0.,
            fit: ImageFit::default(),
            clip_polygon: None,
            bake_size: None,
            radius: 0.,
            tint: None,
            opacity: 1.,
            rect,
            path: path.into(),
        }
    }
    /// The draw-time alpha multiplier of a raster primitive (1 for all but a translucent image).
    pub(crate) fn opacity(&self) -> f32 {
        match self {
            Self::Image { opacity, .. } => *opacity,
            _ => 1.,
        }
    }
    fn translated(&self, x: f32, y: f32) -> Self {
        let mut primitive = self.clone();
        let (Self::Arc { rect, .. }
        | Self::Polyline { rect, .. }
        | Self::Rounded { rect, .. }
        | Self::Text { rect, .. }
        | Self::Image { rect, .. }
        | Self::Shadow { rect, .. }
        | Self::Graph { rect, .. }) = &mut primitive;
        *rect = rect.translated(x, y);
        primitive
    }
}
pub(crate) fn polyline_points(
    rect: Rect,
    stroke: f32,
    points: &[[f32; 2]],
) -> Option<Vec<(f32, f32)>> {
    if ![rect.x, rect.y, rect.w, rect.h, stroke]
        .iter()
        .all(|v| v.is_finite())
        || rect.w <= 0.
        || rect.h <= 0.
        || stroke < 0.
        || stroke > rect.w.min(rect.h)
        || points.len() > 256
        || points
            .iter()
            .flatten()
            .any(|v| !v.is_finite() || !(0. ..=1.).contains(v))
        || points.len() < 2
    {
        return None;
    }
    let inset = stroke * 0.5;
    let (w, h) = (rect.w - stroke, rect.h - stroke);
    if w <= 0. || h <= 0. {
        return None;
    }
    Some(
        points
            .iter()
            .map(|p| (rect.x + inset + p[0] * w, rect.y + inset + p[1] * h))
            .collect(),
    )
}
/// Build a directly painted arc path. Segment density is fixed in angular space, so
/// dynamic progress changes never create retained raster entries or asset data.
pub(crate) fn arc_points(
    rect: Rect,
    stroke_width: f32,
    start: f32,
    sweep: f32,
) -> Option<Vec<(f32, f32)>> {
    if ![rect.x, rect.y, rect.w, rect.h, stroke_width, start, sweep]
        .iter()
        .all(|v| v.is_finite())
        || rect.w <= 0.
        || rect.h <= 0.
        || stroke_width <= 0.
        || !(-360. ..=360.).contains(&start)
        || !(-360. ..=360.).contains(&sweep)
        || sweep == 0.
    {
        return None;
    }
    let rx = rect.w * 0.5 - stroke_width * 0.5;
    let ry = rect.h * 0.5 - stroke_width * 0.5;
    if rx <= 0. || ry <= 0. {
        return None;
    }
    let count = (sweep.abs() / 3.).ceil().max(1.) as usize;
    let points = (0..=count)
        .map(|i| {
            let a = (start + sweep * i as f32 / count as f32).to_radians();
            (
                rect.x + rect.w * 0.5 + rx * a.cos(),
                rect.y + rect.h * 0.5 + ry * a.sin(),
            )
        })
        .collect();
    Some(points)
}
#[cfg(test)]
mod arc_tests {
    use super::{Rect, arc_points};

    #[test]
    fn empty_half_full_and_negative_sweeps_follow_clockwise_degrees() {
        let rect = Rect::new(0., 0., 100., 100.);
        assert!(arc_points(rect, 8., 0., 0.).is_none());
        let half = arc_points(rect, 8., 0., 180.).unwrap();
        assert!((half.first().unwrap().0 - 96.).abs() < 0.01);
        assert!((half.last().unwrap().0 - 4.).abs() < 0.01);
        assert!(half[half.len() / 2].1 > 49.);
        let negative = arc_points(rect, 8., 0., -90.).unwrap();
        assert!(negative[negative.len() / 2].1 < 50.);
        let full = arc_points(rect, 8., -360., 360.).unwrap();
        let (first, last) = (full.first().unwrap(), full.last().unwrap());
        assert!((first.0 - last.0).abs() < 0.01 && (first.1 - last.1).abs() < 0.01);
        assert_eq!(full.len(), 121);
    }

    #[test]
    fn invalid_ranges_and_strokes_are_empty() {
        let rect = Rect::new(0., 0., 20., 20.);
        assert!(arc_points(rect, 20., 0., 90.).is_none());
        assert!(arc_points(rect, 2., 361., 90.).is_none());
        assert!(arc_points(rect, f32::NAN, 0., 90.).is_none());
    }
}
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Fill,
    Cover,
}
#[derive(Clone, Copy, Debug, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    Left,
    Center,
    Right,
}
/// Conservative retained primitive heap and metadata bytes, without raster payloads.
pub fn primitive_bytes(p: &Primitive) -> usize {
    std::mem::size_of::<Primitive>()
        + match p {
            Primitive::Text {
                text,
                family,
                features,
                ..
            } => text.capacity() + family.capacity() + std::mem::size_of_val(features.as_slice()),
            Primitive::Polyline { points, .. } => {
                points.capacity() * std::mem::size_of::<[f32; 2]>()
            }
            Primitive::Image {
                path, clip_polygon, ..
            } => {
                path.as_os_str().len()
                    + clip_polygon.as_ref().map_or(0, |points| {
                        points.capacity() * std::mem::size_of::<[f32; 2]>()
                    })
            }
            Primitive::Rounded {
                radial: Some(layers),
                ..
            } => layers
                .iter()
                .map(|l| {
                    std::mem::size_of::<RadialLayer>() + std::mem::size_of_val(l.stops.as_slice())
                })
                .sum(),
            _ => 0,
        }
}
/// Positions are logical pixels. Resources stay independent of surface buffers.
#[derive(Clone, Copy)]
pub struct Slide {
    pub closed_y: f32,
    pub open_y: f32,
    pub period_seconds: f32,
}
/// Content-sized artwork placement and its vector payload.
pub type RevealFrame = (Rect, std::sync::Arc<[u8]>);

/// Application-supplied vector artwork for a revealing body. The callback receives
/// the revealed body and returns its content-sized artwork rectangle and SVG bytes.
#[derive(Clone)]
pub struct RevealArt {
    pub body: Rect,
    pub index: usize,
    /// Optional exact compositor contour description. When absent, the frame
    /// renderer continues to call `draw` for each animated reveal pose.
    pub contour: Option<layer_motion::RevealContour>,
    /// `draw(revealed, crop)`: artwork for the revealed body; with `crop` (scene coordinates) exactly that
    /// rectangle is drawn (the pre-rasterised edge template), else the closure picks a trimmed crop.
    pub draw: std::sync::Arc<dyn Fn(Rect, Option<Rect>) -> RevealFrame + Send + Sync>,
}
#[derive(Clone)]
pub struct Motion {
    pub id: String,
    pub open: bool,
    pub duration: f64,
    /// Optional host-authored return-to-dock duration in seconds.
    pub return_duration: Option<f64>,
    /// Optional curve for returning to the attached pose.
    pub return_curve: Option<bead_core::animation::Curve>,
    /// No authored `duration`: the open duration follows the panel's travel (`Scene::settle_open_duration`).
    pub auto_open: bool,
    pub spring: bool,
    /// Explicit easing overrides the legacy spring/ease-out selection.
    pub curve: Option<bead_core::animation::Curve>,
    pub edge: bead_core::Edge,
    /// Slide extent; with `reveal`, only content slides behind the growing body's clip.
    pub slide_distance: Option<f32>,
    /// The closed pose is the panel scaled to this factor (0.5..1) about its own centre, a compositor destination-size
    /// transform on the atlas path only (the client-frame path ignores it). `None` = no scale.
    pub scale_from: Option<f32>,
    /// The scene fades in with the slide (default); false keeps it opaque while it moves (the panel grows out of its edge).
    pub fade: bool,
    /// The panel stays at its final position while its body grows out of `edge`: the scene is
    /// clipped to the revealed part (`progress` of the body extent) instead of sliding.
    pub reveal: bool,
    /// Eased open progress, written by the presenter every frame (1 = fully open).
    pub progress: f32,
    /// The primitives that make the panel body (its shadow and fill) with their open-state shapes, found on the
    /// first revealing frame: they shrink with `progress` so the growing edge keeps its rounded corners and shadow.
    pub parts: Vec<(usize, Primitive)>,
    pub art: Option<RevealArt>,
    /// The body named by the view (`Panel.body`): the reveal grows this rectangle, not the scene bounds.
    pub body: Option<Rect>,
    /// B0499b, `reveal` only: the trigger (a scene rect and its corner radius) the body morphs out of in 2D and
    /// back into. Luau `reveal_from = "trigger"` marks it with an empty rect; the presenter sets it every frame.
    pub origin: Option<(Rect, f32)>,
}
impl Motion {
    /// The body at `progress`: grown out of `edge`, or morphed from `origin` (exact at both ends).
    pub fn posed(&self, body: Rect, progress: f32) -> Rect {
        let Some((o, _)) = self.origin else {
            return Scene::revealed(body, self.edge, progress);
        };
        let p = progress.clamp(0., 1.);
        let at = |a: f32, b: f32| a * (1. - p) + b * p;
        Rect::new(
            at(o.x, body.x),
            at(o.y, body.y),
            at(o.w, body.w),
            at(o.h, body.h),
        )
    }
    /// Direction-specific animation settings. Exits are deliberately shorter
    /// and accelerate so the final edge does not crawl along the screen.
    pub fn transition(&self, opening: bool) -> (f64, bead_core::animation::Curve) {
        if opening {
            (
                self.duration,
                self.curve.unwrap_or(if self.spring {
                    bead_core::animation::Curve::Spring
                } else {
                    bead_core::animation::Curve::EaseOut
                }),
            )
        } else {
            (
                self.close_duration(),
                self.return_curve
                    .unwrap_or(bead_core::animation::Curve::EmphasizedAccelerate),
            )
        }
    }
    /// A host-authored return duration is honoured as written (it may exceed the open); else the panel profile's close.
    pub fn close_duration(&self) -> f64 {
        self.return_duration
            .unwrap_or(bead_core::animation::PANEL.close)
    }
}
impl Motion {
    /// A reveal grows out of and shrinks back into its edge both ways; a close is the open reversed (B0431).
    pub fn reshapes_body(&self) -> bool {
        self.reveal
    }
    /// Scene opacity at a progress: the progress itself when fading, else opaque once any of it is shown.
    pub fn opacity(&self, progress: f32) -> f32 {
        if self.fade || progress <= 0.001 {
            progress
        } else {
            1.
        }
    }
}
/// Retained logical ownership; own primitives precede the ordered child layers.
#[derive(Clone, Debug)]
pub struct SceneLayer {
    pub id: LayerId,
    pub parent: Option<LayerId>,
    pub own: std::ops::Range<usize>,
    pub subtree_end: usize,
    pub bounds: Rect,
    /// A `ui.Scroll`'s plane (B0419); its content is `own.end..subtree_end`.
    pub scroll: Option<ScrollPlane>,
}
/// B0601: a layer's id. Every copy of a scene shares one string, so a patch or a staged copy
/// copies no id. It compares, hashes, orders and prints (`Debug` too) as the `String` it was.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LayerId(Arc<str>);
impl LayerId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl std::ops::Deref for LayerId {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for LayerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.0, f)
    }
}
impl std::fmt::Display for LayerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl From<&str> for LayerId {
    fn from(id: &str) -> Self {
        Self(id.into())
    }
}
impl From<String> for LayerId {
    fn from(id: String) -> Self {
        Self(id.into())
    }
}
macro_rules! layer_id_eq {
    ($($other:ty),*) => {$(
        impl PartialEq<$other> for LayerId {
            fn eq(&self, other: &$other) -> bool {
                *self.0 == **other
            }
        }
        impl PartialEq<LayerId> for $other {
            fn eq(&self, other: &LayerId) -> bool {
                **self == *other.0
            }
        }
    )*};
}
layer_id_eq!(&str, String);
impl PartialEq<str> for LayerId {
    fn eq(&self, other: &str) -> bool {
        *self.0 == *other
    }
}
impl PartialEq<LayerId> for str {
    fn eq(&self, other: &LayerId) -> bool {
        *self == *other.0
    }
}
/// A scroll viewport whose content moves as one (B0419, spec 0286). Rects are in scene px;
/// `ready` is in content px, where 0 is the content's top (`bounds.y - offset` in the scene).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollPlane {
    pub offset: f32,
    pub limit: f32,
    /// The viewport the content is clipped to.
    pub clip: Rect,
    /// Where the content rasters: the clip at rest, `overscan` viewports past it while moving.
    pub interest: Rect,
    /// The content span inside `interest`. The bake rasters all its texts in the same pass, so
    /// none is drawn without pixels; images keep their async decode.
    pub ready: (f32, f32),
}
#[derive(Clone)]
pub struct Scene {
    pub opacity: f32,
    pub motion: Option<Motion>,
    pub resource_revision: u64,
    pub asset_data: std::collections::BTreeMap<std::path::PathBuf, std::sync::Arc<[u8]>>,
    pub clips: std::collections::BTreeMap<usize, Rect>,
    pub layers: Vec<SceneLayer>,
    pub prepared: std::collections::BTreeMap<u32, std::sync::Arc<tree::Frame>>,
    /// Non-empty means exactly these files and no system fonts (this keeps the font
    /// database small, spec 0271), so list every family the scene uses, icon and
    /// fallback faces included. A missing or unreadable file is skipped (B0344); if
    /// none loads, the system fonts are used.
    pub font_files: Vec<std::path::PathBuf>,
    pub width: f32,
    pub slide: Option<Slide>,
    pub primitives: Vec<Primitive>,
    pub offset: (f32, f32),
    pub bounds: Rect,
    /// `input = "children"` (B0321): layout-space rects of the root's interactive or painted direct
    /// children. A bar surface takes input there only; None leaves its input untouched.
    pub input_islands: Option<Vec<Rect>>,
    /// `Panel{key_repeat=...}` (B0322): this panel's held-key schedule, None for the system repeat.
    pub key_repeat: Option<KeyRepeat>,
    /// `Panel{palette_tween=false}` (B0333): a wallpaper palette tween reaches this panel only with its final palette.
    pub palette_at_rest: bool,
}
/// A panel's key-repeat schedule in milliseconds; an unset field follows the system repeat.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyRepeat {
    /// Press to first repeat.
    pub delay: Option<u32>,
    /// Gap after the first repeat, easing to `min_interval` at `ramp_ms` after the press.
    pub interval: Option<u32>,
    pub min_interval: Option<u32>,
    pub ramp_ms: u32,
}
/// `scroll_steps` (B0329): a node's wheel and finger scrolling arrives as whole +1/-1 steps.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScrollSteps {
    /// At most one step per this many ms per node; steps inside the window are dropped.
    pub min_interval_ms: u32,
    /// Logical px of finger or continuous travel per step.
    pub threshold: f32,
}
impl Default for ScrollSteps {
    fn default() -> Self {
        Self {
            min_interval_ms: 0,
            threshold: 40.,
        }
    }
}
/// A scroll viewport (clipped rect, axis, store offset) as main's wheel sees it (B0419 U5a2).
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollViewport {
    pub id: String,
    pub rect: Rect,
    pub horizontal: bool,
    pub offset: f32,
    pub limit: f32,
    /// It has `on_settle`: a burst over it ends with `ScrollSettled { id }` on every path.
    pub settle: bool,
    /// U5a3: `snap` pitch in px (0: none).
    pub snap: f32,
    /// U5a3b: `motion` (seconds, curve) for its wheel and snap moves; None is the 125 ms cubic.
    pub motion: Option<(f32, bead_core::animation::Curve)>,
}
impl Scene {
    /// A fully opaque scene of this size with nothing in it.
    pub fn empty(width: f32, height: f32) -> Self {
        Self {
            opacity: 1.,
            motion: None,
            resource_revision: 0,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![],
            width,
            slide: None,
            primitives: vec![],
            offset: (0., 0.),
            bounds: Rect::new(0., 0., width, height),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        }
    }
    /// Pose a panel motion. Revealing panels grow from their dock while opening
    /// and shrink back into it on close, their content sliding by any slide
    /// distance behind the reveal window (B0277, B0431); others move whole.
    pub fn panel_offset(&mut self, progress: f32, opening: bool) -> (f32, f32) {
        let Some(motion) = &mut self.motion else {
            return (0., 0.);
        };
        motion.open = opening;
        let (edge, distance) = (motion.edge, motion.slide_distance);
        if motion.reshapes_body() {
            self.reveal(progress);
            (0., 0.)
        } else {
            edge.closed_offset(
                distance.unwrap_or(self.bounds.w),
                distance.unwrap_or(self.bounds.h),
                progress,
            )
        }
    }

    /// Remove resources while preserving primitive-indexed clips, layers and reveal metadata.
    pub fn retain_primitives(&mut self, mut keep: impl FnMut(&Primitive) -> bool) {
        let Some(first_removed) = self
            .primitives
            .iter()
            .position(|primitive| !keep(primitive))
        else {
            return;
        };
        let mut positions = Vec::with_capacity(self.primitives.len() + 1);
        positions.extend(0..=first_removed);
        positions.push(first_removed);
        for primitive in self.primitives.iter().skip(first_removed + 1) {
            positions.push(positions.last().copied().unwrap() + usize::from(keep(primitive)));
        }
        let retained = |index: usize| {
            positions
                .get(index)
                .zip(positions.get(index + 1))
                .is_some_and(|(before, after)| after > before)
        };
        let keep_mask = (0..self.primitives.len())
            .map(&retained)
            .collect::<Vec<_>>();
        let remap = |index: usize| positions.get(index).copied().unwrap_or(index);
        let mut index = 0;
        self.primitives.retain(|_| {
            let keep = retained(index);
            index += 1;
            keep
        });
        self.clips = std::mem::take(&mut self.clips)
            .into_iter()
            .filter(|(index, _)| retained(*index))
            .map(|(index, clip)| (remap(index), clip))
            .collect();
        for layer in &mut self.layers {
            layer.own = remap(layer.own.start)..remap(layer.own.end);
            layer.subtree_end = remap(layer.subtree_end);
        }
        if let Some(motion) = &mut self.motion {
            motion.parts.retain_mut(|(index, _)| {
                if !retained(*index) {
                    return false;
                }
                *index = remap(*index);
                true
            });
            if let Some(art) = &mut motion.art {
                if retained(art.index) {
                    art.index = remap(art.index);
                } else {
                    motion.art = None;
                }
            }
        }
        if self
            .motion
            .as_ref()
            .is_some_and(|motion| !motion.progress.is_finite() || motion.progress != 1.)
        {
            self.prepared.clear();
        } else {
            self.prepared = std::mem::take(&mut self.prepared)
                .into_iter()
                .filter_map(|(scale, frame)| {
                    (frame.scale.to_bits() == scale)
                        .then_some(frame)
                        .and_then(|frame| frame.filtered(&keep_mask))
                        .map(std::sync::Arc::new)
                        .map(|frame| (scale, frame))
                })
                .collect();
        }
    }

    /// Content can slide behind a stationary reveal contour without moving the edge join.
    fn content_offset(&self, index: usize) -> (f32, f32) {
        match &self.motion {
            Some(m) if !m.parts.iter().any(|(i, _)| *i == index) => self.content_shift(),
            _ => (0., 0.),
        }
    }
    /// A reveal's content offset: slid by `slide_distance`, or riding a morphing body's centre (B0499b).
    pub fn content_shift(&self) -> (f32, f32) {
        let Some(m) = self.motion.as_ref().filter(|m| m.reshapes_body()) else {
            return (0., 0.);
        };
        if let (Some(_), Some(body)) = (m.origin, self.reveal_body()) {
            let now = m.posed(body, m.progress);
            return (
                now.x - body.x + (now.w - body.w) / 2.,
                now.y - body.y + (now.h - body.h) / 2.,
            );
        }
        m.slide_distance
            .map_or((0., 0.), |d| m.edge.closed_offset(d, d, m.progress))
    }
    /// The clip for a primitive: its own (scroll viewport) intersected with the reveal window. The body parts
    /// (shadow and fill) are not clipped: `reveal` reshapes them instead.
    pub fn clip_at(&self, index: usize) -> Option<Rect> {
        let (dx, dy) = self.content_offset(index);
        let own = self.clips.get(&index).map(|clip| clip.translated(dx, dy));
        let window = match &self.motion {
            // B0499b: a morphing body's own clip (its joined edge) moves with it.
            Some(m) if m.parts.iter().any(|(i, _)| *i == index) => {
                let body = self.reveal_body().filter(|_| m.origin.is_some());
                return own.map(|c| body.map_or(c, |b| follow(c, b, m.posed(b, m.progress))));
            }
            _ => self.reveal_window(),
        };
        match (own, window) {
            (Some(a), Some(b)) => Some(a.intersect(b)),
            (a, b) => a.or(b),
        }
    }
    /// The open-state body of a revealing panel: the scene bounds less the 32 px shadow margin the presenter
    /// offsets by; else the first shadow (30 px outside its body) or the largest fill.
    fn reveal_body(&self) -> Option<Rect> {
        if let Some(body) = self.motion.as_ref().and_then(|m| m.body) {
            return Some(body);
        }
        let from_parts = self.motion.as_ref().and_then(|m| {
            m.parts.iter().find_map(|(_, p)| match p {
                Primitive::Rounded { rect, .. } => Some(*rect),
                _ => None,
            })
        });
        self.motion
            .as_ref()
            .and_then(|m| m.art.as_ref().map(|a| a.body))
            .or(from_parts)
            .or_else(|| {
                // Panel scenes carry the presenter's 32 px shadow margin around the body (see `offset`).
                (self.bounds.w > 64. && self.bounds.h > 64.).then(|| {
                    Rect::new(
                        self.bounds.x + 32.,
                        self.bounds.y + 32.,
                        self.bounds.w - 64.,
                        self.bounds.h - 64.,
                    )
                })
            })
            .or_else(|| {
                self.primitives.iter().find_map(|p| match p {
                    Primitive::Shadow {
                        rect,
                        blur,
                        spread,
                        dy,
                        ..
                    } => {
                        let m = blur * 3. + spread;
                        (rect.w > 2. * m && rect.h > 2. * m).then(|| {
                            Rect::new(
                                rect.x + m,
                                rect.y + m - dy,
                                rect.w - 2. * m,
                                rect.h - 2. * m,
                            )
                        })
                    }
                    _ => None,
                })
            })
            .or_else(|| {
                self.primitives
                    .iter()
                    .filter_map(|p| match p {
                        Primitive::Rounded { rect, .. } if rect.w > 0. && rect.h > 0. => {
                            Some(*rect)
                        }
                        _ => None,
                    })
                    .max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
            })
    }
    /// B0067: the primitives a reveal reshapes: the body fill and the panel's own (first) shadow.
    pub(crate) fn reveal_parts(&self) -> Vec<(usize, Primitive)> {
        let Some(body) = self.reveal_body() else {
            return Vec::new();
        };
        let near = |a: Rect, b: Rect| {
            (a.x - b.x).abs() < 0.01
                && (a.y - b.y).abs() < 0.01
                && (a.w - b.w).abs() < 0.01
                && (a.h - b.h).abs() < 0.01
        };
        let mut shadowed = false;
        // B0499a: what the body's own layer draws, a joined box's edge extension and its fillets included.
        let owned = |i: usize| {
            self.layers
                .iter()
                .any(|l| near(l.bounds, body) && l.own.contains(&i))
        };
        // B0506: a border piece is an image inside the body on its boundary, no thicker across it than the body's
        // corner radius (a nine-slice corner or edge strip); padded content never touches the boundary.
        let radius = self.primitives.iter().find_map(|p| match p {
            Primitive::Rounded { rect, radius, .. } if near(*rect, body) => Some(*radius),
            _ => None,
        });
        let piece = |r: &Rect| {
            let (on, thin) = (
                |a: f32, b: f32| (a - b).abs() < 0.01,
                |t: f32| radius.is_some_and(|k| t <= k + 0.01),
            );
            let (bx, by) = (body.x + body.w, body.y + body.h);
            r.x >= body.x - 0.01
                && r.y >= body.y - 0.01
                && r.x + r.w <= bx + 0.01
                && r.y + r.h <= by + 0.01
                && (((on(r.x, body.x) || on(r.x + r.w, bx)) && thin(r.w))
                    || ((on(r.y, body.y) || on(r.y + r.h, by)) && thin(r.h)))
        };
        self.primitives
            .iter()
            .enumerate()
            .filter(|(i, p)| match p {
                Primitive::Rounded { rect, .. } => near(*rect, body) || owned(*i),
                Primitive::Polyline {
                    closed: true,
                    fill: Some(_),
                    ..
                } => owned(*i),
                Primitive::Image { rect, .. } => piece(rect),
                // Only the panel's own (first) shadow follows the body.
                Primitive::Shadow {
                    rect,
                    blur,
                    spread,
                    dy,
                    ..
                } if !shadowed && {
                    let m = blur * 3. + spread;
                    near(
                        *rect,
                        Rect::new(
                            body.x - m,
                            body.y - m + dy,
                            body.w + 2. * m,
                            body.h + 2. * m,
                        ),
                    )
                } =>
                {
                    shadowed = true;
                    true
                }
                _ => false,
            })
            .map(|(i, p)| (i, p.clone()))
            .collect()
    }
    /// B0067: set the eased progress of a revealing panel and reshape its body: the fill and its shadow cover only
    /// the revealed part of the body (rounded on the growing edge, shadow following), while the content stays put
    /// under `reveal_window`. Idempotent: the open-state shapes are kept in `Motion::parts`.
    pub fn reveal(&mut self, progress: f32) {
        let Some(edge) = self.motion.as_ref().filter(|m| m.reveal).map(|m| m.edge) else {
            return;
        };
        if self.motion.as_ref().is_some_and(|m| m.parts.is_empty()) {
            let parts = self.reveal_parts();
            if let Some(m) = &mut self.motion {
                m.parts = parts;
            }
        }
        let Some(body) = self.reveal_body() else {
            return;
        };
        let now = self
            .motion
            .as_ref()
            .map_or(body, |m| m.posed(body, progress));
        if let Some(art) = self.motion.as_ref().and_then(|m| m.art.clone()) {
            if progress >= 1. {
                let motion = self.motion.as_mut().unwrap();
                for (index, original) in &motion.parts {
                    if let Some(slot) = self.primitives.get_mut(*index) {
                        *slot = original.clone();
                    }
                }
                motion.progress = 1.;
                self.asset_data
                    .retain(|p, _| !p.to_string_lossy().starts_with("@reveal-art-"));
                return;
            }
            if self.motion.as_ref().is_some_and(|m| m.progress == progress) {
                return;
            }
            let draw_profile = bead_core::profile::Span::new("reveal_art_draw");
            let (rect, bytes) = (art.draw)(now, None);
            drop(draw_profile);
            let hash = damage::KEYS.hash_one(&bytes);
            let path = std::path::PathBuf::from(format!("@reveal-art-{hash:x}.svg"));
            self.asset_data
                .retain(|p, _| !p.to_string_lossy().starts_with("@reveal-art-"));
            self.asset_data.insert(path.clone(), bytes);
            if let Some(Primitive::Image {
                path: target,
                rect: target_rect,
                ..
            }) = self.primitives.get_mut(art.index)
            {
                *target_rect = rect;
                *target = path;
            }
            if let Some(m) = &mut self.motion {
                m.progress = progress;
            }
            return;
        }
        let Some(m) = &mut self.motion else { return };
        m.progress = progress;
        // B0499b: a morph's corners go from the origin's radius to their own.
        let (p, origin) = (progress.clamp(0., 1.), m.origin);
        let round = |r: f32| origin.map_or(r, |(_, r0)| r0 * (1. - p) + r * p);
        // B0508: below the depth its corners need, a body's corner geometry scales down uniformly to fit: a card's
        // border images by depth / 2R (the arc of the fill's clamped corner), a filleted joined body's fillets and
        // own radius by depth / (fillet + R), so the fillet and the leading corner meet as one smooth curve.
        let (ex, ey) = edge.inward();
        let depth = if ex != 0. { now.w } else { now.h };
        let body_radius = m.parts.iter().find_map(|(_, p)| match p {
            Primitive::Rounded { radius, .. } => Some(*radius),
            _ => None,
        });
        let body_radius = body_radius.unwrap_or(0.);
        let fillet = m.parts.iter().fold(0f32, |f, (_, p)| match p {
            Primitive::Polyline { rect, .. } => f.max(if ex != 0. { rect.w } else { rect.h }),
            _ => f,
        });
        let share = |extent: f32| {
            if extent > 0. {
                (depth / extent).min(1.)
            } else {
                1.
            }
        };
        let ki = share(2. * body_radius);
        let kf = if origin.is_some() || fillet == 0. {
            1.
        } else {
            share(fillet + body_radius)
        };
        for (index, original) in &m.parts {
            // Each part keeps its offsets from the body (a shadow margin, a joined-edge
            // extension), so the revealed part is the body's shape at the smaller size.
            let follow = |rect: &Rect| follow(*rect, body, now);
            let shaped = match original {
                Primitive::Rounded {
                    rect,
                    radius,
                    fill,
                    border,
                    radial,
                } => Primitive::Rounded {
                    rect: follow(rect),
                    radius: round(*radius) * kf,
                    fill: *fill,
                    border: *border,
                    radial: radial.clone(),
                },
                Primitive::Shadow {
                    rect,
                    radius,
                    blur,
                    spread,
                    dy,
                    alpha,
                } => Primitive::Shadow {
                    rect: follow(rect),
                    radius: round(*radius),
                    blur: *blur,
                    spread: *spread,
                    dy: *dy,
                    alpha: *alpha,
                },
                // B0506: a part on or outside the body's boundary (a fillet, a border piece) keeps, on each axis, its
                // offset from the body side it sits at, so a leading corner's fillet rides the leading edge; a border image
                // across the body's middle stretches with it. Across the growing edge it is no deeper than the open body.
                Primitive::Polyline { rect, .. } | Primitive::Image { rect, .. } => {
                    let image = matches!(original, Primitive::Image { .. });
                    // B0509: an edge strip (across the body's middle on one axis) keeps its border thickness;
                    // only corner pieces scale whole, so the strips never step from thin to full.
                    let across = |p0: f32, s: f32, b0: f32, bl: f32| {
                        p0 < b0 + bl / 2. && p0 + s > b0 + bl / 2.
                    };
                    let strip = image
                        && (across(rect.x, rect.w, body.x, body.w)
                            || across(rect.y, rect.h, body.y, body.h));
                    let axis =
                        |p0: f32, s: f32, b0: f32, bl: f32, n0: f32, nl: f32, depth: bool| {
                            let (p1, c) = (p0 + s, b0 + bl / 2.);
                            if image && p0 < c && p1 > c {
                                // Its end offsets (the corners' extent) scale with the corners.
                                let (o0, o1) = (p0 - b0, (b0 + bl) - p1);
                                let x = p0 + (n0 - b0) - o0 * (1. - ki);
                                return (x, (s + (nl - bl) + (o0 + o1) * (1. - ki)).max(0.));
                            }
                            let (d, side) = if p0 + s / 2. < c {
                                (n0 - b0, b0)
                            } else {
                                ((n0 + nl) - (b0 + bl), b0 + bl)
                            };
                            let fit = match (image, depth) {
                                (true, _) if !strip => s * ki,
                                (true, true) => s.min(nl),
                                (false, true) => (s * kf).min(nl),
                                (_, false) => s,
                            };
                            // A shortened part keeps the end nearest its side (a fillet stays at its edge).
                            if (p0 - side).abs() <= (p1 - side).abs() {
                                (p0 + d, fit)
                            } else {
                                (p1 - fit + d, fit)
                            }
                        };
                    let (x, w) = axis(rect.x, rect.w, body.x, body.w, now.x, now.w, ex != 0.);
                    let (y, h) = axis(rect.y, rect.h, body.y, body.h, now.y, now.h, ey != 0.);
                    let mut shaped = original.clone();
                    if let Primitive::Polyline { rect: r, .. } | Primitive::Image { rect: r, .. } =
                        &mut shaped
                    {
                        *r = Rect::new(x, y, w, h);
                    }
                    // A piece with no size draws nothing (no 1 px line at the very start).
                    if let Primitive::Image { opacity, .. } = &mut shaped
                        && (w < 0.01 || h < 0.01)
                    {
                        *opacity = 0.;
                    }
                    shaped
                }
                other => other.clone(),
            };
            if let Some(slot) = self.primitives.get_mut(*index) {
                *slot = shaped;
            }
        }
    }
    /// The part of `body` that is open at `progress`, growing out of `edge`.
    pub(crate) fn revealed(body: Rect, edge: bead_core::Edge, progress: f32) -> Rect {
        let p = progress.clamp(0., 1.);
        let (ix, iy) = edge.inward();
        if iy > 0. {
            Rect::new(body.x, body.y, body.w, body.h * p)
        } else if iy < 0. {
            Rect::new(body.x, body.y + body.h * (1. - p), body.w, body.h * p)
        } else if ix > 0. {
            Rect::new(body.x, body.y, body.w * p, body.h)
        } else {
            Rect::new(body.x + body.w * (1. - p), body.y, body.w * p, body.h)
        }
    }
    /// While a revealing panel is partly open: the visible window over its body, flush with it on the joined
    /// side (B0507: content still to slide out stays behind the edge, off the bar or frame) and generous on the
    /// other sides so the shadow margin stays.
    pub fn reveal_window(&self) -> Option<Rect> {
        let m = self
            .motion
            .as_ref()
            .filter(|m| m.reshapes_body() && m.progress < 1.)?;
        self.reveal_window_at(m.progress)
    }
    /// Reveal clip for an explicit eased progress, including closed/open endpoints.
    pub fn reveal_window_at(&self, progress: f32) -> Option<Rect> {
        let m = self.motion.as_ref().filter(|m| m.reveal)?;
        let body = self.reveal_body()?;
        if m.origin.is_some() {
            return Some(m.posed(body, progress));
        }
        let p = progress.clamp(0., 1.);
        const M: f32 = 4096.;
        let (ix, iy) = m.edge.inward();
        Some(if iy > 0. {
            Rect::new(body.x - M, body.y, body.w + 2. * M, body.h * p)
        } else if iy < 0. {
            let top = body.y + body.h * (1. - p);
            Rect::new(body.x - M, top, body.w + 2. * M, body.y + body.h - top)
        } else if ix > 0. {
            Rect::new(body.x, body.y - M, body.w * p, body.h + 2. * M)
        } else {
            let left = body.x + body.w * (1. - p);
            Rect::new(left, body.y - M, body.x + body.w - left, body.h + 2. * M)
        })
    }
    /// Gives an unauthored open duration the panel profile's value for the distance the panel travels:
    /// `slide_distance`, else the body extent along its edge.
    pub fn settle_open_duration(&mut self) {
        let Some(travel) = self.motion.as_ref().filter(|m| m.auto_open).map(|m| {
            m.slide_distance.or_else(|| {
                let body = self.reveal_body()?;
                Some(match m.edge {
                    bead_core::Edge::Left | bead_core::Edge::Right => body.w,
                    bead_core::Edge::Top | bead_core::Edge::Bottom => body.h,
                })
            })
        }) else {
            return;
        };
        if let Some(m) = self.motion.as_mut() {
            m.duration = bead_core::animation::panel_open_duration(travel.unwrap_or(0.));
        }
    }
    pub fn bounds(&self) -> Rect {
        self.bounds.translated(self.offset.0, self.offset.1)
    }
    /// The panel body as drawn this frame, in surface coordinates: cut to its revealed part while a
    /// reveal reshapes it, else moved with the scene (a slide). An attached edge tab rides its inner
    /// edge (B0279). `None` without a body.
    pub fn posed_body(&self) -> Option<Rect> {
        let body = self.reveal_body()?;
        let body = match self.motion.as_ref().filter(|m| m.reshapes_body()) {
            Some(m) => m.posed(body, m.progress),
            None => body,
        };
        Some(body.translated(self.offset.0, self.offset.1))
    }
    /// B0504: what a `reveal_from = "trigger"` body without a trigger (no lip, press or caller origin) grows out of:
    /// the centre of its joined edge, zero-size and square.
    pub fn edge_origin(&self) -> Option<(Rect, f32)> {
        let (body, (ex, ey)) = (self.reveal_body()?, self.motion.as_ref()?.edge.inward());
        let (x, y) = (
            body.x + body.w / 2. * (1. - ex),
            body.y + body.h / 2. * (1. - ey),
        );
        Some((Rect::new(x, y, 0., 0.), 0.))
    }
}
/// `r` kept at its offsets from `body` (a shadow margin, a joined-edge extension) as the body takes the shape `now`.
fn follow(r: Rect, body: Rect, now: Rect) -> Rect {
    Rect::new(
        now.x + r.x - body.x,
        now.y + r.y - body.y,
        now.w + r.w - body.w,
        now.h + r.h - body.h,
    )
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba,
    Bgra,
}
/// CPU target is borrowed compositor memory, never a per-frame intermediate image.
/// A future GPU backend can add its own target while retaining the same Scene.
pub struct ShmTarget<'a> {
    pub bytes: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub format: PixelFormat,
}
pub enum RenderTarget<'a> {
    Shm(ShmTarget<'a>),
    #[cfg(feature = "wgpu")]
    Gpu(gpu::GpuTarget<'a>),
    #[cfg(feature = "native-gl")]
    Gl(gl::GlTarget<'a>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RendererKind {
    #[default]
    Cpu,
    Femtovg,
    FemtovgGl,
    Vello,
}
pub fn renderer(kind: RendererKind) -> Result<Box<dyn Renderer>> {
    match kind {
        RendererKind::Cpu => Ok(Box::<tree::TreeCpuRenderer>::default()),
        #[cfg(feature = "native-gl")]
        RendererKind::FemtovgGl => Ok(Box::<gl::GlRenderer>::default()),
        #[cfg(feature = "wgpu")]
        RendererKind::Femtovg | RendererKind::Vello => Ok(Box::new(gpu::GpuRenderer::new(kind))),
        #[allow(unreachable_patterns)]
        _ => Err("GPU support disabled; use the tiny-skia fallback".into()),
    }
}
#[cfg(any(feature = "native-gl", feature = "wgpu"))]
pub enum ResourceTarget<'a> {
    #[cfg(feature = "wgpu")]
    Wgpu {
        device: &'a gpu::wgpu::Device,
        queue: &'a gpu::wgpu::Queue,
    },
    #[cfg(feature = "native-gl")]
    Gl {
        display: &'a glutin::display::Display,
        warm: &'a std::cell::Cell<Vec<gl::WarmCanvas>>,
    },
}
pub trait Renderer {
    /// Arm one transient-resource timer after rendering starts using scratch.
    fn take_transient_timer(&mut self) -> bool {
        false
    }
    /// Release quiet scratch, or return the delay until the next idle check.
    fn trim_transient_idle(&mut self) -> Option<std::time::Duration> {
        None
    }
    /// Work deferred until the surface has been quiet (see [`Self::take_transient_timer`]),
    /// given the scene it last rendered.
    fn idle_work(&mut self, _scene: &Scene) {}

    /// Release backend-owned GPU resources while preserving prepared CPU-side
    /// data (including retained tree rasters). Backends without GPU caches do
    /// nothing. A backend that requires a current graphics context documents
    /// that requirement on its implementation. `keep_images` keeps uploaded
    /// image textures, so a closed panel that keeps its renderer reopens without
    /// decoding them again (B0334).
    fn release_gpu_resources(&mut self, _keep_images: bool) {}
    /// The most texture bytes held since the last call (B0338); the next window starts at what
    /// is held now. Backends without a texture budget report 0.
    fn take_texture_peak(&mut self) -> usize {
        0
    }
    /// B0545: whether the last draw left out an image a budget refused, so its surface can draw
    /// again to ask for it; None when nothing was drawn since the last call.
    fn take_refused(&mut self) -> Option<bool> {
        None
    }

    /// Per-surface presentation hint, not global activity on another surface.
    fn presentation_motion(&mut self, _active: bool) {}
    /// B0419: scroll planes (item range, clip, shift = baked - live, logical px) this surface
    /// paints moved instead of re-rastering. True when applied; the default takes the worker
    /// path for any non-empty set.
    fn scroll_shifts(&mut self, shifts: &[(std::ops::Range<usize>, Rect, (f32, f32))]) -> bool {
        shifts.is_empty()
    }
    fn prepared_frame(&self) -> Option<std::sync::Arc<tree::Frame>> {
        None
    }
    fn resource_counts(&self) -> (usize, usize) {
        (0, 0)
    }
    /// Rasters this renderer's own cache has built so far (B0388); 0 when it has none.
    fn raster_builds(&self) -> usize {
        0
    }
    #[cfg(any(feature = "native-gl", feature = "wgpu"))]
    fn stage_resources(&mut self, _: ResourceTarget<'_>) -> Result<()> {
        Ok(())
    }

    fn wants_gpu(&self) -> bool {
        false
    }
    fn draw(&mut self, scene: &Scene, target: RenderTarget<'_>, damage: Damage) -> Result<()> {
        match target {
            RenderTarget::Shm(t) => self.render(scene, t, damage),
            #[cfg(any(feature = "native-gl", feature = "wgpu"))]
            _ => Err("GPU target unsupported by CPU renderer".into()),
        }
    }
    /// Presentation may import worker pixels or reuse an exact frozen frame.
    fn prepare_on_ui(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        self.prepare(scene, scale)
    }
    /// Resume dense worker-prepared content from a frozen renderer at a host-confirmed resting pose.
    fn resume_prepared(&mut self, _scene: &Scene, _scale: f32) -> Result<()> {
        Ok(())
    }
    fn reusable_scene(&self, _scene: &Scene, _scale: f32) -> Result<bool> {
        Ok(false)
    }
    fn prepare(&mut self, scene: &Scene, scale: f32) -> Result<()>;
    fn render(&mut self, scene: &Scene, target: ShmTarget<'_>, damage: Damage) -> Result<()>;
}

pub struct CpuRenderer {
    fonts: Option<SharedFontSystem>,
    glyphs: SwashCache,
    textures: bead_core::cache::Lru<String, Pixmap>,
    glyph_budget: bead_core::cache::Budget,
    glyph_charge: Option<bead_core::cache::Charge>,
    glyph_uses: HashMap<cosmic_text::CacheKey, u64>,
    glyph_clock: u64,
    mask: Option<Mask>,
    old_mask: Option<Damage>,
    mask_charge: Option<bead_core::cache::Charge>,
    used_fonts: BTreeSet<String>,
    color_glyphs: usize,
}
impl Default for CpuRenderer {
    fn default() -> Self {
        Self {
            fonts: None,
            glyphs: SwashCache::new(),
            textures: bead_core::cache::Lru::new("legacy-cpu-textures", 64 * bead_core::cache::MIB),
            glyph_budget: bead_core::cache::Budget::new("swash-images", 8 * bead_core::cache::MIB),
            glyph_charge: None,
            glyph_uses: HashMap::new(),
            glyph_clock: 0,
            mask: None,
            old_mask: None,
            mask_charge: None,
            used_fonts: BTreeSet::new(),
            color_glyphs: 0,
        }
    }
}
impl CpuRenderer {
    fn charged_bytes(&self) -> usize {
        self.glyph_budget.used()
            + self.textures.bytes()
            + self
                .mask_charge
                .as_ref()
                .map_or(0, bead_core::cache::Charge::bytes)
    }

    fn cap_glyphs(&mut self) -> Result<()> {
        self.glyph_charge = None;
        // This renderer never requests outlines. Avoid retaining dependency-only data.
        self.glyphs.outline_command_cache.clear();
        loop {
            let bytes = self
                .glyphs
                .image_cache
                .values()
                .map(|v| v.as_ref().map_or(0, |i| i.data.capacity()))
                .sum::<usize>()
                + self.glyphs.image_cache.capacity() * 192
                + self.glyph_uses.capacity() * 64;
            if let Ok(charge) = self.glyph_budget.reserve(bytes) {
                self.glyph_charge = Some(charge);
                break;
            }
            let Some(key) = self
                .glyph_uses
                .iter()
                .min_by_key(|(_, age)| **age)
                .map(|(key, _)| *key)
            else {
                self.glyphs = SwashCache::new();
                self.glyph_uses = HashMap::new();
                break;
            };
            self.glyph_uses.remove(&key);
            self.glyphs.image_cache.remove(&key);
            if self.glyph_uses.is_empty() {
                self.glyph_uses.shrink_to_fit();
            }
        }
        Ok(())
    }
}
type SharedFontSystem = std::sync::Arc<std::sync::Mutex<FontSystem>>;
#[derive(PartialEq, Eq)]
struct FontStamp {
    path: std::path::PathBuf,
    length: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
}
struct FontPoolIndex {
    stamp: Vec<FontStamp>,
    locale: String,
    fonts: std::sync::Weak<std::sync::Mutex<FontSystem>>,
    _charge: bead_core::cache::Charge,
}
const FONT_POOL_MAX_ENTRIES: usize = 8;
const FONT_POOL_MAX_BYTES: usize = 512 * 1024;
static FONT_POOL_INDEX: std::sync::OnceLock<std::sync::Mutex<VecDeque<FontPoolIndex>>> =
    std::sync::OnceLock::new();
fn font_pool_index() -> &'static std::sync::Mutex<VecDeque<FontPoolIndex>> {
    FONT_POOL_INDEX.get_or_init(|| std::sync::Mutex::new(VecDeque::new()))
}
/// B0344: a listed font file that cannot be read is skipped, logged once per path.
fn skip_font_file(path: &std::path::Path, error: &std::io::Error) {
    let reason = if error.kind() == std::io::ErrorKind::NotFound {
        "missing"
    } else {
        "unreadable"
    };
    skip_file("FONT_FILE_SKIPPED", path, reason);
}
/// One `<marker> file=<name> reason=<why>` line per skipped path: a font (B0344) or an image that
/// cannot be read or decoded, which draws nothing (B0545).
pub(crate) fn skip_file(marker: &str, path: &std::path::Path, reason: &str) {
    static SEEN: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|poison| poison.into_inner());
    if seen.len() >= 64 || seen.iter().any(|known| known == path) {
        return;
    }
    seen.push(path.to_path_buf());
    eprintln!(
        "{marker} file={} reason={reason}",
        path.file_name().unwrap_or_default().to_string_lossy()
    );
}
/// B0545: the files and icon slots whose last CPU load failed, with its scene revision and time.
type FailedImages = Vec<(std::path::PathBuf, u64, std::time::Instant)>;
fn failed_images() -> std::sync::MutexGuard<'static, FailedImages> {
    static FAILED: std::sync::Mutex<FailedImages> = std::sync::Mutex::new(Vec::new());
    FAILED.lock().unwrap_or_else(|poison| poison.into_inner())
}
pub(crate) fn image_failed(path: &std::path::Path) -> bool {
    failed_images().iter().any(|(known, ..)| known == path)
}
fn scene_fonts(scene: &Scene) -> Result<SharedFontSystem> {
    let fresh =
        || load_scene_fonts(scene).map(|fonts| std::sync::Arc::new(std::sync::Mutex::new(fonts)));
    if scene.font_files.is_empty() {
        return system_fonts();
    }
    let locale = scene_locale();
    let mut stamp = Vec::with_capacity(scene.font_files.len());
    for path in &scene.font_files {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                skip_font_file(path, &error);
                continue;
            }
        };
        let Ok(modified) = metadata.modified() else {
            return fresh();
        };
        stamp.push(FontStamp {
            path: path.clone(),
            length: metadata.len(),
            modified,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        });
    }
    // Nothing listed is present: the system fonts, like an empty list.
    if stamp.is_empty() {
        return system_fonts();
    }
    let mut index = font_pool_index()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    index.retain(|cached| cached.fonts.strong_count() != 0);
    if let Some(position) = index
        .iter()
        .position(|cached| cached.stamp == stamp && cached.locale == locale)
    {
        let cached = index.remove(position).expect("position came from index");
        if let Some(fonts) = cached.fonts.upgrade() {
            index.push_back(cached);
            return Ok(fonts);
        }
    }
    // Keep construction under the short index lock so simultaneous output workers
    // cannot load the same font set twice.
    let fonts = fresh()?;
    let bytes = std::mem::size_of::<FontPoolIndex>()
        + stamp.capacity() * std::mem::size_of::<FontStamp>()
        + stamp.iter().map(|item| item.path.capacity()).sum::<usize>()
        + locale.capacity()
        + std::mem::size_of::<std::sync::Mutex<FontSystem>>()
        + 2 * std::mem::size_of::<usize>();
    let budget = bead_core::cache::Budget::new("weak-font-pool-index", FONT_POOL_MAX_BYTES);
    if let Ok(charge) = budget.reserve(bytes) {
        while index.len() >= FONT_POOL_MAX_ENTRIES
            || index.iter().map(|item| item._charge.bytes()).sum::<usize>() + bytes
                > FONT_POOL_MAX_BYTES
        {
            if index.pop_front().is_none() {
                break;
            }
        }
        if bytes <= FONT_POOL_MAX_BYTES {
            index.push_back(FontPoolIndex {
                stamp,
                locale,
                fonts: std::sync::Arc::downgrade(&fonts),
                _charge: charge,
            });
        }
    }
    // Only the renderer/caller owns font data; the bounded index cannot keep it
    // alive after the existing idle/close teardown drops the renderer's pool.
    Ok(fonts)
}
/// B0350: the system database, loaded once per process and locale. fontdb maps
/// font files lazily, so what stays resident is face metadata, not font bytes.
type SystemStamp = Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>;
type SystemSlot = std::sync::Mutex<Option<(SystemStamp, String, SharedFontSystem)>>;
static SYSTEM_FONTS: SystemSlot = std::sync::Mutex::new(None);
/// shortcut: fontdb's fontconfig `<dir>` list is not parsed, so a custom one is
/// not stamped; upgrade when a host lists fonts outside the standard directories.
fn system_font_dirs() -> Vec<std::path::PathBuf> {
    let var = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let home = var("HOME").map(std::path::PathBuf::from);
    let mut dirs = vec![
        var("XDG_DATA_HOME")
            .map(|data| std::path::PathBuf::from(data).join("fonts"))
            .or(home.as_ref().map(|home| home.join(".local/share/fonts")))
            .unwrap_or_default(),
        home.map(|home| home.join(".fonts")).unwrap_or_default(),
    ];
    let data_dirs = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(std::env::split_paths(&data_dirs).map(|dir| dir.join("fonts")));
    dirs.extend(["/usr/share/fonts".into(), "/usr/local/share/fonts".into()]);
    dirs
}
/// Modification times of the directories and their immediate subdirectories;
/// an absent directory stamps as `None`.
fn system_font_stamp(dirs: &[std::path::PathBuf]) -> SystemStamp {
    let modified = |path: std::path::PathBuf| {
        let time = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        (path, time)
    };
    let mut stamp = Vec::new();
    for dir in dirs {
        stamp.push(modified(dir.clone()));
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut subdirs: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        subdirs.sort();
        stamp.extend(subdirs.into_iter().map(modified));
    }
    stamp
}
fn cached_system_fonts(
    slot: &SystemSlot,
    stamp: SystemStamp,
    locale: String,
    load: impl FnOnce() -> Result<FontSystem>,
) -> Result<SharedFontSystem> {
    let mut cached = slot.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some((old_stamp, old_locale, fonts)) = cached.as_ref()
        && *old_stamp == stamp
        && *old_locale == locale
    {
        return Ok(fonts.clone());
    }
    let start = Instant::now();
    let fonts = std::sync::Arc::new(std::sync::Mutex::new(load()?));
    bead_core::vprintln!(
        "PROFILE stage=font_load ms={:.3} files=system faces={}",
        start.elapsed().as_secs_f64() * 1000.,
        fonts.lock().map_or(0, |fonts| fonts.db().len())
    );
    *cached = Some((stamp, locale, fonts.clone()));
    Ok(fonts)
}
fn system_fonts() -> Result<SharedFontSystem> {
    let stamp = system_font_stamp(&system_font_dirs());
    cached_system_fonts(&SYSTEM_FONTS, stamp, scene_locale(), || {
        Ok(FontSystem::new())
    })
}
fn load_scene_fonts(scene: &Scene) -> Result<FontSystem> {
    let start = Instant::now();
    if scene.font_files.is_empty() {
        return Ok(FontSystem::new());
    }
    let mut db = fontdb::Database::new();
    let mut loaded = 0;
    for path in &scene.font_files {
        match db.load_font_file(path) {
            Ok(()) => loaded += 1,
            Err(error) => skip_font_file(path, &error),
        }
    }
    if loaded == 0 {
        return Ok(FontSystem::new());
    }
    db.set_sans_serif_family("Noto Sans");
    db.set_monospace_family("Noto Sans Mono");
    db.set_serif_family("DejaVu Serif");
    bead_core::vprintln!(
        "PROFILE stage=font_load ms={:.3} files={} faces={}",
        start.elapsed().as_secs_f64() * 1000.,
        loaded,
        db.len()
    );
    Ok(FontSystem::new_with_locale_and_db(scene_locale(), db))
}
fn scene_locale() -> String {
    std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_else(|_| "en-US".into())
}
fn key(p: &Primitive, scale: f32) -> String {
    match p {
        Primitive::Text {
            rect,
            text,
            family,
            size,
            color,
            weight,
            align,
            shadow,
            features,
        } => format!(
            "t:{scale}:{}:{}:{family}:{weight}:{size}:{color:?}:{align:?}:{shadow:?}:{features:?}:{text}",
            rect.w, rect.h
        ),
        Primitive::Image {
            rect,
            path,
            blur,
            clip_polygon,
            radius,
            fit,
            tint,
            ..
        } => {
            format!(
                "i:{blur}:{clip_polygon:?}:{radius}:{fit:?}:{tint:?}:{scale}:{}:{}:{}",
                rect.w,
                rect.h,
                path.display()
            )
        }
        Primitive::Shadow {
            rect,
            radius,
            blur,
            alpha,
            ..
        } => {
            format!("s:{scale}:{}:{}:{radius}:{blur}:{alpha}", rect.w, rect.h)
        }
        Primitive::Rounded {
            rect,
            radius,
            fill,
            border,
            radial: Some(layers),
        } => format!(
            "r:{scale}:{}:{}:{radius}:{fill:?}:{border:?}:{layers:?}",
            rect.w, rect.h
        ),
        _ => String::new(),
    }
}
fn dimensions(rect: Rect, scale: f32) -> (u32, u32) {
    (
        (rect.w * scale).ceil().max(1.) as u32,
        (rect.h * scale).ceil().max(1.) as u32,
    )
}
/// Three box widths whose successive passes approximate a Gaussian of `sigma`.
fn shadow_boxes(sigma: f32) -> [usize; 3] {
    let variance = 12. * sigma * sigma;
    let mut lower = ((variance / 3. + 1.).sqrt().floor() as usize).max(1);
    if lower.is_multiple_of(2) {
        lower -= 1;
    }
    let lower_f = lower as f32;
    let narrow = ((variance - 3. * lower_f * lower_f - 12. * lower_f - 9.) / (-4. * lower_f - 4.))
        .round()
        .clamp(0., 3.) as usize;
    std::array::from_fn(|pass| if pass < narrow { lower } else { lower + 2 })
}
/// One zero-padded running-sum box pass along a line of `len` samples `step` apart.
fn box_line(src: &[u8], dst: &mut [u8], start: usize, step: usize, len: usize, width: usize) {
    let radius = width / 2;
    let size = width as u32;
    let at = |index: usize| u32::from(src[start + index * step]);
    let mut sum: u32 = (0..=radius.min(len - 1)).map(at).sum();
    for index in 0..len {
        dst[start + index * step] = ((sum + size / 2) / size) as u8;
        if index + radius + 1 < len {
            sum += at(index + radius + 1);
        }
        if index >= radius {
            sum -= at(index - radius);
        }
    }
}
/// B0211: the glow behind desktop-widget text. Three running-sum box passes per axis (a
/// Gaussian approximation) cost the same at any radius; the direct 49-tap Gaussian took
/// ~13 ms for a 148 px clock face at 1.5x, once per minute tick.
fn blur_text_shadow(pix: &mut Pixmap, shadow: TextShadow, scale: f32) {
    let width = pix.width() as usize;
    let height = pix.height() as usize;
    let mut alpha = pix
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| pixel[3])
        .collect::<Vec<_>>();
    let mut scratch = vec![0u8; alpha.len()];
    let boxes = shadow_boxes((shadow.blur * scale / 3.).clamp(0.5, 64. / 3.));
    for size in boxes {
        for y in 0..height {
            box_line(&alpha, &mut scratch, y * width, 1, width, size);
        }
        std::mem::swap(&mut alpha, &mut scratch);
    }
    for size in boxes {
        for x in 0..width {
            box_line(&alpha, &mut scratch, x, width, height, size);
        }
        std::mem::swap(&mut alpha, &mut scratch);
    }
    let offset = (shadow.offset_y * scale).round() as isize;
    let pixels = pix.data_mut();
    for y in 0..height {
        let sy = y as isize - offset;
        if !(0..height as isize).contains(&sy) {
            continue;
        }
        for x in 0..width {
            let coverage = u16::from(alpha[sy as usize * width + x]);
            let alpha = ((coverage * u16::from(shadow.color[3]) + 127) / 255) as u8;
            if alpha == 0 {
                continue;
            }
            let inverse = 255 - alpha;
            let index = (y * width + x) * 4;
            let pixel = &mut pixels[index..index + 4];
            for (channel, component) in pixel[..3].iter_mut().enumerate() {
                let under = u16::from(shadow.color[channel]) * u16::from(alpha) / 255;
                *component =
                    (u16::from(*component) + under * u16::from(inverse) / 255).min(255) as u8;
            }
            pixel[3] =
                (u16::from(pixel[3]) + u16::from(alpha) * u16::from(inverse) / 255).min(255) as u8;
        }
    }
}

/// Move a single symbol glyph's raster ink to the centre of its own text box.
/// Material Symbols advances are not their ink bounds, so centring the advance
/// in cosmic-text leaves many icons visibly off-centre inside button shapes.
fn center_symbol_crop(pix: &Pixmap, target_w: u32, target_h: u32) -> Result<Pixmap> {
    let width = pix.width() as usize;
    let height = pix.height() as usize;
    let mut bounds = None::<(usize, usize, usize, usize)>;
    for (index, pixel) in pix.data().as_chunks::<4>().0.iter().enumerate() {
        if pixel[3] == 0 {
            continue;
        }
        let x = index % width;
        let y = index / width;
        bounds = Some(match bounds {
            Some((left, top, right, bottom)) => {
                (left.min(x), top.min(y), right.max(x), bottom.max(y))
            }
            None => (x, y, x, y),
        });
    }
    let Some((left, top, right, bottom)) = bounds else {
        return Ok(Pixmap::new(target_w, target_h).ok_or("symbol crop allocation")?);
    };
    // Pixel indices denote pixel centres at n + .5. Choose the nearest physical
    // pixel, resolving exact half-pixel ties toward the lower coordinate. This
    // cancels the layout engine's upward rounding of centred odd/even boxes.
    let dx = ((((width - 1) as f32 - (left + right) as f32) / 2.) - 0.5).ceil() as isize;
    let dy = ((((height - 1) as f32 - (top + bottom) as f32) / 2.) - 0.5).ceil() as isize;
    let mut cropped = Pixmap::new(target_w, target_h).ok_or("symbol crop allocation")?;
    let crop_x = (width - target_w as usize) / 2;
    let crop_y = (height - target_h as usize) / 2;
    let source_width = pix.width() as usize;
    for y in 0..cropped.height() as usize {
        for x in 0..cropped.width() as usize {
            let sx = x as isize + crop_x as isize - dx;
            let sy = y as isize + crop_y as isize - dy;
            if sx >= 0 && sy >= 0 && sx < width as isize && sy < height as isize {
                let from = (sy as usize * source_width + sx as usize) * 4;
                let to = (y * cropped.width() as usize + x) * 4;
                cropped.data_mut()[to..to + 4].copy_from_slice(&pix.data()[from..from + 4]);
            }
        }
    }
    Ok(cropped)
}

fn symbol_raster_extent(target: u32, font_size: f32, scale: f32) -> u32 {
    let minimum = (font_size * scale * 1.5).ceil().max(target as f32) as u32;
    let minimum = minimum.max(1);
    if (minimum - target).is_multiple_of(2) {
        minimum
    } else {
        minimum + 1
    }
}

fn is_single_symbol(family: &str, text: &str) -> bool {
    (family == "Material Symbols Rounded"
        || family == "Material Symbols Outlined"
        || family == "Material Symbols Sharp"
        || family == "Bead Test Symbols")
        && !text.is_empty()
        && !text.chars().any(char::is_whitespace)
}
fn apply_polygon_clip(pix: &mut Pixmap, points: &[[f32; 2]]) -> Result<()> {
    let mut path = tiny_skia::PathBuilder::new();
    for (index, [x, y]) in points.iter().enumerate() {
        let point = (x * pix.width() as f32, y * pix.height() as f32);
        if index == 0 {
            path.move_to(point.0, point.1);
        } else {
            path.line_to(point.0, point.1);
        }
    }
    path.close();
    let path = path.finish().ok_or("invalid image clip polygon")?;
    let mut mask =
        tiny_skia::Mask::new(pix.width(), pix.height()).ok_or("image clip allocation")?;
    mask.fill_path(
        &path,
        tiny_skia::FillRule::EvenOdd,
        true,
        tiny_skia::Transform::identity(),
    );
    pix.apply_mask(&mask);
    Ok(())
}
fn apply_radius_clip(pix: &mut Pixmap, radius: f32) -> Result<()> {
    if radius <= 0. {
        return Ok(());
    }
    let rect = Rect::new(0., 0., pix.width() as f32, pix.height() as f32);
    let path = rounded(rect, radius).ok_or("invalid image clip radius")?;
    let mut mask =
        tiny_skia::Mask::new(pix.width(), pix.height()).ok_or("image clip allocation")?;
    mask.fill_path(
        &path,
        tiny_skia::FillRule::Winding,
        true,
        tiny_skia::Transform::identity(),
    );
    pix.apply_mask(&mask);
    Ok(())
}
fn rounded(rect: Rect, r: f32) -> Option<tiny_skia::Path> {
    // SVG path parsing is supplied by tiny-skia; no custom rasterizer or shaper.
    let r = r.min(rect.w / 2.).min(rect.h / 2.);
    let x = rect.x;
    let y = rect.y;
    let w = rect.w;
    let h = rect.h;
    let mut p = PathBuilder::new();
    let k = 0.5522848;
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - r + k * r, y, x + w, y + r - k * r, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(
        x + w,
        y + h - r + k * r,
        x + w - r + k * r,
        y + h,
        x + w - r,
        y + h,
    );
    p.line_to(x + r, y + h);
    p.cubic_to(x + r - k * r, y + h, x, y + h - r + k * r, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + r - k * r, x + r - k * r, y, x + r, y);
    p.close();
    p.finish()
}
impl Renderer for CpuRenderer {
    fn prepare(&mut self, scene: &Scene, scale: f32) -> Result<()> {
        if self.fonts.is_none()
            && scene
                .primitives
                .iter()
                .any(|p| matches!(p, Primitive::Text { .. }))
        {
            self.fonts = Some(scene_fonts(scene)?);
        }
        let before = self.textures.len();
        let mut stages = [0f64; 3];
        for p in &scene.primitives {
            if matches!(
                p,
                Primitive::Rounded { radial: None, .. }
                    | Primitive::Arc { .. }
                    | Primitive::Polyline { .. }
                    | Primitive::Graph { .. }
            ) {
                continue;
            }
            let k = key(p, scale);
            if self.textures.contains_key(&k) {
                continue;
            }
            let resource_start = Instant::now();
            let pixmap = match p {
                Primitive::Text {
                    rect,
                    text,
                    family,
                    size,
                    color,
                    weight,
                    align,
                    shadow,
                    features,
                } => {
                    let (target_w, target_h) = dimensions(*rect, scale);
                    let symbol = is_single_symbol(family, text);
                    let (w, h) = if symbol {
                        (
                            symbol_raster_extent(target_w, *size, scale),
                            symbol_raster_extent(target_h, *size, scale),
                        )
                    } else {
                        (target_w, target_h)
                    };
                    let mut pix = Pixmap::new(w, h).ok_or("text allocation")?;
                    let shared = self.fonts.as_ref().ok_or("font system unavailable")?;
                    let mut guard = shared.lock().map_err(|_| "font system poisoned")?;
                    let fonts: &mut FontSystem = &mut guard;
                    let mut buf =
                        Buffer::new(fonts, Metrics::new(size * scale, size * scale * 1.4));
                    buf.set_size(Some(w as f32), Some(h as f32));
                    buf.set_text(
                        text,
                        &text_attrs(family, *weight, features),
                        Shaping::Advanced,
                        align.map(|a| match a {
                            TextAlign::Left => cosmic_text::Align::Left,
                            TextAlign::Center => cosmic_text::Align::Center,
                            TextAlign::Right => cosmic_text::Align::Right,
                        }),
                    );
                    let profile = bead_core::profile::Span::new("shape");
                    buf.shape_until_scroll(fonts, false);
                    drop(profile);
                    let _raster_profile = bead_core::profile::Span::new("raster");
                    for run in buf.layout_runs() {
                        for glyph in run.glyphs {
                            if let Some(face) = fonts.db().face(glyph.font_id) {
                                for (family, _) in &face.families {
                                    self.used_fonts.insert(family.clone());
                                }
                            }
                            let physical = glyph.physical((0., run.line_y), 1.);
                            self.glyph_clock += 1;
                            self.glyph_uses.insert(physical.cache_key, self.glyph_clock);
                            if self
                                .glyphs
                                .get_image(fonts, physical.cache_key)
                                .as_ref()
                                .is_some_and(|image| {
                                    image.content == cosmic_text::SwashContent::Color
                                })
                            {
                                self.color_glyphs += 1;
                            }
                        }
                    }
                    buf.draw(
                        fonts,
                        &mut self.glyphs,
                        TextColor::rgba(color[0], color[1], color[2], color[3]),
                        |x, y, cw, ch, c| {
                            for dy in 0..ch {
                                for dx in 0..cw {
                                    let px = x + dx as i32;
                                    let py = y + dy as i32;
                                    if px >= 0 && py >= 0 && px < w as i32 && py < h as i32 {
                                        // cosmic-text supplies glyph coverage but ignores the base colour alpha.
                                        let a =
                                            (u16::from(c.a()) * u16::from(color[3]) + 127) / 255;
                                        let i = (py as usize * w as usize + px as usize) * 4;
                                        // Convert coverage/color to premultiplied RGBA and blend the cached glyph.
                                        let dst = &mut pix.data_mut()[i..i + 4];
                                        let inv = 255 - a;
                                        for (d, v) in dst[..3].iter_mut().zip([c.r(), c.g(), c.b()])
                                        {
                                            *d = ((u16::from(v) * a + u16::from(*d) * inv + 127)
                                                / 255)
                                                as u8;
                                        }
                                        dst[3] = (a + (u16::from(dst[3]) * inv + 127) / 255) as u8;
                                    }
                                }
                            }
                        },
                    );
                    if symbol {
                        pix = center_symbol_crop(&pix, target_w, target_h)?;
                    }
                    if let Some(shadow) = shadow {
                        blur_text_shadow(&mut pix, *shadow, scale);
                    }
                    pix
                }
                Primitive::Image {
                    rect,
                    path,
                    blur,
                    clip_polygon,
                    radius,
                    fit,
                    tint,
                    ..
                } => {
                    let snapshot = scene.asset_data.get(path).map(|data| data.as_ref());
                    // B0545: a file or icon slot that failed is read again in a new revision, else
                    // at most every 2 s.
                    let revision = scene.resource_revision;
                    let paced = snapshot.is_none()
                        && failed_images().iter().any(|(known, failed, at)| {
                            known == path && *failed == revision && at.elapsed().as_secs() < 2
                        });
                    let attempt =
                        (!paced).then(|| load_image(path, *rect, scale, snapshot, *fit, *tint));
                    if snapshot.is_none() && !paced {
                        let mut failed = failed_images();
                        failed.retain(|(known, ..)| known != path);
                        if let Some(Err(_)) = attempt {
                            // shortcut: the newest 64 only; past that a failure retries unpaced.
                            if failed.len() >= 64 {
                                failed.remove(0);
                            }
                            failed.push((path.clone(), revision, std::time::Instant::now()));
                        }
                    }
                    let pix = match attempt {
                        Some(Ok(pix)) => pix,
                        // B0545: an image that cannot be read or decoded (a missing file, an
                        // unfilled icon slot) draws nothing; it never fails the view.
                        attempt => {
                            if let Some(Err(error)) = attempt {
                                skip_file("IMAGE_SKIPPED", path, &error.to_string());
                            }
                            Pixmap::new(1, 1).ok_or("skipped image placeholder")?
                        }
                    };
                    let mut pix = if *blur > 0. {
                        let size = tiny_skia::IntSize::from_wh(pix.width(), pix.height())
                            .ok_or("invalid blur dimensions")?;
                        let image = image::RgbaImage::from_raw(
                            pix.width(),
                            pix.height(),
                            pix.data().to_vec(),
                        )
                        .ok_or("invalid blur image")?;
                        let blurred = image::imageops::blur(&image, blur * scale);
                        Pixmap::from_vec(blurred.into_raw(), size)
                            .ok_or("invalid blurred pixels")?
                    } else {
                        pix
                    };
                    if let Some(points) = clip_polygon {
                        apply_polygon_clip(&mut pix, points)?;
                    }
                    apply_radius_clip(&mut pix, *radius * scale)?;
                    pix
                }
                Primitive::Shadow {
                    rect,
                    radius,
                    blur,
                    alpha,
                    ..
                } => shadow_pixmap(*rect, *radius, *blur, *alpha, scale)?,
                Primitive::Rounded {
                    rect,
                    radius,
                    fill,
                    border,
                    radial: Some(layers),
                } => radial_raster(*rect, *radius, *fill, *border, layers, scale)?,
                _ => unreachable!(),
            };
            let stage = match p {
                Primitive::Text { .. } => 0,
                Primitive::Image { .. } => 1,
                _ => 2,
            };
            stages[stage] += resource_start.elapsed().as_secs_f64() * 1000.;
            let bytes = pixmap.data().len() + k.capacity() + 128;
            self.textures.insert(k, pixmap, bytes)?;
            self.cap_glyphs()?;
        }
        if scene
            .primitives
            .iter()
            .filter(|p| {
                !matches!(
                    p,
                    Primitive::Rounded { radial: None, .. }
                        | Primitive::Arc { .. }
                        | Primitive::Polyline { .. }
                        | Primitive::Graph { .. }
                )
            })
            .any(|p| !self.textures.contains_key(&key(p, scale)))
        {
            return Err("active CPU textures exceed cache budget".into());
        }
        if self.textures.len() != before {
            bead_core::vprintln!(
                "PROFILE stage=resources text_ms={:.3} images_ms={:.3} shadow_ms={:.3}",
                stages[0],
                stages[1],
                stages[2]
            );
            bead_core::vprintln!(
                "RESOURCES scale={scale} textures={} color_glyphs={} fonts={:?}",
                self.textures.len(),
                self.color_glyphs,
                self.used_fonts
            );
        }
        Ok(())
    }
    fn render(&mut self, scene: &Scene, target: ShmTarget<'_>, d: Damage) -> Result<()> {
        let ShmTarget {
            bytes,
            width,
            height,
            scale,
            format,
        } = target;
        if d.w == 0 || d.h == 0 {
            return Ok(());
        }
        if d.x + d.w > width || d.y + d.h > height {
            return Err("damage outside target".into());
        }
        // Clear only the region being reconstructed. Thus fallback BGRA never
        // needs conversion back to RGBA: every changed destination is overwritten.
        for y in d.y..d.y + d.h {
            let i = (y as usize * width as usize + d.x as usize) * 4;
            bytes[i..i + d.w as usize * 4].fill(0);
        }
        if self
            .mask
            .as_ref()
            .is_none_or(|m| m.width() != width || m.height() != height)
        {
            self.mask = None;
            self.mask_charge = None;
            self.mask_charge = Some(
                bead_core::cache::Budget::new("legacy-cpu-mask", 64 * bead_core::cache::MIB)
                    .reserve(width as usize * height as usize + 64)?,
            );
            self.mask = Some(Mask::new(width, height).ok_or("clip allocation")?);
            self.old_mask = None;
        }
        let mask = self.mask.as_mut().unwrap();
        let mut pix = PixmapMut::from_bytes(bytes, width, height).ok_or("invalid SHM target")?;
        let transform = Transform::from_scale(scale, scale).post_translate(
            (scene.offset.0 * scale).round(),
            (scene.offset.1 * scale).round(),
        );
        let logical_damage = Rect::new(
            d.x as f32 / scale - scene.offset.0,
            d.y as f32 / scale - scene.offset.1,
            d.w as f32 / scale,
            d.h as f32 / scale,
        );
        for (index, p) in scene.primitives.iter().enumerate() {
            let (dx, dy) = scene.content_offset(index);
            let shifted;
            let p = if dx != 0. || dy != 0. {
                shifted = p.translated(dx, dy);
                &shifted
            } else {
                p
            };
            let clipped = scene.clip_at(index).map(|clip| {
                clip.translated(scene.offset.0, scene.offset.1)
                    .pixels(scale, width, height)
            });
            let region = if let Some(c) = clipped {
                let x = d.x.max(c.x);
                let y = d.y.max(c.y);
                Damage {
                    x,
                    y,
                    w: (d.x + d.w).min(c.x + c.w).saturating_sub(x),
                    h: (d.y + d.h).min(c.y + c.h).saturating_sub(y),
                }
            } else {
                d
            };
            if region.w == 0 || region.h == 0 {
                continue;
            }
            if self.old_mask != Some(region) {
                if let Some(old) = self.old_mask {
                    for y in old.y..old.y + old.h {
                        let i = (y * width + old.x) as usize;
                        mask.data_mut()[i..i + old.w as usize].fill(0);
                    }
                }
                for y in region.y..region.y + region.h {
                    let i = (y * width + region.x) as usize;
                    mask.data_mut()[i..i + region.w as usize].fill(255);
                }
                self.old_mask = Some(region);
            }
            let bounds = match p {
                Primitive::Arc { rect, .. }
                | Primitive::Polyline { rect, .. }
                | Primitive::Graph { rect, .. } => *rect,
                Primitive::Rounded { rect, border, .. } => {
                    let pad = border.map_or(1., |(_, w)| w + 1.);
                    Rect::new(
                        rect.x - pad,
                        rect.y - pad,
                        rect.w + pad * 2.,
                        rect.h + pad * 2.,
                    )
                }
                Primitive::Text { rect, .. }
                | Primitive::Image { rect, .. }
                | Primitive::Shadow { rect, .. } => *rect,
            };
            if bounds.x + bounds.w < logical_damage.x
                || bounds.y + bounds.h < logical_damage.y
                || bounds.x > logical_damage.x + logical_damage.w
                || bounds.y > logical_damage.y + logical_damage.h
            {
                continue;
            }
            match p {
                Primitive::Arc {
                    rect,
                    start_angle,
                    sweep_angle,
                    stroke_width,
                    color,
                    round_caps,
                } => {
                    if color[3] == 0 {
                        continue;
                    }
                    if let Some(points) =
                        arc_points(*rect, *stroke_width, *start_angle, *sweep_angle)
                    {
                        let mut path = PathBuilder::new();
                        path.move_to(points[0].0, points[0].1);
                        for &(x, y) in &points[1..] {
                            path.line_to(x, y);
                        }
                        if sweep_angle.abs() == 360. {
                            path.close();
                        }
                        if let Some(path) = path.finish() {
                            let mut paint = Paint::default();
                            paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
                            pix.stroke_path(
                                &path,
                                &paint,
                                &Stroke {
                                    width: *stroke_width,
                                    line_cap: if *round_caps {
                                        tiny_skia::LineCap::Round
                                    } else {
                                        tiny_skia::LineCap::Butt
                                    },
                                    ..Stroke::default()
                                },
                                transform,
                                Some(mask),
                            );
                        }
                    }
                }
                Primitive::Polyline {
                    rect,
                    points,
                    closed,
                    stroke_width,
                    color,
                    round_caps,
                    fill,
                } => {
                    if let Some(points) = polyline_points(*rect, *stroke_width, points) {
                        let mut path = PathBuilder::new();
                        path.move_to(points[0].0, points[0].1);
                        for &(x, y) in &points[1..] {
                            path.line_to(x, y);
                        }
                        if *closed {
                            path.close();
                        }
                        if let Some(path) = path.finish() {
                            if let Some(c) = fill.filter(|c| *closed && c[3] != 0) {
                                let mut paint = Paint::default();
                                paint.set_color_rgba8(c[0], c[1], c[2], c[3]);
                                pix.fill_path(
                                    &path,
                                    &paint,
                                    FillRule::Winding,
                                    transform,
                                    Some(mask),
                                );
                            }
                            if *stroke_width > 0. && color[3] != 0 {
                                let mut paint = Paint::default();
                                paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
                                pix.stroke_path(
                                    &path,
                                    &paint,
                                    &Stroke {
                                        width: *stroke_width,
                                        line_cap: if *round_caps {
                                            tiny_skia::LineCap::Round
                                        } else {
                                            tiny_skia::LineCap::Butt
                                        },
                                        line_join: tiny_skia::LineJoin::Round,
                                        ..Stroke::default()
                                    },
                                    transform,
                                    Some(mask),
                                );
                            }
                        }
                    }
                }
                Primitive::Rounded {
                    rect,
                    radius,
                    fill,
                    border,
                    radial: None,
                } => {
                    if let Some(path) = rounded(*rect, *radius) {
                        let mut paint = Paint::default();
                        paint.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
                        pix.fill_path(&path, &paint, FillRule::Winding, transform, Some(mask));
                        if let Some((c, w)) = border {
                            paint.set_color_rgba8(c[0], c[1], c[2], c[3]);
                            pix.stroke_path(
                                &path,
                                &paint,
                                &Stroke {
                                    width: *w,
                                    ..Stroke::default()
                                },
                                transform,
                                Some(mask),
                            );
                        }
                    }
                }
                // The legacy painter is not a graph consumer; the tree renderer paints graphs.
                Primitive::Graph { .. } => {}
                _ => {
                    let rect = match p {
                        Primitive::Text { rect, .. }
                        | Primitive::Image { rect, .. }
                        | Primitive::Rounded { rect, .. }
                        | Primitive::Shadow { rect, .. } => *rect,
                        _ => unreachable!(),
                    };
                    let tex = self
                        .textures
                        .get(&key(p, scale))
                        .ok_or("resource not prepared")?;
                    pix.draw_pixmap(
                        ((rect.x + scene.offset.0) * scale).round() as i32,
                        ((rect.y + scene.offset.1) * scale).round() as i32,
                        tex.as_ref(),
                        &PixmapPaint {
                            opacity: p.opacity(),
                            ..PixmapPaint::default()
                        },
                        Transform::identity(),
                        Some(mask),
                    );
                }
            }
        }
        if format == PixelFormat::Bgra {
            swizzle(bytes, width, d);
        }
        Ok(())
    }
}
/// Only touched pixels are converted for mandatory ARGB8888 compositors.
pub fn swizzle(bytes: &mut [u8], width: u32, d: Damage) {
    for y in d.y..d.y + d.h {
        let i = (y * width + d.x) as usize * 4;
        for px in bytes[i..i + d.w as usize * 4]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
        {
            px.swap(0, 2);
        }
    }
}
fn shadow_svg(w: f32, h: f32, radius: f32, blur: f32, alpha: f32) -> String {
    let pad = blur * 3.;
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'><defs><filter id='s' filterUnits='userSpaceOnUse' x='0' y='0' width='{w}' height='{h}'><feGaussianBlur stdDeviation='{blur}'/></filter></defs><rect x='{pad}' y='{pad}' width='{}' height='{}' rx='{radius}' fill='black' fill-opacity='{}' filter='url(#s)'/></svg>",
        w - 2. * pad,
        h - 2. * pad,
        0.32 * alpha
    )
}
/// `shadow_svg`'s raster at `w` x `h`, cached under the SVG's bytes as `svg_pixmap` caches it.
fn shadow_gaussian(
    (lw, lh): (f32, f32),
    radius: f32,
    blur: f32,
    alpha: f32,
    (w, h): (u32, u32),
) -> Result<Arc<Pixmap>> {
    let svg = shadow_svg(lw, lh, radius, blur, alpha);
    let render = || match alpha_gaussian(&svg, blur, (w, h))? {
        Some(pixmap) => Ok(pixmap),
        None => svg_render(svg.as_bytes(), w, h),
    };
    cached_raster(svg.as_bytes(), w, h, render)
}
/// B0616: resvg's feGaussianBlur of a `shadow_svg`, byte for byte, as its unfiltered rect with the
/// alpha plane box-blurred. The rect is black, so premultiplied RGB is 0, which linearRGB and
/// (de)multiply keep; the blur's channels are independent sums; the filter's and the layer's
/// composites onto zero are copies. Only resvg's box path (sigma at least 2 px on both axes; under
/// it resvg runs an IIR) with the filter region (and layer) at the canvas origin qualifies; an
/// overhang from float rounding is cropped, as resvg's layer composite crops it. None: resvg's.
fn alpha_gaussian(svg: &str, blur: f32, (w, h): (u32, u32)) -> Result<Option<Pixmap>> {
    let rect = svg.replace(" filter='url(#s)'", "");
    let tree = resvg::usvg::Tree::from_data(rect.as_bytes(), &resvg::usvg::Options::default())?;
    let s = tree.size();
    let ts = Transform::from_scale(w as f32 / s.width(), h as f32 / s.height());
    // usvg parses stdDeviation as an f64; resvg scales it by the transform.
    let dev: f64 = blur.to_string().parse().unwrap_or(f64::NAN);
    let (sx, sy) = ts.get_scale();
    let sigma = (dev as f32 * sx, dev as f32 * sy);
    let boxed = sigma.0 >= 2. && sigma.1 >= 2. && (sigma.0 + sigma.1).is_finite();
    let canvas = tiny_skia::IntRect::from_xywh(0, 0, w, h).ok_or("shadow size")?;
    // The filter region, also the filter's layer: from the canvas origin, over all of it.
    let region = tiny_skia::NonZeroRect::from_xywh(0., 0., s.width(), s.height())
        .and_then(|r| r.transform(ts))
        .map(|r| r.to_int_rect())
        .filter(|r| (r.x(), r.y()) == (0, 0) && r.contains(&canvas));
    let Some(region) = region.filter(|_| boxed) else {
        return Ok(None);
    };
    let (rw, rh) = (region.width(), region.height());
    let mut pix = Pixmap::new(rw, rh).ok_or("shadow allocation")?;
    resvg::render(&tree, ts, &mut pix.as_mut());
    let mut plane: Vec<u8> = pix.data().iter().skip(3).step_by(4).copied().collect();
    box_blur(&mut plane, (rw as usize, rh as usize), sigma);
    let texels = pix.data_mut().as_chunks_mut::<4>().0;
    for (texel, a) in texels.iter_mut().zip(plane) {
        texel[3] = a;
    }
    #[cfg(test)]
    ALPHA_GAUSSIANS.set(ALPHA_GAUSSIANS.get() + 1);
    if region != canvas {
        pix = pix.clone_rect(canvas).ok_or("shadow crop")?;
    }
    Ok(Some(pix))
}
/// B0616: resvg 0.47's box blur (src/filter/box_blur.rs, Copyright 2020 the Resvg Authors, MIT OR
/// Apache-2.0, after fastblur) on one channel: its five box sizes per axis, each a vertical then a
/// horizontal pass, zero past the edges, its f32 rounding.
fn box_blur(plane: &mut [u8], (w, h): (usize, usize), (sigma_x, sigma_y): (f32, f32)) {
    let radii = |sigma: f32| -> [usize; 5] {
        let n_float = 5.0;
        let w_ideal = (12.0 * sigma * sigma / n_float).sqrt() + 1.0;
        let mut wl = w_ideal.floor() as i32;
        if wl % 2 == 0 {
            wl -= 1;
        }
        let wl_float = wl as f32;
        let m_ideal = (12.0 * sigma * sigma
            - n_float * wl_float * wl_float
            - 4.0 * n_float * wl_float
            - 3.0 * n_float)
            / (-4.0 * wl_float - 4.0);
        let m = m_ideal.round() as usize;
        std::array::from_fn(|i| {
            let size = if i < m { wl } else { wl + 2 };
            ((size - 1) / 2) as usize
        })
    };
    let mut back = plane.to_vec();
    for (rx, ry) in radii(sigma_x).into_iter().zip(radii(sigma_y)) {
        for x in 0..w {
            box_pass(plane, &mut back, (x, w, h), ry);
        }
        for y in 0..h {
            box_pass(&back, plane, (y * w, 1, w), rx);
        }
    }
}
/// One of resvg's box passes, radius `r`, along `len` px `step` apart from `start`.
fn box_pass(src: &[u8], dst: &mut [u8], (start, step, len): (usize, usize, usize), r: usize) {
    let at = |i: usize| isize::from(src[start + i * step]);
    let iarr = 1.0 / (r + r + 1) as f32;
    // resvg's fast round, exact below 2^23.
    let mut put = |i: usize, val: isize| {
        dst[start + i * step] = (val as f32 * iarr + 12582912.0 - 12582912.0) as u8;
    };
    let mut val: isize = (0..r.min(len)).map(at).sum();
    for i in 0..len.min(r + 1) {
        if r + i < len {
            val += at(r + i);
        }
        put(i, val);
    }
    if len <= r {
        return;
    }
    for i in r + 1..len - r {
        val += at(i + r) - at(i - r - 1);
        put(i, val);
    }
    for i in (len - r).max(r + 1)..len {
        val -= at(i - r - 1);
        put(i, val);
    }
}
/// The shadow a surface's `shadow = true` draws: this margin around the box on every side, this blur.
pub const SURFACE_SHADOW: (f32, f32) = (30., 10.);
type ShadowKey = (u32, u32, u32, u32, u32, u32);
/// Shadows a host pinned with [`prewarm_shadows`], served without a raster.
static PINNED_SHADOWS: Mutex<Vec<(ShadowKey, Arc<Pixmap>)>> = Mutex::new(Vec::new());
fn shadow_key(rect: Rect, radius: f32, blur: f32, alpha: f32, scale: f32) -> ShadowKey {
    let (w, h) = dimensions(rect, scale);
    (
        w,
        h,
        radius.to_bits(),
        blur.to_bits(),
        alpha.to_bits(),
        scale.to_bits(),
    )
}
fn shadow_pixmap(rect: Rect, radius: f32, blur: f32, alpha: f32, scale: f32) -> Result<Pixmap> {
    let key = shadow_key(rect, radius, blur, alpha, scale);
    if let Some(pixmap) = PINNED_SHADOWS.lock().ok().and_then(|pinned| {
        pinned
            .iter()
            .find(|(candidate, _)| *candidate == key)
            .map(|(_, pixmap)| pixmap.clone())
    }) {
        return Ok((*pixmap).clone());
    }
    shadow_raster(rect, radius, blur, alpha, scale)
}
/// Raster and pin the shadows of these surface boxes (`(box, radius)` in logical px, the box's
/// position is ignored) at `scale`, so a surface's first frame needs no Gaussian (a cold raster
/// can drop it). Each call replaces the previous set; pinned shadows are never evicted.
pub fn prewarm_shadows(boxes: &[(Rect, f32)], scale: f32) -> Result<()> {
    let (margin, blur) = SURFACE_SHADOW;
    let mut pinned = Vec::with_capacity(boxes.len());
    for (surface, radius) in boxes {
        let rect = Rect::new(0., 0., surface.w + 2. * margin, surface.h + 2. * margin);
        let pixmap = shadow_raster(rect, *radius, blur, 1., scale)?;
        pinned.push((shadow_key(rect, *radius, blur, 1., scale), Arc::new(pixmap)));
    }
    *PINNED_SHADOWS.lock().map_err(|_| "shadow cache poisoned")? = pinned;
    Ok(())
}
/// B0331: a gradient box as one raster: fill, then each layer clipped to the rounded shape, then the
/// border stroked inside the edge (the raster is the box, so an outer half stroke would be cut).
fn radial_raster(
    rect: Rect,
    radius: f32,
    fill: [u8; 4],
    border: Option<([u8; 4], f32)>,
    layers: &[RadialLayer],
    scale: f32,
) -> Result<Pixmap> {
    let _span = bead_core::profile::Span::new("radial_raster");
    let (w, h) = dimensions(rect, scale);
    let mut pix = Pixmap::new(w, h).ok_or("radial allocation")?;
    let transform = Transform::from_scale(scale, scale);
    let local = Rect::new(0., 0., rect.w, rect.h);
    let path = rounded(local, radius).ok_or("radial path")?;
    let mut paint = Paint::default();
    paint.set_color_rgba8(fill[0], fill[1], fill[2], fill[3]);
    pix.fill_path(&path, &paint, FillRule::Winding, transform, None);
    for layer in layers {
        let stops = layer
            .stops
            .iter()
            .map(|(at, c)| {
                tiny_skia::GradientStop::new(
                    *at,
                    tiny_skia::Color::from_rgba8(c[0], c[1], c[2], c[3]),
                )
            })
            .collect();
        // The unit circle mapped onto the ellipse; fill_path applies `transform` to the shader too.
        let center = tiny_skia::Point::from_xy(0., 0.);
        paint.shader = tiny_skia::RadialGradient::new(
            center,
            0.,
            center,
            1.,
            stops,
            tiny_skia::SpreadMode::Pad,
            Transform::from_row(
                layer.rx * rect.w,
                0.,
                0.,
                layer.ry * rect.h,
                layer.cx * rect.w,
                layer.cy * rect.h,
            ),
        )
        .ok_or("radial gradient")?;
        pix.fill_path(&path, &paint, FillRule::Winding, transform, None);
    }
    if let Some((c, line)) = border {
        let inset = line / 2.;
        let inner = Rect::new(inset, inset, rect.w - line, rect.h - line);
        if let Some(path) = rounded(inner, (radius - inset).max(0.)) {
            paint.shader =
                tiny_skia::Shader::SolidColor(tiny_skia::Color::from_rgba8(c[0], c[1], c[2], c[3]));
            let stroke = Stroke {
                width: line,
                ..Stroke::default()
            };
            pix.stroke_path(&path, &paint, &stroke, transform, None);
        }
    }
    Ok(pix)
}
fn shadow_raster(rect: Rect, radius: f32, blur: f32, alpha: f32, scale: f32) -> Result<Pixmap> {
    let _span = bead_core::profile::Span::new("shadow_raster");
    #[cfg(test)]
    SHADOW_RASTER_COUNT.set(SHADOW_RASTER_COUNT.get() + 1);
    let (w, h) = dimensions(rect, scale);
    let Some((size, cut)) = shadow_stretch(rect, radius, blur, scale) else {
        return shadow_gaussian((rect.w, rect.h), radius, blur, alpha, (w, h))
            .map(std::sync::Arc::unwrap_or_clone);
    };
    let template = shadow_template(size, radius, blur, alpha, scale)?;
    #[cfg(test)]
    if NINE_DRAWS.get() {
        return nine_draws(&template, (w, h), cut);
    }
    nine_copies(&template, (w, h), cut)
}
/// The template size and cut a shadow is drawn stretched from, or None at its own size. Per axis,
/// a span of at least `side` px is corner, straight stretch, corner from a template with room for
/// radius + 3 sigma either side (B0428). B0622: a reveal's at rest, posed and in its edge band too.
fn shadow_stretch(rect: Rect, radius: f32, blur: f32, scale: f32) -> Option<((u32, u32), u32)> {
    let (w, h) = dimensions(rect, scale);
    let cut = ((radius + 6. * blur) * scale).ceil() as u32;
    let side = cut * 2 + 2;
    let axis = |n: u32| if cut > 0 && n >= side { side } else { n };
    let size = (axis(w), axis(h));
    (size != (w, h)).then_some((size, cut))
}
/// The `tw` x `th` template a shadow with an axis past the side stretches (B0428's CPU shadow
/// bakes the same one). B0600: a short axis of at least n_min px, where the rect keeps a straight
/// part, is the square's top corners plus its bottom corners minus its plain middle (the blur is
/// linear and zero-padded), so a revealing body reuses one Gaussian; a shorter one (the corners
/// overlap) is rendered at its own size.
fn shadow_template(
    (tw, th): (u32, u32),
    radius: f32,
    blur: f32,
    alpha: f32,
    scale: f32,
) -> Result<std::sync::Arc<Pixmap>> {
    let cut = ((radius + 6. * blur) * scale).ceil() as u32;
    let side = cut * 2 + 2;
    let n_min = (2. * (3. * blur + radius) * scale).ceil() as u32;
    let overlap = tw.max(th) == side && (n_min..side).contains(&tw.min(th));
    #[cfg(test)]
    let overlap = overlap && !SHORT_OWN_SIZE.get();
    let short = (tw, th);
    let (tw, th) = if overlap { (side, side) } else { (tw, th) };
    // The Gaussian template depends on radius, blur, scale and the short axis only. A revealing
    // panel re-shapes its shadow every frame, so rendering it full size each time cost tens of
    // milliseconds.
    type Templates = Vec<((u32, u32, u32, u32, u32, u32), std::sync::Arc<Pixmap>)>;
    static TEMPLATES: std::sync::Mutex<Templates> = std::sync::Mutex::new(Vec::new());
    let template_key = (
        radius.to_bits(),
        blur.to_bits(),
        alpha.to_bits(),
        scale.to_bits(),
        tw,
        th,
    );
    let cached = TEMPLATES.lock().ok().and_then(|templates| {
        templates
            .iter()
            .find(|(key, _)| *key == template_key)
            .map(|(_, pixmap)| pixmap.clone())
    });
    let template = if let Some(template) = cached {
        template
    } else {
        let size = (tw as f32 / scale, th as f32 / scale);
        let template = shadow_gaussian(size, radius, blur, alpha, (tw, th))?;
        if let Ok(mut templates) = TEMPLATES.lock() {
            if templates.len() >= 6 {
                templates.remove(0);
            }
            templates.push((template_key, template.clone()));
        }
        template
    };
    if overlap {
        return Ok(std::sync::Arc::new(overlap_add(&template, short, cut)?));
    }
    Ok(template)
}
/// B0600: the `w` x `h` template, one axis `side` and the other `n` in [n_min, side), from the
/// square one: line i is the top part at i plus the bottom part at i + side - n minus the middle,
/// and a part past its corner reads the middle line it then cancels, so only an overlap adds.
fn overlap_add(square: &Pixmap, (w, h): (u32, u32), cut: u32) -> Result<Pixmap> {
    let (side, n, cut) = (square.width() as usize, w.min(h) as usize, cut as usize);
    let lines: Vec<[usize; 3]> = (0..n)
        .map(|i| {
            let (top, bottom) = (i.min(cut), (i + side - n).max(cut + 1));
            [top, bottom, cut + usize::from(i < cut)]
        })
        .collect();
    let add = |out: &mut [u8], [a, b, m]: [&[u8]; 3]| {
        for (((out, a), b), m) in out.iter_mut().zip(a).zip(b).zip(m) {
            *out = (u16::from(*a) + u16::from(*b))
                .saturating_sub(u16::from(*m))
                .min(255) as u8;
        }
    };
    let mut result = Pixmap::new(w, h).ok_or("shadow allocation")?;
    let texels = square.data();
    let line = |l: usize| &texels[l * side * 4..][..side * 4];
    let rows = result.data_mut().chunks_exact_mut(w as usize * 4);
    for (y, row) in rows.enumerate() {
        if w < h {
            // A short width: each pixel adds three texels of the same template row.
            for (out, at) in row.as_chunks_mut::<4>().0.iter_mut().zip(&lines) {
                add(out, at.map(|l| &line(y)[l * 4..][..4]));
            }
        } else {
            add(row, lines[y].map(line));
        }
    }
    Ok(result)
}
/// B0597: the separable nine-patch as texel copies, byte-identical to the nine Nearest
/// `draw_pixmap`s it replaced: `stretch_index` is their f32 math, and source-over onto the fresh
/// (zero) pixmap is a copy. Each distinct template row is gathered once; repeats are row copies.
fn nine_copies(template: &Pixmap, (w, h): (u32, u32), cut: u32) -> Result<Pixmap> {
    let (tw, th) = (template.width(), template.height());
    let mut result = Pixmap::new(w, h).ok_or("shadow allocation")?;
    let columns: Vec<_> = (0..w)
        .map(|x| stretch_index(x, w, tw, cut) as usize)
        .collect();
    let (texels, out, n) = (template.pixels(), result.pixels_mut(), w as usize);
    let mut last = None;
    for y in 0..h {
        let (from, at) = (stretch_index(y, h, th, cut) as usize, y as usize * n);
        match last {
            Some((row, start)) if row == from => out.copy_within(start..start + n, at),
            _ => {
                let line = &texels[from * tw as usize..][..tw as usize];
                for (texel, &x) in out[at..at + n].iter_mut().zip(&columns) {
                    *texel = line[x];
                }
                last = Some((from, at));
            }
        }
    }
    Ok(result)
}
/// B0428: the texel drawn at `i` of `n` from `s`, `cut` at each end 1:1, the rest nearest in the
/// f32 math of tiny-skia's Pad/Nearest `draw_pixmap` (also the stretched raster copy in `tree`).
pub(crate) fn stretch_index(i: u32, n: u32, s: u32, cut: u32) -> u32 {
    if n == s || i < cut {
        return i;
    }
    if i >= n.saturating_sub(cut) {
        return s - (n - i);
    }
    let span = (s - 2 * cut) as f32;
    let inverse = 1. / ((n - 2 * cut) as f32 / span);
    let at = (i as f32 + 0.5) * inverse + -(cut as f32) * inverse;
    cut + at.clamp(0., f32::from_bits(span.to_bits() - 1)) as u32
}
/// B0597's reference: `shadow_raster`'s nine-patch as the nine `draw_pixmap`s it was.
#[cfg(test)]
fn nine_draws(template: &Pixmap, (w, h): (u32, u32), cut: u32) -> Result<Pixmap> {
    let side = cut * 2 + 2;
    let axis = |n: u32| -> ([u32; 4], [u32; 4]) {
        if cut > 0 && n >= side {
            ([0, cut, side - cut, side], [0, cut, n - cut, n])
        } else {
            ([0, n, n, n], [0, n, n, n])
        }
    };
    let ((sx, xs), (sy, ys)) = (axis(w), axis(h));
    let mut result = Pixmap::new(w, h).ok_or("shadow allocation")?;
    for row in 0..3 {
        for col in 0..3 {
            let Some(rect) = tiny_skia::IntRect::from_xywh(
                sx[col] as i32,
                sy[row] as i32,
                sx[col + 1] - sx[col],
                sy[row + 1] - sy[row],
            ) else {
                continue; // an empty tile on a short axis
            };
            let tile = template.clone_rect(rect).ok_or("shadow crop")?;
            // Separable nine-patch: corners stay at native resolution, edge tangents stretch.
            let tr = Transform::from_scale(
                (xs[col + 1] - xs[col]) as f32 / tile.width() as f32,
                (ys[row + 1] - ys[row]) as f32 / tile.height() as f32,
            )
            .post_translate(xs[col] as f32, ys[row] as f32);
            result.draw_pixmap(0, 0, tile.as_ref(), &PixmapPaint::default(), tr, None);
        }
    }
    Ok(result)
}

const SVG_CACHE_CAP: usize = 8 * 1024 * 1024;
type SvgCache =
    std::collections::VecDeque<(u64, usize, std::sync::Arc<Pixmap>, bead_core::cache::Charge)>;
static SVG_CACHE: std::sync::OnceLock<std::sync::Mutex<SvgCache>> = std::sync::OnceLock::new();
// Per thread: svg_pixmap renders on its caller, and parallel tests must not count each other.
#[cfg(test)]
thread_local! {
    static SVG_RENDER_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // B0458: shadow rasters built on this thread (the reveal path must not build one per frame).
    static SHADOW_RASTER_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // B0597: `shadow_raster` assembles its nine-patch with the old `draw_pixmap`s (`nine_draws`).
    static NINE_DRAWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // B0600: a short axis is rendered at its own size, as before the overlap-add.
    static SHORT_OWN_SIZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    // B0616: shadow Gaussians blurred on the alpha plane (`alpha_gaussian`).
    static ALPHA_GAUSSIANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn svg_pixmap(data: &[u8], w: u32, h: u32) -> Result<std::sync::Arc<Pixmap>> {
    cached_raster(data, w, h, || svg_render(data, w, h))
}
fn svg_render(data: &[u8], w: u32, h: u32) -> Result<Pixmap> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default())?;
    let mut pix = Pixmap::new(w, h).ok_or("SVG allocation")?;
    let s = tree.size();
    resvg::render(
        &tree,
        Transform::from_scale(w as f32 / s.width(), h as f32 / s.height()),
        &mut pix.as_mut(),
    );
    Ok(pix)
}
/// `svg_pixmap`'s cache around `render`, a raster of `data` at `w` x `h` (B0616).
fn cached_raster(
    data: &[u8],
    w: u32,
    h: u32,
    render: impl FnOnce() -> Result<Pixmap>,
) -> Result<std::sync::Arc<Pixmap>> {
    use std::hash::{Hash, Hasher};
    let mut hasher = damage::KEYS.build_hasher();
    data.hash(&mut hasher);
    w.hash(&mut hasher);
    h.hash(&mut hasher);
    let key = hasher.finish();
    let cache = SVG_CACHE.get_or_init(|| std::sync::Mutex::new(Default::default()));
    let cached = {
        let mut entries = cache.lock().unwrap();
        entries.iter().position(|(k, ..)| *k == key).map(|found| {
            let entry = entries.remove(found).expect("SVG cache entry");
            let pixmap = entry.2.clone();
            entries.push_front(entry);
            pixmap
        })
    };
    if let Some(pixmap) = cached {
        return Ok(pixmap);
    }
    let pix = render()?;
    #[cfg(test)]
    SVG_RENDER_COUNT.set(SVG_RENDER_COUNT.get() + 1);
    let pix = std::sync::Arc::new(pix);
    let bytes = pix.data().len();
    if bytes <= SVG_CACHE_CAP {
        let mut entries = cache.lock().unwrap();
        while entries.iter().map(|(_, size, ..)| *size).sum::<usize>() + bytes > SVG_CACHE_CAP {
            entries.pop_back();
        }
        // Charged so cache::report() shows it. Past the process limit it is still cached,
        // untracked, as before B0388: the charge reports and never changes what is cached.
        static BUDGET: std::sync::OnceLock<bead_core::cache::Budget> = std::sync::OnceLock::new();
        let budget =
            BUDGET.get_or_init(|| bead_core::cache::Budget::new("svg-pixmaps", SVG_CACHE_CAP));
        let charge = budget
            .reserve(bytes)
            .unwrap_or_else(|_| bead_core::cache::Charge::untracked(bytes));
        entries.push_front((key, bytes, pix.clone(), charge));
    }
    Ok(pix)
}
/// Rasterize a static vector directly into borrowed compositor memory. This
/// deliberately retains no decoded tree, texture, font pool or second bitmap.
pub fn svg_into(data: &[u8], target: ShmTarget<'_>) -> Result<()> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default())?;
    target.bytes.fill(0);
    let mut pix = PixmapMut::from_bytes(target.bytes, target.width, target.height)
        .ok_or("invalid SVG target")?;
    let size = tree.size();
    resvg::render(
        &tree,
        Transform::from_scale(
            target.width as f32 / size.width(),
            target.height as f32 / size.height(),
        ),
        &mut pix,
    );
    if matches!(target.format, PixelFormat::Bgra) {
        for pixel in target.bytes.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
    Ok(())
}
#[cfg(test)]
mod borrowed_svg_tests {
    use super::*;
    #[test]
    fn svg_raster_cache_skips_second_resvg_render() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="7"><circle cx="4" cy="3" r="2" fill="#456"/></svg>"##;
        let before = SVG_RENDER_COUNT.get();
        let first = svg_pixmap(svg, 19, 13).unwrap();
        let after_first = SVG_RENDER_COUNT.get();
        let second = svg_pixmap(svg, 19, 13).unwrap();
        let after_second = SVG_RENDER_COUNT.get();
        assert_eq!(after_first, before + 1);
        assert_eq!(after_second, after_first);
        assert_eq!(first.data(), second.data());
        // The process cache is charged to a Budget, so the report shows it (B0388).
        let report = bead_core::cache::report();
        let svg = report
            .caches
            .iter()
            .find(|c| c.name == "svg-pixmaps")
            .unwrap();
        assert!(svg.used_bytes >= 19 * 13 * 4 && svg.used_bytes <= SVG_CACHE_CAP);
    }
    #[test]
    fn svg_raster_cache_hands_out_the_same_raster() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="11" height="7"><rect width="5" height="5" fill="#a31"/></svg>"##;
        let before = SVG_RENDER_COUNT.get();
        let first = svg_pixmap(svg, 23, 15).unwrap();
        let second = svg_pixmap(svg, 23, 15).unwrap();
        assert_eq!(SVG_RENDER_COUNT.get(), before + 1);
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "a hit must share the raster"
        );
        let held = SVG_CACHE.get().unwrap().lock().unwrap();
        assert!(
            held.iter().any(|e| std::sync::Arc::ptr_eq(&e.2, &first)),
            "the cache holds the same Arc"
        );
    }
    /// B0465: why a frame-like single-path SVG costs what it costs. Synthetic art, resvg direct.
    #[test]
    #[ignore = "timing, in release: the B0465 night checks print it"]
    fn frame_svg_time() {
        fn rr(x: f32, y: f32, w: f32, h: f32, r: f32) -> String {
            let (x2, y2) = (x + w, y + h);
            format!(
                "M{} {y}H{}A{r} {r} 0 0 1 {x2} {}V{}A{r} {r} 0 0 1 {} {y2}H{}A{r} {r} 0 0 1 {x} {}V{}A{r} {r} 0 0 1 {} {y}Z",
                x + r,
                x2 - r,
                y + r,
                y2 - r,
                x2 - r,
                x + r,
                y2 - r,
                y + r,
                x + r
            )
        }
        let (w, h) = (1572u32, 1026u32);
        let outer = rr(0., 0., w as f32, h as f32, 24.);
        let notches = "M300 0h40v6h-40zM900 0h40v6h-40zM0 500h6v40h-6z";
        let frame = format!(
            "{outer}{}{notches}",
            rr(60., 60., w as f32 - 120., h as f32 - 120., 24.)
        );
        let fill = format!("<path fill-rule='evenodd' fill='#223' d='{frame}'/>");
        let rim = |attr: &str| {
            format!("<path d='{outer}' fill='none' stroke='url(#rim)' stroke-width='1' {attr}/>")
        };
        let defs = "<defs><linearGradient id='rim' gradientUnits='userSpaceOnUse' x1='0' y1='0' x2='0' y2='1026'><stop offset='0' stop-color='#fff'/><stop offset='0.5' stop-color='#88a'/><stop offset='1' stop-color='#fff'/></linearGradient></defs>";
        let svg = |body: String| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>{defs}{body}</svg>"
            )
        };
        let variants = [
            ("fill_only", svg(fill.clone())),
            (
                "fill_rim_opacity",
                svg(format!("{fill}{}", rim("opacity='0.16'"))),
            ),
            (
                "fill_rim_stroke_opacity",
                svg(format!("{fill}{}", rim("stroke-opacity='0.16'"))),
            ),
            ("rim_opacity_only", svg(rim("opacity='0.16'"))),
        ];
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1e3;
        let mut last = None;
        for (name, text) in &variants {
            let (mut parse, mut render) = (f64::MAX, f64::MAX);
            for _ in 0..5 {
                let t = std::time::Instant::now();
                let tree =
                    resvg::usvg::Tree::from_data(text.as_bytes(), &resvg::usvg::Options::default())
                        .unwrap();
                parse = parse.min(ms(t));
                let mut pix = Pixmap::new(w, h).unwrap();
                let t = std::time::Instant::now();
                resvg::render(&tree, Transform::identity(), &mut pix.as_mut());
                render = render.min(ms(t));
                last = Some(pix);
            }
            println!(
                "FRAME_SVG variant={name} parse_ms={parse:.3} render_ms={render:.3} ns_per_px={:.2}",
                render * 1e6 / f64::from(w * h)
            );
        }
        let best = |f: &dyn Fn()| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    ms(t)
                })
                .fold(f64::MAX, f64::min)
        };
        println!(
            "FRAME_SVG variant=pixmap_alloc ms={:.3}",
            best(&|| drop(std::hint::black_box(Pixmap::new(w, h))))
        );
        let pix = last.unwrap();
        println!(
            "FRAME_SVG variant=clone ms={:.3}",
            best(&|| drop(std::hint::black_box(pix.clone())))
        );
    }
    #[test]
    fn borrowed_svg_respects_pixel_format_and_target_boundaries() {
        let svg=br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="rgb(40,80,160)"/></svg>"#;
        for (format, expected) in [
            (PixelFormat::Rgba, [40, 80, 160, 255]),
            (PixelFormat::Bgra, [160, 80, 40, 255]),
        ] {
            let mut guarded = [231u8; 96];
            svg_into(
                svg,
                ShmTarget {
                    bytes: &mut guarded[16..80],
                    width: 4,
                    height: 4,
                    scale: 1.,
                    format,
                },
            )
            .unwrap();
            assert!(
                guarded[..16]
                    .iter()
                    .chain(&guarded[80..])
                    .all(|&b| b == 231)
            );
            assert!(
                guarded[16..80]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == expected)
            );
        }
    }
}
/// Validate an immutable asset snapshot with the same decoder used for drawing.
pub fn validate_asset(path: &Path, bytes: &[u8]) -> Result<()> {
    load_image(
        path,
        Rect::new(0., 0., 4., 4.),
        1.,
        Some(bytes),
        ImageFit::Fill,
        None,
    )
    .map(|_| ())
}
/// Read an image asset the scene did not carry in memory, naming the asset on failure.
pub(crate) fn read_asset(path: &Path) -> Result<Vec<u8>> {
    if let Some(icon) = path.to_str().and_then(|p| p.strip_prefix("@icon:")) {
        return Err(
            format!("icon {icon:?}: not supplied by the host or found in an icon theme").into(),
        );
    }
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()).into())
}
fn load_image(
    path: &Path,
    rect: Rect,
    scale: f32,
    snapshot: Option<&[u8]>,
    fit: ImageFit,
    tint: Option<[u8; 4]>,
) -> Result<Pixmap> {
    let file;
    let bytes = if let Some(snapshot) = snapshot {
        snapshot
    } else {
        file = read_asset(path)?;
        &file
    };
    let (w, h) = dimensions(rect, scale);
    if w <= 128 && h <= 128 {
        return load_cached_image(image_cache(), path, bytes, w, h, fit, tint);
    }
    let mut cache = large_image_cache()
        .lock()
        .expect("large image cache poisoned");
    if cache.entries.keys().any(|key| key.path == path) {
        let key = ImageCacheKey::new(path, bytes, w, h, fit, tint);
        if let Some(pixels) = cache.get(&key) {
            return Ok(pixels.as_ref().clone());
        }
        cache.misses += 1;
    }
    drop(cache);
    decode_image(path, bytes, w, h, fit, tint)
}

fn load_cached_image(
    cache: &Mutex<ImageCache>,
    path: &Path,
    bytes: &[u8],
    width: u32,
    height: u32,
    fit: ImageFit,
    tint: Option<[u8; 4]>,
) -> Result<Pixmap> {
    let key = ImageCacheKey::new(path, bytes, width, height, fit, tint);
    let cached = { cache.lock().expect("image cache poisoned").get(&key) };
    if let Some(pixels) = cached {
        return Ok(pixels.as_ref().clone());
    }
    cache.lock().expect("image cache poisoned").misses += 1;
    let pixels = decode_image(path, bytes, width, height, fit, tint)?;
    if pixels.width() <= 128 && pixels.height() <= 128 {
        cache
            .lock()
            .expect("image cache poisoned")
            .insert(key, Arc::new(pixels.clone()));
    }
    Ok(pixels)
}

fn decode_image(
    path: &Path,
    bytes: &[u8],
    w: u32,
    h: u32,
    fit: ImageFit,
    tint: Option<[u8; 4]>,
) -> Result<Pixmap> {
    let mut pixels = decode_untinted(path, bytes, w, h, fit)?;
    if let Some(tint) = tint {
        apply_tint(pixels.data_mut(), tint);
    }
    Ok(pixels)
}
/// Replace every premultiplied pixel by `tint` at the pixel's own coverage (its alpha), so a
/// coloured icon or a symbolic glyph becomes a flat shape in the palette colour.
fn apply_tint(premultiplied: &mut [u8], tint: [u8; 4]) {
    for pixel in premultiplied.as_chunks_mut::<4>().0 {
        let alpha = (u16::from(pixel[3]) * u16::from(tint[3]) + 127) / 255;
        for channel in 0..3 {
            pixel[channel] = ((u16::from(tint[channel]) * alpha + 127) / 255) as u8;
        }
        pixel[3] = alpha as u8;
    }
}
fn decode_untinted(path: &Path, bytes: &[u8], w: u32, h: u32, fit: ImageFit) -> Result<Pixmap> {
    if path.extension().is_some_and(|e| e == "svg") {
        return svg_pixmap(bytes, w, h).map(std::sync::Arc::unwrap_or_clone);
    }
    let mut decoded = image::load_from_memory(bytes)?;
    // B0551: a 16-bit or float image resamples from its 8-bit RGBA copy.
    if decoded.as_flat_samples_u8().is_none() {
        decoded = decoded.into_rgba8().into();
    }
    // B0551: a cover samples premultiplied pixels, as tiny-skia drew it; a Fill premultiplies after.
    let cover = matches!(fit, ImageFit::Cover);
    match &mut decoded {
        image::DynamicImage::ImageRgba8(pixels) if cover => premultiply(pixels, 4),
        image::DynamicImage::ImageLumaA8(pixels) if cover => premultiply(pixels, 2),
        _ => {}
    }
    let mut raw = resample(&decoded, (w, h), fit);
    if !cover {
        premultiply(&mut raw, 4);
    }
    let size = tiny_skia::IntSize::from_wh(w, h).ok_or("image allocation")?;
    Pixmap::from_vec(raw.into_raw(), size).ok_or_else(|| "image allocation".into())
}
/// Straight alpha to premultiplied in place, for pixels of `channels` bytes with alpha last.
fn premultiply(pixels: &mut [u8], channels: usize) {
    // An index loop: it runs per source pixel, and a debug build calls each iterator step.
    let mut at = channels - 1;
    while at < pixels.len() {
        let alpha = u16::from(pixels[at]);
        // B0377: the identity at alpha 255, every pixel of a JPEG.
        if alpha != 255 {
            for channel in &mut pixels[at + 1 - channels..at] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        at += channels;
    }
}
/// B0551: `image`'s resize_exact one target row at a time: its kernels, weights, vertical-first
/// order and rounding, so a Fill is the same pixels to the bit, with one f32 source row where
/// `resize_exact` held source width x target height of them (104 MB for 6000x4000 drawn at
/// 1920x1080). A cover samples its centred window bilinearly, as tiny-skia drew it (within 1).
fn resample(source: &image::DynamicImage, (w, h): (u32, u32), fit: ImageFit) -> image::RgbaImage {
    let (sw, sh) = (source.width(), source.height());
    // An empty source (a PNM may say 0x1) has nothing to sample; one at its drawn size is copied.
    if sw == 0 || sh == 0 {
        return image::RgbaImage::new(w, h);
    }
    if (sw, sh) == (w, h) {
        return source.to_rgba8();
    }
    // `image`'s cubic spline at B = 0, C = 0.5, and its Lanczos3.
    fn catmull_rom(x: f32) -> f32 {
        let a = x.abs();
        let k = if a < 1. {
            9. * a.powi(3) - 15. * a.powi(2) + 6.
        } else if a < 2. {
            -3. * a.powi(3) + 15. * a.powi(2) - 24. * a + 12.
        } else {
            0.
        };
        k / 6.
    }
    fn lanczos3(x: f32) -> f32 {
        let sinc = |t: f32| {
            let a = t * std::f32::consts::PI;
            if t == 0. { 1. } else { a.sin() / a }
        };
        if x.abs() < 3. {
            sinc(x) * sinc(x / 3.)
        } else {
            0.
        }
    }
    // Large raster icons (256-512 px) shrunk to ~50 px cost tens of milliseconds with Lanczos3; a
    // two-lobe cubic is visually equivalent at that reduction. A cover is bilinear, not widened.
    let cover = matches!(fit, ImageFit::Cover);
    let (kernel, support): (fn(f32) -> f32, f32) = if cover {
        (|x| (1. - x.abs()).max(0.), 1.)
    } else if sw >= 2 * w || sh >= 2 * h {
        (catmull_rom, 2.)
    } else {
        (lanczos3, 3.)
    };
    let scale = (sw as f32 / w as f32).min(sh as f32 / h as f32);
    // Along one axis: each target pixel's first source pixel and its normalised weights. A cover
    // maps onto its centred window, from a whole pixel at 1:1 (tiny-skia took the nearest there).
    let taps = |len: u32, n: u32| -> Vec<(usize, Vec<f32>)> {
        let (ratio, start) = match (cover, (len as f32 - n as f32 * scale) * 0.5) {
            (false, _) => (len as f32 / n as f32, 0.),
            (true, start) if scale == 1. => (1., (start + 0.5).floor()),
            (true, start) => (scale, start),
        };
        let sratio = if cover { 1. } else { ratio.max(1.) };
        (0..n)
            .map(|i| {
                let centre = (i as f32 + 0.5) * ratio + start;
                let left =
                    ((centre - support * sratio).floor() as i64).clamp(0, i64::from(len) - 1);
                let right =
                    ((centre + support * sratio).ceil() as i64).clamp(left + 1, i64::from(len));
                let weights: Vec<f32> = (left..right)
                    .map(|s| kernel((s as f32 - (centre - 0.5)) / sratio))
                    .collect();
                let sum = weights.iter().fold(0., |sum, w| sum + w);
                (left as usize, weights.iter().map(|w| w / sum).collect())
            })
            .collect()
    };
    let (cols, rows) = (taps(sw, w), taps(sh, h));
    let c = usize::from(source.color().channel_count());
    let stride = sw as usize * c;
    // Only the bytes the target reads: a cover's window.
    let from = cols.first().map_or(0, |(left, _)| left * c);
    let to = cols
        .last()
        .map_or(0, |(left, weights)| (left + weights.len()) * c);
    let mut row = vec![0f32; stride];
    let mut out = image::RgbaImage::new(w, h);
    for ((top, weights), target) in rows.iter().zip(out.rows_mut()) {
        let sums = &mut row[from..to];
        sums.fill(0.);
        for (y, &weight) in (*top..).zip(weights) {
            let line = &source.as_bytes()[y * stride + from..][..sums.len()];
            // Index loops: these run per source byte, and a debug build calls each iterator step.
            let mut i = 0;
            while i < line.len() {
                sums[i] += line[i] as f32 * weight;
                i += 1;
            }
        }
        for ((left, weights), pixel) in cols.iter().zip(target) {
            let mut sum = [0f32; 4];
            for (x, &weight) in (*left..).zip(weights) {
                let mut k = 0;
                while k < c {
                    sum[k] += row[x * c + k] * weight;
                    k += 1;
                }
            }
            let [a, b, d, e] = sum.map(|v| v.clamp(0., 255.).round() as u8);
            pixel.0 = match c {
                1 => [a, a, a, 255],
                2 => [a, a, a, b],
                3 => [a, b, d, 255],
                _ => [a, b, d, e],
            };
        }
    }
    out
}

fn decode_native_image(bytes: &[u8]) -> Result<Pixmap> {
    let mut raw = image::load_from_memory(bytes)?.into_rgba8();
    for pixel in raw.as_mut().as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        for channel in pixel.iter_mut().take(3) {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    let size = tiny_skia::IntSize::from_wh(raw.width(), raw.height()).ok_or("image allocation")?;
    Pixmap::from_vec(raw.into_raw(), size).ok_or_else(|| "image allocation".into())
}

/// B0354: 3 MiB, so icons warmed at two output scales (1.0 and 1.5) do not evict each other.
const IMAGE_CACHE_LIMIT: usize = 3 * 1024 * 1024;
/// A bounded shared cache for large rasters explicitly warmed off the UI path.
pub const LARGE_IMAGE_CACHE_LIMIT: usize = 22 * 1024 * 1024;
const IMAGE_CACHE_MAX_ENTRIES: usize = 256;
const IMAGE_CACHE_MAX_PATH_BYTES: usize = 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ImageCacheKey {
    path: PathBuf,
    content_hash: u64,
    width: u32,
    height: u32,
    fit: ImageFit,
    tint: Option<[u8; 4]>,
}
impl ImageCacheKey {
    fn new(
        path: &Path,
        bytes: &[u8],
        width: u32,
        height: u32,
        fit: ImageFit,
        tint: Option<[u8; 4]>,
    ) -> Self {
        Self {
            path: path.to_owned(),
            content_hash: damage::KEYS.hash_one(bytes),
            width,
            height,
            fit,
            tint,
        }
    }
}
struct ImageCache {
    entries: HashMap<ImageCacheKey, CachedImage>,
    lru: VecDeque<ImageCacheKey>,
    limit_bytes: usize,
    bytes: usize,
    raster_bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
    budget: bead_core::cache::Budget,
}
struct CachedImage {
    pixels: Arc<Pixmap>,
    _charge: bead_core::cache::Charge,
}
impl ImageCache {
    fn get(&mut self, key: &ImageCacheKey) -> Option<Arc<Pixmap>> {
        let value = self.entries.get(key)?.pixels.clone();
        self.lru.retain(|item| item != key);
        self.lru.push_back(key.clone());
        self.hits += 1;
        Some(value)
    }
    fn insert(&mut self, key: ImageCacheKey, value: Arc<Pixmap>) {
        let raster_bytes = value.data().len();
        let charge_bytes = raster_bytes
            .saturating_add(key.path.as_os_str().len().saturating_mul(2))
            .saturating_add(256);
        if charge_bytes > self.limit_bytes
            || key.path.as_os_str().len() > IMAGE_CACHE_MAX_PATH_BYTES
        {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old._charge.bytes();
            self.raster_bytes -= old.pixels.data().len();
        }
        self.lru.retain(|item| item != &key);
        while self.bytes + charge_bytes > self.limit_bytes
            || self.entries.len() >= IMAGE_CACHE_MAX_ENTRIES
        {
            let Some(old_key) = self.lru.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&old_key) {
                self.evictions += 1;
                self.bytes -= old._charge.bytes();
                self.raster_bytes -= old.pixels.data().len();
            }
        }
        let Ok(charge) = self.budget.reserve(charge_bytes) else {
            return;
        };
        self.bytes += charge_bytes;
        self.raster_bytes += raster_bytes;
        self.lru.push_back(key.clone());
        self.entries.insert(
            key,
            CachedImage {
                pixels: value,
                _charge: charge,
            },
        );
    }
}
fn image_cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ImageCache {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            limit_bytes: IMAGE_CACHE_LIMIT,
            bytes: 0,
            raster_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            budget: bead_core::cache::Budget::new("image-raster-cache", IMAGE_CACHE_LIMIT),
        })
    })
}
/// Entries the large-image cache has evicted for budget since start; a host re-warms only when it changes.
pub fn large_image_evictions() -> u64 {
    large_image_cache()
        .lock()
        .map_or(0, |cache| cache.evictions)
}
fn large_image_cache() -> &'static Mutex<ImageCache> {
    static CACHE: OnceLock<Mutex<ImageCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ImageCache {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            limit_bytes: LARGE_IMAGE_CACHE_LIMIT,
            bytes: 0,
            raster_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            budget: bead_core::cache::Budget::new(
                "large-image-warm-cache",
                LARGE_IMAGE_CACHE_LIMIT,
            ),
        })
    })
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ImageCacheStats {
    pub entries: usize,
    pub raster_bytes: usize,
    pub charged_bytes: usize,
    pub limit_bytes: usize,
    pub hits: u64,
    pub misses: u64,
}
/// Return process-wide icon raster-cache counters and resident raster bytes.
pub fn image_cache_stats() -> ImageCacheStats {
    let cache = image_cache().lock().expect("image cache poisoned");
    ImageCacheStats {
        entries: cache.entries.len(),
        raster_bytes: cache.raster_bytes,
        charged_bytes: cache.bytes,
        limit_bytes: IMAGE_CACHE_LIMIT,
        hits: cache.hits,
        misses: cache.misses,
    }
}
/// Return process-wide explicitly warmed large-image raster counters.
pub fn large_image_cache_stats() -> ImageCacheStats {
    let cache = large_image_cache()
        .lock()
        .expect("large image cache poisoned");
    ImageCacheStats {
        entries: cache.entries.len(),
        raster_bytes: cache.raster_bytes,
        charged_bytes: cache.bytes,
        limit_bytes: LARGE_IMAGE_CACHE_LIMIT,
        hits: cache.hits,
        misses: cache.misses,
    }
}
/// Rasterise an image into a shared bounded cache so renderer workers can reuse it.
pub fn prewarm_image(
    path: &Path,
    bytes: &[u8],
    rect: Rect,
    scale: f32,
    fit: ImageFit,
) -> Result<()> {
    let (w, h) = dimensions(rect, scale);
    if w <= 128 && h <= 128 {
        return load_image(path, rect, scale, Some(bytes), fit, None).map(|_| ());
    }
    let raster_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("image warm target size overflow")?;
    if raster_bytes > LARGE_IMAGE_CACHE_LIMIT {
        return Err("image warm target exceeds the large image cache budget".into());
    }
    let key = ImageCacheKey::new(path, bytes, w, h, fit, None);
    let mut cache = large_image_cache()
        .lock()
        .expect("large image cache poisoned");
    if cache.get(&key).is_some() {
        return Ok(());
    }
    cache.misses += 1;
    drop(cache);
    let pixels = Arc::new(decode_image(path, bytes, w, h, fit, None)?);
    let mut cache = large_image_cache()
        .lock()
        .expect("large image cache poisoned");
    cache.insert(key.clone(), pixels);
    if !cache.entries.contains_key(&key) {
        return Err("large image warm cache is full".into());
    }
    Ok(())
}
#[cfg(feature = "test-counters")]
std::thread_local! { static PALETTE_GETS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
/// Thread-local `Palette::get` calls, for tests that bound role lookups.
#[cfg(feature = "test-counters")]
pub fn palette_gets() -> usize {
    PALETTE_GETS.get()
}
/// Reads Orient format 1 only. Unknown metadata is intentionally ignored.
#[derive(Clone)]
pub struct Palette(pub std::sync::Arc<HashMap<String, [u8; 4]>>);
impl Palette {
    pub fn read(path: &Path) -> Result<Self> {
        Self::parse(&std::fs::read(path)?)
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_slice(bytes)?;
        if v["formatVersion"] != 1 {
            return Err("unsupported Orient palette formatVersion".into());
        }
        let mut colors = HashMap::new();
        for (role, value) in v["colours"].as_object().ok_or("missing colours")? {
            let s = value.as_str().ok_or("color must be a string")?;
            if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("invalid color role {role}").into());
            }
            let n = u32::from_str_radix(s, 16)?;
            colors.insert(
                role.clone(),
                [(n >> 16) as u8, (n >> 8) as u8, n as u8, 255],
            );
        }
        // A weak slot shares the immutable theme across independently reloaded
        // output sessions without retaining its colours after their teardown.
        static SHARED: std::sync::Mutex<std::sync::Weak<HashMap<String, [u8; 4]>>> =
            std::sync::Mutex::new(std::sync::Weak::new());
        let mut shared = SHARED.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(current) = shared.upgrade()
            && *current == colors
        {
            return Ok(Self(current));
        }
        let colors = std::sync::Arc::new(colors);
        *shared = std::sync::Arc::downgrade(&colors);
        Ok(Self(colors))
    }
    pub fn get(&self, name: &str) -> Result<[u8; 4]> {
        #[cfg(feature = "test-counters")]
        PALETTE_GETS.set(PALETTE_GETS.get() + 1);
        // Vivid graphic roles are optional: an older palette paints with the base role.
        let base = match name {
            "primaryVivid" => "primary",
            "secondaryVivid" => "secondary",
            "tertiaryVivid" => "tertiary",
            "onPrimaryVivid" => "onPrimary",
            _ => name,
        };
        self.0
            .get(name)
            .or_else(|| self.0.get(base))
            .copied()
            .ok_or_else(|| format!("missing palette role {name}").into())
    }
}
/// Measure a UTF-8 boundary with the same shaper/font selection as painted text.
pub fn text_boundary_x(
    scene: &Scene,
    text: &str,
    boundary: usize,
    family: &str,
    size: f32,
    width: f32,
) -> Result<f32> {
    let shared = scene_fonts(scene)?;
    let mut guard = shared.lock().map_err(|_| "font system poisoned")?;
    let fonts: &mut FontSystem = &mut guard;
    boundary_x(fonts, text, boundary, family, size, width)
}
/// Wrapped layout of `text` exactly as the CPU renderer draws it at scale 1: the same
/// shaper and font selection, `width` as the wrap width, line pitch `size * 1.4`.
/// Hosts size text boxes from this; the caret helpers below serve multi-line inputs.
fn wrapped<R>(
    scene: &Scene,
    text: &str,
    (family, weight, features): (&str, u16, &[([u8; 4], u16)]),
    size: f32,
    width: f32,
    use_buffer: impl FnOnce(&mut FontSystem, &mut Buffer) -> R,
) -> Result<R> {
    let shared = scene_fonts(scene)?;
    let mut guard = shared.lock().map_err(|_| "font system poisoned")?;
    let fonts: &mut FontSystem = &mut guard;
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.4));
    buffer.set_size(Some(width.max(1.)), None);
    buffer.set_text(
        text,
        &text_attrs(family, weight, features),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(fonts, false);
    Ok(use_buffer(fonts, &mut buffer))
}
/// Unwrapped advance of the widest line, using the same shaper as painting.
pub fn text_width(scene: &Scene, text: &str, family: &str, size: f32) -> Result<f32> {
    text_width_styled(scene, text, (family, 400, &[]), size)
}
/// `text_width` at the weight and OpenType features a text run is painted with (B0326).
pub fn text_width_styled(
    scene: &Scene,
    text: &str,
    style: (&str, u16, &[([u8; 4], u16)]),
    size: f32,
) -> Result<f32> {
    wrapped(scene, text, style, size, 20_000., |_, buffer| {
        buffer
            .layout_runs()
            .map(|run| run.line_w)
            .fold(0_f32, f32::max)
    })
}
/// Number of drawn lines (at least one), counting wraps and explicit newlines.
pub fn text_lines(scene: &Scene, text: &str, family: &str, size: f32, width: f32) -> Result<usize> {
    text_lines_styled(scene, text, (family, 400, &[]), size, width)
}
/// `text_lines` at the weight and OpenType features a text run is painted with (B0326).
pub fn text_lines_styled(
    scene: &Scene,
    text: &str,
    style: (&str, u16, &[([u8; 4], u16)]),
    size: f32,
    width: f32,
) -> Result<usize> {
    wrapped(scene, text, style, size, width, |_, buffer| {
        buffer.layout_runs().count().max(1)
    })
}
fn cursor_at(text: &str, boundary: usize) -> cosmic_text::Cursor {
    let before = &text[..boundary.min(text.len())];
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    cosmic_text::Cursor::new(before.matches('\n').count(), before.len() - start)
}
fn boundary_at(text: &str, cursor: cosmic_text::Cursor) -> usize {
    let mut offset = 0;
    for (index, line) in text.split('\n').enumerate() {
        if index == cursor.line {
            let mut end = cursor.index.min(line.len());
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            return offset + end;
        }
        offset += line.len() + 1;
    }
    text.len()
}
/// Top-left of the caret for a UTF-8 boundary, relative to the text box.
pub fn text_caret(
    scene: &Scene,
    text: &str,
    boundary: usize,
    family: &str,
    size: f32,
    width: f32,
) -> Result<(f32, f32)> {
    wrapped(scene, text, (family, 400, &[]), size, width, |_, buffer| {
        buffer
            .cursor_position(&cursor_at(text, boundary))
            .unwrap_or_else(|| {
                // Past the shaped text (an empty trailing line): start of the last line.
                let lines = buffer.layout_runs().count().max(1);
                (0., (lines - 1) as f32 * size * 1.4)
            })
    })
}
/// The boundary one drawn line above or below, keeping the caret's x position.
pub fn text_vertical(
    scene: &Scene,
    text: &str,
    boundary: usize,
    up: bool,
    family: &str,
    size: f32,
    width: f32,
) -> Result<usize> {
    wrapped(scene, text, (family, 400, &[]), size, width, |_, buffer| {
        let pitch = size * 1.4;
        let (x, y) = buffer
            .cursor_position(&cursor_at(text, boundary))
            .unwrap_or((0., 0.));
        let lines = buffer.layout_runs().count().max(1);
        if up && y < pitch / 2. {
            return 0;
        }
        if !up && y + pitch * 1.5 > lines as f32 * pitch {
            return text.len();
        }
        let target = if up { y - pitch / 2. } else { y + pitch * 1.5 };
        buffer
            .hit(x, target)
            .map_or(boundary, |cursor| boundary_at(text, cursor))
    })
}
/// One rectangle per drawn line covered by `[from, to)`, relative to the text box.
pub fn text_selection(
    scene: &Scene,
    text: &str,
    from: usize,
    to: usize,
    family: &str,
    size: f32,
    width: f32,
) -> Result<Vec<Rect>> {
    let (from, to) = (from.min(to), from.max(to));
    wrapped(scene, text, (family, 400, &[]), size, width, |_, buffer| {
        let (start, end) = (cursor_at(text, from), cursor_at(text, to));
        buffer
            .layout_runs()
            .flat_map(|run| {
                let (top, height) = (run.line_top, run.line_height);
                run.highlight(start, end)
                    .map(move |(x, w)| Rect::new(x, top, w.max(1.), height))
                    .collect::<Vec<_>>()
            })
            .collect()
    })
}
fn boundary_x(
    fonts: &mut FontSystem,
    text: &str,
    boundary: usize,
    family: &str,
    size: f32,
    width: f32,
) -> Result<f32> {
    let mut buffer = Buffer::new(fonts, Metrics::new(size, size * 1.4));
    buffer.set_size(Some(width), Some(size * 2.));
    buffer.set_text(
        text,
        &Attrs::new().family(Family::Name(family)),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(fonts, false);
    let Some(run) = buffer.layout_runs().next() else {
        return Ok(0.);
    };
    for glyph in run.glyphs {
        if boundary <= glyph.start {
            return Ok(glyph.x);
        }
        if boundary < glyph.end {
            return Ok(glyph.x + glyph.w);
        }
    }
    Ok(run.line_w)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_layer_id_debugs_compares_and_hashes_as_its_string() {
        use super::LayerId;
        use std::hash::BuildHasher;
        let (id, owned) = (LayerId::from("a\"b"), String::from("a\"b"));
        assert_eq!(format!("{id:?}"), format!("{owned:?}"));
        assert_eq!(format!("{id}"), owned);
        assert!(id == "a\"b" && id == owned && *"a\"b" == id && owned == id);
        assert_eq!(id, LayerId::from(owned.clone()));
        let hasher = std::hash::RandomState::new();
        assert_eq!(hasher.hash_one(&id), hasher.hash_one(&owned));
    }
    #[test]
    fn a_renderer_without_an_override_takes_the_worker_path() {
        use super::{CpuRenderer, Rect, Renderer};
        let mut renderer = CpuRenderer::default();
        assert!(Renderer::scroll_shifts(&mut renderer, &[]));
        let plane = (0..2, Rect::new(0., 0., 10., 10.), (0., -3.));
        assert!(!Renderer::scroll_shifts(&mut renderer, &[plane]));
    }
    #[test]
    fn resource_pruning_remaps_retained_layers_clips_and_reveal_parts() {
        let mut scene = font_pool_scene();
        scene.primitives = (0..3)
            .map(|index| Primitive::Rounded {
                rect: Rect::new(index as f32 * 20., 0., 20., 20.),
                radius: 2.,
                fill: [30, 40, 50, 255],
                border: None,
                radial: None,
            })
            .collect();
        let clip = Rect::new(40., 0., 20., 20.);
        scene.clips = [(1, Rect::new(20., 0., 20., 20.)), (2, clip)].into();
        scene.layers = vec![
            SceneLayer {
                id: "root".into(),
                parent: None,
                own: 0..1,
                subtree_end: 3,
                bounds: Rect::new(0., 0., 60., 20.),
                scroll: None,
            },
            SceneLayer {
                id: "child".into(),
                parent: Some("root".into()),
                own: 1..3,
                subtree_end: 3,
                bounds: Rect::new(20., 0., 40., 20.),
                scroll: None,
            },
        ];
        scene.motion = Some(Motion {
            id: "reveal".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: vec![
                (0, scene.primitives[0].clone()),
                (2, scene.primitives[2].clone()),
            ],
            art: None,
            body: None,
            origin: None,
        });
        let mut prepared_cache = tree::TreeCache::default();
        prepared_cache.prepare(&scene, 1.).unwrap();
        scene.prepared.insert(
            1_f32.to_bits(),
            prepared_cache.frame.as_ref().unwrap().clone(),
        );
        scene.retain_primitives(
            |primitive| !matches!(primitive, Primitive::Rounded { rect, .. } if rect.x == 20.),
        );
        assert_eq!(
            scene.prepared[&1_f32.to_bits()].items.len(),
            2,
            "settled full-open motion keeps its prepared frame"
        );
        assert_eq!(scene.primitives.len(), 2);
        assert_eq!(scene.layers[0].own, 0..1);
        assert_eq!(scene.layers[0].subtree_end, 2);
        assert_eq!(scene.layers[1].own, 1..2);
        assert_eq!(scene.layers[1].subtree_end, 2);
        assert_eq!(scene.clips.len(), 1);
        assert_eq!(scene.clip_at(1), Some(clip));
        assert_eq!(
            scene
                .motion
                .as_ref()
                .unwrap()
                .parts
                .iter()
                .map(|(i, _)| *i)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        // The formerly stale child range ended beyond the pruned primitive list.
        renderer(RendererKind::Cpu)
            .unwrap()
            .prepare(&scene, 1.)
            .unwrap();
    }

    #[test]
    fn resource_pruning_drops_prepared_frame_during_motion() {
        let mut scene = font_pool_scene();
        scene.primitives = (0..2)
            .map(|index| Primitive::Rounded {
                rect: Rect::new(index as f32 * 20., 0., 20., 20.),
                radius: 2.,
                fill: [30, 40, 50, 255],
                border: None,
                radial: None,
            })
            .collect();
        scene.motion = Some(Motion {
            id: "opening".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 0.5,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let mut cache = tree::TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        scene
            .prepared
            .insert(1.5_f32.to_bits(), cache.frame.as_ref().unwrap().clone());
        scene.retain_primitives(
            |primitive| !matches!(primitive, Primitive::Rounded { rect, .. } if rect.x == 0.),
        );
        assert!(scene.prepared.is_empty());
    }

    #[test]
    fn resource_pruning_keeps_and_remaps_static_prepared_frame() {
        let mut scene = font_pool_scene();
        scene.primitives = (0..3)
            .map(|index| Primitive::Rounded {
                rect: Rect::new(index as f32 * 20., 0., 20., 20.),
                radius: 2.,
                fill: [30, 40, 50, 255],
                border: None,
                radial: None,
            })
            .collect();
        scene.clips.insert(1, Rect::new(20., 0., 20., 20.));
        let clip = Rect::new(40., 0., 20., 20.);
        scene.clips.insert(2, clip);
        scene.layers = vec![SceneLayer {
            id: "root".into(),
            parent: None,
            own: 0..3,
            subtree_end: 3,
            bounds: Rect::new(0., 0., 60., 20.),
            scroll: None,
        }];
        let mut cache = tree::TreeCache::default();
        cache.prepare(&scene, 1.5).unwrap();
        let original = cache.frame.as_ref().unwrap().clone();
        scene.prepared.insert(1.5_f32.to_bits(), original.clone());

        scene.retain_primitives(
            |primitive| !matches!(primitive, Primitive::Rounded { rect, .. } if rect.x == 20.),
        );
        let filtered = scene.prepared.get(&1.5_f32.to_bits()).unwrap();
        assert_eq!(
            original.items.len(),
            3,
            "the source frame remains unchanged"
        );
        assert_eq!(filtered.items.len(), 2);
        assert_eq!(scene.layers[0].own, 0..2);
        assert_eq!(scene.layers[0].subtree_end, 2);
        assert_eq!(filtered.items[1].clip, Some(clip));
        assert_eq!(
            tree::rect(&filtered.items[0].primitive),
            tree::rect(&original.items[0].primitive)
        );
        assert_eq!(
            tree::rect(&filtered.items[1].primitive),
            tree::rect(&original.items[2].primitive)
        );
        assert!(filtered.items.iter().all(|item| item.raster.is_none()));
    }

    use super::*;
    #[test]
    fn fill_image_premultiplication_preserves_exact_lanczos_pixels() {
        use image::ImageEncoder;

        let source = image::RgbaImage::from_raw(
            3,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 20, 40, 60, 32, 90, 80, 70, 192, 200,
                180, 160, 255,
            ],
        )
        .unwrap();
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                source.as_raw(),
                source.width(),
                source.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();

        // Keep the former conversion path as the pixel-for-pixel reference.
        let decoded = image::load_from_memory(&bytes).unwrap();
        let reference = decoded
            .resize_exact(5, 3, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        let mut expected = Pixmap::new(5, 3).unwrap();
        for (dst, src) in expected
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(reference.as_raw().as_chunks::<4>().0)
        {
            let alpha = u16::from(src[3]);
            for channel in 0..3 {
                dst[channel] = ((u16::from(src[channel]) * alpha + 127) / 255) as u8;
            }
            dst[3] = src[3];
        }

        let actual = load_image(
            Path::new("wallpaper-preview.png"),
            Rect::new(0., 0., 5., 3.),
            1.,
            Some(&bytes),
            ImageFit::Fill,
            None,
        )
        .unwrap();
        assert_eq!((actual.width(), actual.height()), (5, 3));
        assert_eq!(actual.data(), expected.data());
    }
    #[test]
    fn cover_image_centers_crop_and_keeps_premultiplied_alpha() {
        use image::ImageEncoder;

        let source = image::RgbaImage::from_raw(
            4,
            2,
            vec![
                255, 0, 255, 255, 255, 0, 0, 0, 0, 255, 0, 128, 0, 0, 0, 255, 255, 255, 0, 255, 0,
                0, 255, 255, 255, 255, 255, 64, 0, 255, 255, 255,
            ],
        )
        .unwrap();
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                source.as_raw(),
                source.width(),
                source.height(),
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();

        let actual = load_image(
            Path::new("wallpaper-preview.png"),
            Rect::new(0., 0., 2., 2.),
            1.,
            Some(&bytes),
            ImageFit::Cover,
            None,
        )
        .unwrap();
        let premultiplied = |pixel: [u8; 4]| {
            let alpha = u16::from(pixel[3]);
            [
                ((u16::from(pixel[0]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[1]) * alpha + 127) / 255) as u8,
                ((u16::from(pixel[2]) * alpha + 127) / 255) as u8,
                pixel[3],
            ]
        };
        let expected = [
            premultiplied([255, 0, 0, 0]),
            premultiplied([0, 255, 0, 128]),
            premultiplied([0, 0, 255, 255]),
            premultiplied([255, 255, 255, 64]),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        assert_eq!((actual.width(), actual.height()), (2, 2));
        assert_eq!(actual.data(), expected);
    }
    #[test]
    fn a_row_resample_is_images_resize_to_the_bit() {
        // B0551: Fill's `resample` against `image`'s own resize, for each 8-bit layout and both
        // filters Fill takes: down, up, and at the same size (identical either way).
        use image::imageops::FilterType::{CatmullRom, Lanczos3};
        let source = image::RgbaImage::from_fn(61, 37, |x, y| {
            let shade = |a: u32, b: u32| (x * a + y * b) as u8;
            image::Rgba([
                shade(37, 11),
                shade(5, 53),
                shade(y, 0),
                shade(3, 7) / 2 + 100,
            ])
        });
        let source = image::DynamicImage::from(source);
        let sources: [image::DynamicImage; 4] = [
            source.to_luma8().into(),
            source.to_luma_alpha8().into(),
            source.to_rgb8().into(),
            source,
        ];
        for source in &sources {
            for (w, h, filter) in [
                (13, 7, CatmullRom),
                (40, 30, Lanczos3),
                (90, 50, Lanczos3),
                (61, 37, Lanczos3),
            ] {
                let rows = resample(source, (w, h), ImageFit::Fill);
                let image = source.resize_exact(w, h, filter).into_rgba8();
                assert!(rows == image, "{:?} {w}x{h}", source.color());
            }
        }
        // An empty source (a 12-byte PNM says 0x1) draws nothing instead of panicking the bake.
        let empty = resample(
            &image::DynamicImage::new_luma8(0, 1),
            (4, 4),
            ImageFit::Fill,
        );
        assert_eq!(empty, image::RgbaImage::new(4, 4));
        let pnm = Some(&b"P5\n0 1\n255\n"[..]);
        let rect = Rect::new(0., 0., 4., 4.);
        let pnm = load_image(Path::new("empty.pgm"), rect, 1., pnm, ImageFit::Fill, None).unwrap();
        assert!(pnm.data().iter().all(|&byte| byte == 0));
    }
    /// B0551: a cover as tiny-skia drew it before: the whole source premultiplied, then bilinear.
    fn tiny_skia_cover(source: image::RgbaImage, (w, h): (u32, u32)) -> Pixmap {
        let size = tiny_skia::IntSize::from_wh(source.width(), source.height()).unwrap();
        let (sw, sh) = (source.width() as f32, source.height() as f32);
        let mut whole = source.into_raw();
        premultiply(&mut whole, 4);
        let whole = Pixmap::from_vec(whole, size).unwrap();
        let scale = (w as f32 / sw).max(h as f32 / sh);
        let (x, y) = ((w as f32 - sw * scale) * 0.5, (h as f32 - sh * scale) * 0.5);
        let paint = PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        let mut drawn = Pixmap::new(w, h).unwrap();
        let transform = Transform::from_scale(scale, scale).post_translate(x, y);
        drawn.draw_pixmap(0, 0, whole.as_ref(), &paint, transform, None);
        drawn
    }
    #[test]
    fn a_cover_resamples_as_its_tiny_skia_draw_did() {
        // B0551: a cover samples its window from the decoded source, where it drew the whole
        // source as RGBA. Measured against that draw down, up, and 1:1 off-centre (nearest there):
        // at most 1 apart, rounding.
        use image::ImageEncoder;
        let source = image::RgbaImage::from_fn(61, 37, |x, y| {
            let shade = |a: u32, b: u32| (x * a + y * b) as u8;
            image::Rgba([
                shade(37, 11),
                shade(5, 53),
                shade(y, 0),
                shade(3, 7) / 2 + 100,
            ])
        });
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(source.as_raw(), 61, 37, image::ExtendedColorType::Rgba8)
            .unwrap();
        for (w, h) in [(20, 20), (90, 40), (30, 37), (60, 37)] {
            let rect = Rect::new(0., 0., w as f32, h as f32);
            let path = Path::new("cover-b0551.png");
            let cover = load_image(path, rect, 1., Some(&bytes), ImageFit::Cover, None).unwrap();
            let drawn = tiny_skia_cover(source.clone(), (w, h));
            let pairs = cover.data().iter().zip(drawn.data());
            let apart = pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            println!("B0551_COVER_APART size={w}x{h} max={apart}");
            assert!(apart <= 1, "{w}x{h}: {apart} apart");
        }
    }
    #[test]
    #[ignore = "release timing; the B0551 check runs it with --release"]
    fn b0551_cover_timing() {
        // B0551: a 4000x3000 photo covering 800x800 and a 50 MP one covering 1920x1080, drawn by
        // tiny-skia from the whole RGBA source (before) and by `resample` (now). Not the decode.
        for (sw, sh, w, h) in [(4000, 3000, 800, 800), (8160, 6120, 1920, 1080)] {
            let row: Vec<u8> = (0..sw)
                .flat_map(|x| [(x / 7) as u8, (x / 3) as u8, 90])
                .collect();
            let rgb = image::RgbImage::from_raw(sw, sh, row.repeat(sh as usize)).unwrap();
            let decoded = image::DynamicImage::ImageRgb8(rgb);
            let start = Instant::now();
            drop(tiny_skia_cover(decoded.to_rgba8(), (w, h)));
            let before = start.elapsed().as_secs_f64() * 1e3;
            let start = Instant::now();
            drop(resample(&decoded, (w, h), ImageFit::Cover));
            let now = start.elapsed().as_secs_f64() * 1e3;
            println!(
                "B0551_COVER_TIMING {sw}x{sh}->{w}x{h} tiny_skia_ms={before:.1} resample_ms={now:.1}"
            );
        }
    }
    #[test]
    fn polygon_image_mask_clears_pixels_outside_hexagon() {
        let mut image = Pixmap::new(20, 20).unwrap();
        image.fill(tiny_skia::Color::WHITE);
        apply_polygon_clip(
            &mut image,
            &[
                [0.25, 0.],
                [0.75, 0.],
                [1., 0.5],
                [0.75, 1.],
                [0.25, 1.],
                [0., 0.5],
            ],
        )
        .unwrap();
        let pixel = |x: usize, y: usize| image.pixels()[y * 20 + x].alpha();
        assert_eq!(pixel(10, 10), 255);
        assert_eq!(pixel(0, 0), 0);
        assert_eq!(pixel(19, 0), 0);
    }
    #[test]
    fn wrapped_text_lines_caret_and_vertical_moves() {
        let scene = font_pool_scene();
        let family = "IBM Plex Sans";
        assert_eq!(text_lines(&scene, "", family, 16., 200.).unwrap(), 1);
        assert_eq!(
            text_lines(&scene, "a\nb\n\nc", family, 16., 200.).unwrap(),
            4
        );
        let long = "word ".repeat(40);
        let lines = text_lines(&scene, &long, family, 16., 120.).unwrap();
        assert!(lines > 8, "{lines}");
        // The caret of a boundary after a break sits lower and nearer the left edge.
        let (x0, y0) = text_caret(&scene, "ab\ncd", 1, family, 16., 200.).unwrap();
        let (x1, y1) = text_caret(&scene, "ab\ncd", 4, family, 16., 200.).unwrap();
        assert!(x0 > 0. && x1 > 0. && y1 > y0);
        // Down from the first line lands on the second, up returns to the first.
        let down = text_vertical(&scene, "ab\ncd", 1, false, family, 16., 200.).unwrap();
        assert!((3..=5).contains(&down));
        let up = text_vertical(&scene, "ab\ncd", down, true, family, 16., 200.).unwrap();
        assert!(up <= 2);
        assert_eq!(
            text_vertical(&scene, "ab\ncd", 1, true, family, 16., 200.).unwrap(),
            0
        );
        assert_eq!(
            text_vertical(&scene, "ab\ncd", 4, false, family, 16., 200.).unwrap(),
            5
        );
        // A selection across two lines yields one rectangle per line.
        let rects = text_selection(&scene, "ab\ncd", 1, 4, family, 16., 200.).unwrap();
        assert_eq!(rects.len(), 2);
        assert!(rects[1].y > rects[0].y);
    }
    /// B0067: a revealing panel's fill and shadow shrink with the progress (rounded on the growing edge, shadow following)
    /// while its content stays put under the window, and full progress restores the open-state shapes exactly.
    #[test]
    fn reveal_reshapes_the_body_and_its_shadow_and_restores_them() {
        let body = Rect::new(32., 32., 300., 200.);
        let mut scene = font_pool_scene();
        scene.primitives = vec![
            Primitive::Shadow {
                rect: Rect::new(2., 2., 360., 260.),
                radius: 18.,
                blur: 10.,
                spread: 0.,
                dy: 0.,
                alpha: 1.,
            },
            Primitive::Rounded {
                rect: body,
                radius: 18.,
                fill: [1, 2, 3, 255],
                border: None,
                radial: None,
            },
            Primitive::Text {
                rect: Rect::new(40., 40., 100., 20.),
                text: "x".into(),
                family: "IBM Plex Sans".into(),
                size: 14.,
                color: [9, 9, 9, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            },
        ];
        scene.motion = Some(Motion {
            id: "m".into(),
            open: true,
            duration: 0.36,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(0.5);
        let Primitive::Rounded { rect, radius, .. } = &scene.primitives[1] else {
            panic!()
        };
        assert_eq!((rect.y, rect.h, *radius), (32., 100., 18.));
        let Primitive::Shadow { rect, .. } = &scene.primitives[0] else {
            panic!()
        };
        assert_eq!((rect.y, rect.h), (2., 160.));
        // The shapes are not clipped (they were reshaped); the content is, to the revealed window.
        assert!(scene.clip_at(0).is_none() && scene.clip_at(1).is_none());
        let window = scene.clip_at(2).unwrap();
        assert!((window.y + window.h - 132.).abs() < 0.01, "{window:?}");
        // Applying again from a different progress starts from the open-state shapes, not the previous frame.
        scene.reveal(0.25);
        let Primitive::Rounded { rect, .. } = &scene.primitives[1] else {
            panic!()
        };
        assert_eq!(rect.h, 50.);
        scene.reveal(1.);
        let Primitive::Rounded { rect, .. } = &scene.primitives[1] else {
            panic!()
        };
        assert_eq!(*rect, body);
        assert!(scene.clip_at(2).is_none());
    }
    /// A joined box (50,40,100,60) with 12 px fillets at `edge`, as layout emits it, revealing from that edge.
    fn filleted_scene(edge: bead_core::Edge) -> Scene {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        let body = Rect::new(50., 40., 100., 60.);
        let (joined, fillets) = match edge {
            Top => (Rect::new(50., 28., 100., 72.), [(38., 40.), (150., 40.)]),
            Bottom => (Rect::new(50., 40., 100., 72.), [(38., 88.), (150., 88.)]),
            Left => (Rect::new(38., 40., 112., 60.), [(50., 28.), (50., 100.)]),
            Right => (Rect::new(50., 40., 112., 60.), [(138., 28.), (138., 100.)]),
        };
        let mut scene = font_pool_scene();
        scene.bounds = Rect::new(0., 0., 200., 140.);
        scene.primitives = vec![Primitive::Rounded {
            rect: joined,
            radius: 12.,
            fill: [10, 20, 30, 255],
            border: None,
            radial: None,
        }];
        scene
            .primitives
            .extend(fillets.map(|(x, y)| Primitive::Polyline {
                rect: Rect::new(x, y, 12., 12.),
                points: vec![[1., 0.], [0., 0.], [1., 1.]],
                closed: true,
                stroke_width: 0.,
                color: [0; 4],
                round_caps: false,
                fill: Some([10, 20, 30, 255]),
            }));
        scene.layers = vec![SceneLayer {
            id: "body".into(),
            parent: None,
            own: 0..3,
            subtree_end: 3,
            bounds: body,
            scroll: None,
        }];
        scene.motion = Some(Motion {
            id: "fillet-reveal".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: Some(body),
            origin: None,
        });
        scene
    }
    fn fillet_rects(scene: &Scene) -> Vec<(f32, f32, f32, f32)> {
        scene.primitives[1..]
            .iter()
            .map(|p| match p {
                Primitive::Polyline { rect, .. } => (rect.x, rect.y, rect.w, rect.h),
                _ => unreachable!(),
            })
            .collect()
    }
    /// B0499b: the right-joined, filleted body (50,40,100,60) of a side lip's panel (a control centre), morphing
    /// from its lip (146,90,4,40) at the body's right edge, which reaches below the body; plus one content box.
    fn morph_scene() -> Scene {
        let mut scene = filleted_scene(bead_core::Edge::Right);
        scene.clips.insert(0, Rect::new(50., 40., 100., 60.)); // layout's joined clip, flush with the body
        scene.primitives.push(Primitive::rounded(
            Rect::new(60., 50., 80., 40.),
            4.,
            [200, 100, 50, 255],
        ));
        scene.motion.as_mut().unwrap().origin = Some((Rect::new(146., 90., 4., 40.), 2.));
        scene
    }
    #[test]
    fn a_morph_grows_out_of_its_origin_into_the_body_and_a_close_retraces_it() {
        let (lip, body) = (
            Rect::new(146., 90., 4., 40.),
            Rect::new(50., 40., 100., 60.),
        );
        let rest = morph_scene();
        let radius = |scene: &Scene| match scene.primitives[0] {
            Primitive::Rounded { radius, .. } => radius,
            _ => unreachable!(),
        };
        let mut last: Option<Rect> = None;
        for progress in [0., 0.05, 0.25, 0.5, 0.75, 0.95, 1.] {
            let mut scene = rest.clone();
            scene.reveal(progress);
            let posed = scene.posed_body().unwrap();
            if progress == 0. {
                assert_eq!(
                    (posed, radius(&scene)),
                    (lip, 2.),
                    "the first pose is the origin"
                );
            }
            if progress == 1. {
                assert_eq!(
                    (posed, radius(&scene)),
                    (body, 12.),
                    "the last pose is the body"
                );
                assert_eq!(
                    serde_json::to_vec(&scene.primitives).unwrap(),
                    serde_json::to_vec(&rest.primitives).unwrap()
                );
            }
            // Each edge moves one way, from the origin's to the body's.
            if let Some(last) = last {
                assert!(posed.x <= last.x && posed.y <= last.y, "{progress}");
                assert!(
                    posed.w >= last.w && posed.y + posed.h <= last.y + last.h,
                    "{progress}"
                );
                assert!(
                    (posed.x + posed.w - 150.).abs() < 1e-3,
                    "{progress}: flush at its edge"
                );
            }
            last = Some(posed);
            // The joined fill's clip morphs with it, so its joined edge stays square on the posed body.
            let clip = scene.clip_at(0).unwrap();
            let off = [
                clip.x - posed.x,
                clip.y - posed.y,
                clip.w - posed.w,
                clip.h - posed.h,
            ];
            assert!(off.iter().all(|d| d.abs() < 1e-3), "{progress}: {off:?}");
            // Fillets stay attached above and below the posed body's joined corners, capped by its width.
            let w = 12f32.min(posed.w);
            let fillets = fillet_rects(&Scene {
                primitives: scene.primitives[..3].to_vec(),
                ..scene.clone()
            });
            let expected = [
                (150. - w, posed.y - 12., w, 12.),
                (150. - w, posed.y + posed.h, w, 12.),
            ];
            for ((x, y, fw, fh), (ex, ey, ew, eh)) in fillets.into_iter().zip(expected) {
                let off = [x - ex, y - ey, fw - ew, fh - eh].map(f32::abs);
                assert!(off.iter().all(|d| *d < 1e-3), "{progress}: {off:?}");
            }
            // Content rides the posed body's centre and is clipped to it.
            let (dx, dy) = scene.content_offset(3);
            let centre = |r: Rect| (r.x + r.w / 2., r.y + r.h / 2.);
            let (cx, cy) = centre(Rect::new(60. + dx, 50. + dy, 80., 40.));
            let (px, py) = centre(posed);
            assert!(
                (cx - px).abs() < 1e-3 && (cy - py).abs() < 1e-3,
                "{progress}"
            );
            if progress < 1. {
                assert_eq!(scene.clip_at(3), Some(posed), "{progress}");
            }
        }
        // A close retraces the open: the same primitives, clips and content from either direction.
        let (mut closing, mut fresh) = (rest.clone(), rest.clone());
        for progress in [1., 0.6, 0.3] {
            closing.reveal(progress);
        }
        fresh.reveal(0.3);
        assert_eq!(
            serde_json::to_vec(&closing.primitives).unwrap(),
            serde_json::to_vec(&fresh.primitives).unwrap()
        );
        assert_eq!(closing.clip_at(0), fresh.clip_at(0));
        assert_eq!(closing.content_offset(3), fresh.content_offset(3));
    }
    #[test]
    fn a_morph_midway_paints_like_a_static_layout_at_its_interpolated_rect() {
        // Half-way, the pose is (98,65,52,50) with radius 7; content moves by (24,20).
        let mut scene = morph_scene();
        scene.reveal(0.5);
        let posed = Rect::new(98., 65., 52., 50.);
        assert_eq!(scene.posed_body(), Some(posed));
        let mut reference = morph_scene();
        reference.motion = None;
        reference.primitives[0] =
            Primitive::rounded(Rect::new(98., 65., 64., 50.), 7., [10, 20, 30, 255]);
        for (i, y) in [(1, 53.), (2, 115.)] {
            if let Primitive::Polyline { rect, .. } = &mut reference.primitives[i] {
                *rect = Rect::new(138., y, 12., 12.);
            }
        }
        reference.primitives[3] = reference.primitives[3].translated(24., 20.);
        reference.clips = [(0, posed), (3, posed)].into();
        let paint = |scene: &Scene| {
            let mut pixels = vec![0; 200 * 140 * 4];
            let mut renderer = tree::TreeCpuRenderer::default();
            renderer.prepare(scene, 1.).unwrap();
            let target = ShmTarget {
                bytes: &mut pixels,
                width: 200,
                height: 140,
                scale: 1.,
                format: PixelFormat::Rgba,
            };
            renderer
                .render(scene, target, Damage::full(200, 140))
                .unwrap();
            pixels
        };
        let (morph, still) = (paint(&scene), paint(&reference));
        assert!(
            still.chunks(4).filter(|p| p[3] > 0).count() > 2000,
            "the reference draws"
        );
        let worst = morph.iter().zip(&still).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(2), "worst channel difference {worst:?}");
    }
    #[test]
    fn fillets_stay_on_the_bodys_sides_capped_by_its_open_height_and_a_close_retraces_them() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        for edge in [Top, Bottom, Left, Right] {
            let rest = filleted_scene(edge);
            let at = |scene: &Scene, i: usize| fillet_rects(scene)[i];
            // B0508: below 24 px (fillet + radius) the fillet and the body's radius share the open depth.
            let k = |open: f32| (open / 24.).min(1.);
            for progress in [0., 0.05, 0.5, 1.] {
                let mut scene = rest.clone();
                scene.reveal(progress);
                assert_eq!(
                    scene.motion.as_ref().unwrap().parts.len(),
                    3,
                    "{edge:?}: body and both fillets"
                );
                for i in 0..2 {
                    let (x, y, w, h) = at(&rest, i);
                    // Along the growth axis: at most the fillet's size, flat against the body's edge side.
                    let expected = match edge {
                        Top => (x, 40., w, 12. * k(60. * progress)),
                        Bottom => (
                            x,
                            100. - 12. * k(60. * progress),
                            w,
                            12. * k(60. * progress),
                        ),
                        Left => (50., y, 12. * k(100. * progress), h),
                        Right => (
                            150. - 12. * k(100. * progress),
                            y,
                            12. * k(100. * progress),
                            h,
                        ),
                    };
                    assert_eq!(at(&scene, i), expected, "{edge:?} at {progress}");
                }
                // The body's own fill (joined extension included) still follows the reveal.
                let Primitive::Rounded { rect, radius, .. } = &scene.primitives[0] else {
                    unreachable!()
                };
                let body = Scene::revealed(Rect::new(50., 40., 100., 60.), edge, progress);
                let (ext_y, ext_x) = (matches!(edge, Top | Bottom), matches!(edge, Left | Right));
                let depth = if ext_y { body.h } else { body.w };
                assert_eq!(
                    *radius,
                    12. * k(depth),
                    "{edge:?} at {progress}: the leading radius"
                );
                assert!(
                    24. * k(depth) <= depth + 1e-3,
                    "{edge:?} at {progress}: both fit"
                );
                assert_eq!(
                    (rect.w, rect.h),
                    (
                        body.w + if ext_x { 12. } else { 0. },
                        body.h + if ext_y { 12. } else { 0. }
                    ),
                    "{edge:?} at {progress}"
                );
            }
            // A close retraces the open: the same pose from either direction, and the open-state shapes at 1.
            let (mut closing, mut fresh) = (rest.clone(), rest.clone());
            for progress in [1., 0.6, 0.3] {
                closing.reveal(progress);
            }
            fresh.reveal(0.3);
            assert_eq!(
                serde_json::to_vec(&closing.primitives).unwrap(),
                serde_json::to_vec(&fresh.primitives).unwrap(),
                "{edge:?}"
            );
            closing.reveal(1.);
            assert_eq!(
                serde_json::to_vec(&closing.primitives).unwrap(),
                serde_json::to_vec(&rest.primitives).unwrap(),
                "{edge:?}"
            );
        }
    }
    fn near_rect(a: Rect, b: Rect) -> bool {
        [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h]
            .iter()
            .all(|d| d.abs() < 1e-3)
    }
    /// B0506, a control centre: a right-joined full-span body sliding out with its content, and a concave fillet
    /// at its LEADING top corner (left of it, under a top strip), which rides the leading edge and is no wider
    /// than the body is open.
    #[test]
    fn a_leading_corner_fillet_rides_the_leading_edge_of_a_full_span_reveal() {
        let mut rest = filleted_scene(bead_core::Edge::Right);
        rest.primitives.push(Primitive::Polyline {
            rect: Rect::new(38., 40., 12., 12.),
            points: vec![[0., 0.], [1., 0.], [1., 1.]],
            closed: true,
            stroke_width: 0.,
            color: [0; 4],
            round_caps: false,
            fill: Some([10, 20, 30, 255]),
        });
        rest.layers[0].own = 0..4;
        rest.layers[0].subtree_end = 4;
        rest.motion.as_mut().unwrap().slide_distance = Some(100.);
        for progress in [0., 0.05, 0.1, 0.5, 1.] {
            let mut scene = rest.clone();
            scene.reveal(progress);
            let (open, Primitive::Polyline { rect, .. }) = (100. * progress, &scene.primitives[3])
            else {
                unreachable!()
            };
            let w = 12. * (open / 24.).min(1.); // B0508: it shares the open depth with the corner radius
            let expected = Rect::new(150. - open - w, 40., w, 12.);
            assert!(
                near_rect(*rect, expected),
                "{progress}: {rect:?} vs {expected:?}"
            );
            assert_eq!(scene.content_offset(3), (0., 0.), "a part, not content");
        }
    }
    /// B0507: content sliding out of a top edge (slide = the body's depth) is never drawn behind the joined edge,
    /// over the bar; on every edge the window is flush with the body on its joined side only.
    #[test]
    fn content_still_to_slide_out_stays_behind_the_joined_edge() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        let body = Rect::new(50., 40., 100., 60.);
        let mut rest = font_pool_scene();
        rest.bounds = Rect::new(0., 0., 200., 140.);
        rest.primitives = vec![
            Primitive::rounded(body, 12., [10, 20, 30, 255]),
            Primitive::rounded(Rect::new(55., 45., 90., 50.), 0., [200, 0, 0, 255]),
        ];
        rest.motion = filleted_scene(Top).motion;
        rest.motion.as_mut().unwrap().slide_distance = Some(60.);
        for progress in [0., 0.25, 0.5, 0.75] {
            let mut scene = rest.clone();
            scene.reveal(progress);
            let mut pixels = vec![0; 200 * 140 * 4];
            let mut renderer = tree::TreeCpuRenderer::default();
            renderer.prepare(&scene, 1.).unwrap();
            let target = ShmTarget {
                bytes: &mut pixels,
                width: 200,
                height: 140,
                scale: 1.,
                format: PixelFormat::Rgba,
            };
            renderer
                .render(&scene, target, Damage::full(200, 140))
                .unwrap();
            let red = |rows: &[u8]| rows.chunks(4).filter(|p| p[0] > 100).count();
            let (above, below) = pixels.split_at(40 * 200 * 4);
            assert_eq!(red(above), 0, "{progress}: content over the bar");
            assert!(
                progress < 0.25 || red(below) > 0,
                "{progress}: content shows"
            );
        }
        for edge in [Top, Bottom, Left, Right] {
            let mut scene = rest.clone();
            scene.motion.as_mut().unwrap().edge = edge;
            let w = scene.reveal_window_at(0.5).unwrap();
            let joined = match edge {
                Top => w.y - body.y,
                Bottom => (w.y + w.h) - (body.y + body.h),
                Left => w.x - body.x,
                Right => (w.x + w.w) - (body.x + body.w),
            };
            assert_eq!(joined, 0., "{edge:?}: flush at the joined edge");
            assert!(w.w.max(w.h) > 4000., "{edge:?}: slack on the other sides");
        }
    }
    /// B0506: a card's nine-slice border images move with its body as it slides out of its top edge: the joined
    /// corners and edge stay, the far ones ride the leading edge, the side strips stretch; content stays content.
    #[test]
    fn a_cards_border_pieces_follow_its_revealing_body() {
        let body = Rect::new(50., 40., 100., 60.);
        let mut rest = font_pool_scene();
        rest.bounds = Rect::new(0., 0., 200., 140.);
        rest.primitives = vec![Primitive::rounded(body, 12., [10, 20, 30, 255])];
        let pieces = [
            (50., 40., 12., 12.),
            (138., 40., 12., 12.),
            (50., 88., 12., 12.),
            (138., 88., 12., 12.),
            (61., 40., 78., 2.),
            (61., 98., 78., 2.),
            (50., 51., 2., 38.),
            (148., 51., 2., 38.),
        ];
        let image = |(x, y, w, h)| Primitive::image(Rect::new(x, y, w, h), "piece.svg");
        rest.primitives.extend(pieces.map(image));
        // Content: a padded image, and a full-width header thicker than the corner radius.
        rest.primitives.push(image((60., 50., 40., 30.)));
        rest.primitives.push(image((50., 40., 100., 20.)));
        rest.motion = filleted_scene(bead_core::Edge::Top).motion;
        rest.motion.as_mut().unwrap().slide_distance = Some(60.);
        for progress in [0., 0.1, 0.5, 1.] {
            let mut scene = rest.clone();
            scene.reveal(progress);
            let open = 60. * progress;
            // B0508: below 2R = 24 px everything scales by k, so a corner's arc is the fill's clamped corner.
            let k = (open / 24.).min(1.);
            let (end, c, t, o) = (40. + open, 12. * k, 2f32.min(open), 11. * k);
            assert!(
                (c - 12f32.min(open / 2.)).abs() < 1e-3,
                "the fill's clamped radius"
            );
            let expected = [
                (50., 40., c, c),
                (150. - c, 40., c, c),
                (50., end - c, c, c),
                (150. - c, end - c, c, c),
                // B0509: the strips keep their 2 px border, capped by the open depth across the growing edge.
                (50. + o, 40., 100. - 2. * o, t),
                (50. + o, end - t, 100. - 2. * o, t),
                (50., 40. + o, 2., (open - 2. * o).max(0.)),
                (148., 40. + o, 2., (open - 2. * o).max(0.)),
            ];
            for (i, (x, y, w, h)) in expected.into_iter().enumerate() {
                let Primitive::Image { rect, opacity, .. } = &scene.primitives[i + 1] else {
                    unreachable!()
                };
                let e = Rect::new(x, y, w, h);
                assert!(
                    near_rect(*rect, e),
                    "piece {i} at {progress}: {rect:?} vs {e:?}"
                );
                assert_eq!(scene.content_offset(i + 1), (0., 0.), "piece {i} is a part");
                // At the very start a piece has no size and draws nothing.
                assert_eq!(*opacity, if progress == 0. { 0. } else { 1. }, "piece {i}");
            }
            let parts = &scene.motion.as_ref().unwrap().parts;
            assert!(
                parts.iter().all(|(i, _)| *i < 9),
                "content images stay content"
            );
        }
    }
    /// B0504: fillets laid out 1 px behind the joined edge (into a frame's rim) stay 1 px behind the posed edge.
    #[test]
    fn fillets_keep_their_offset_behind_the_joined_edge_through_a_reveal_and_a_morph() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        let scenes = [Top, Bottom, Left, Right].map(filleted_scene);
        for rest in scenes.into_iter().chain([morph_scene()]) {
            let edge = rest.motion.as_ref().unwrap().edge;
            let (dx, dy) = edge.inward();
            let mut behind = rest.clone();
            for p in &mut behind.primitives[1..3] {
                if let Primitive::Polyline { rect, .. } = p {
                    *rect = rect.translated(-dx, -dy);
                }
            }
            for progress in [0., 0.05, 0.5, 1.] {
                let (mut flush, mut moved) = (rest.clone(), behind.clone());
                flush.reveal(progress);
                moved.reveal(progress);
                let fillets = |s: &Scene| -> Vec<Rect> {
                    s.primitives[1..3]
                        .iter()
                        .map(|p| match p {
                            Primitive::Polyline { rect, .. } => *rect,
                            _ => unreachable!(),
                        })
                        .collect()
                };
                for (m, f) in fillets(&moved).into_iter().zip(fillets(&flush)) {
                    let e = f.translated(-dx, -dy);
                    let near = [m.x - e.x, m.y - e.y, m.w - e.w, m.h - e.h];
                    assert!(
                        near.iter().all(|d| d.abs() < 1e-3),
                        "{edge:?} at {progress}: {m:?} vs {e:?}"
                    );
                }
            }
        }
    }
    /// B0504: without a trigger, a trigger body grows out of the centre of its joined edge, a zero-size point.
    #[test]
    fn a_trigger_body_without_a_trigger_grows_out_of_its_joined_edge_centre() {
        use bead_core::Edge::{Bottom, Left, Right, Top};
        let body = Rect::new(50., 40., 100., 60.);
        for (edge, (x, y)) in [
            (Top, (100., 40.)),
            (Bottom, (100., 100.)),
            (Left, (50., 70.)),
            (Right, (150., 70.)),
        ] {
            let mut scene = filleted_scene(edge);
            let origin = scene.edge_origin();
            assert_eq!(origin, Some((Rect::new(x, y, 0., 0.), 0.)), "{edge:?}");
            scene.motion.as_mut().unwrap().origin = origin;
            let (mut first, mut last) = (scene.clone(), scene);
            first.reveal(0.);
            last.reveal(1.);
            assert_eq!(
                first.posed_body(),
                Some(Rect::new(x, y, 0., 0.)),
                "{edge:?}"
            );
            assert_eq!(last.posed_body(), Some(body), "{edge:?}");
        }
    }
    #[test]
    fn sliding_reveal_keeps_content_rasters_and_clips_at_the_join() -> Result<()> {
        let mut scene = font_pool_scene();
        scene.bounds = Rect::new(0., 0., 164., 264.);
        scene.primitives = vec![
            Primitive::Rounded {
                rect: Rect::new(32., 32., 100., 200.),
                radius: 12.,
                fill: [10, 20, 30, 255],
                border: None,
                radial: None,
            },
            Primitive::Text {
                rect: Rect::new(40., 40., 40., 20.),
                text: "Retained".into(),
                family: "IBM Plex Sans".into(),
                size: 13.,
                weight: 400,
                align: None,
                color: [200, 0, 0, 255],
                shadow: None,
                features: Vec::new(),
            },
            Primitive::Arc {
                rect: Rect::new(40., 80., 40., 40.),
                start_angle: -90.,
                sweep_angle: 210.,
                stroke_width: 4.,
                color: [0, 200, 0, 255],
                round_caps: true,
            },
        ];
        scene.clips.insert(1, Rect::new(40., 40., 40., 20.));
        scene.clips.insert(2, Rect::new(40., 80., 40., 40.));
        scene.motion = Some(Motion {
            id: "slide-reveal".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Bottom,
            slide_distance: Some(200.),
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        let original = serde_json::to_vec(&scene.primitives)?;
        let mut cache = tree::TreeCache::default();
        cache.prepare(&scene, 1.5)?;
        let prepared = cache.frame.clone().unwrap();
        for progress in [0.25, 0.75, 0.5, 1.] {
            scene.reveal(progress);
            let (dx, dy) = scene.content_offset(1);
            assert_eq!((dx, dy), (0., 200. * (1. - progress)));
            assert_eq!(scene.content_offset(0), (0., 0.), "body stays joined");
            let mut direct = tree::TreeCache::default();
            direct.prepare(&scene, 1.5)?;
            scene.prepared.insert(1.5_f32.to_bits(), prepared.clone());
            cache.prepare(&scene, 1.5)?;
            let from_worker = cache.frame.as_ref().unwrap();
            let direct = direct.frame.as_ref().unwrap();
            assert_eq!(
                serde_json::to_vec(&from_worker.items[1].primitive)?,
                serde_json::to_vec(&direct.items[1].primitive)?
            );
            assert_eq!(from_worker.items[1].clip, direct.items[1].clip);
            assert_eq!(
                serde_json::to_vec(&from_worker.items[2].primitive)?,
                serde_json::to_vec(&direct.items[2].primitive)?
            );
            assert_eq!(from_worker.items[2].clip, direct.items[2].clip);
            assert_eq!(tree::rect(&from_worker.items[2].primitive).y, 80. + dy);
            assert!(
                from_worker.items[2].raster.is_none(),
                "arc stays directly painted"
            );
            assert!(
                std::sync::Arc::ptr_eq(
                    from_worker.items[1].raster.as_ref().unwrap(),
                    prepared.items[1].raster.as_ref().unwrap(),
                ),
                "motion must reuse the worker's glyph raster"
            );
            assert_eq!(tree::rect(&from_worker.items[1].primitive).y, 40. + dy);
            if progress < 1. {
                // A frame already baked at this pose must not apply the content slide twice.
                scene.prepared.insert(1.5_f32.to_bits(), direct.clone());
                cache.prepare(&scene, 1.5)?;
                let rebaked = cache.frame.as_ref().unwrap();
                assert_eq!(
                    tree::rect(&rebaked.items[1].primitive),
                    tree::rect(&direct.items[1].primitive)
                );
                assert_eq!(rebaked.items[1].clip, direct.items[1].clip);
                assert_eq!(
                    tree::rect(&rebaked.items[2].primitive),
                    tree::rect(&direct.items[2].primitive)
                );
                assert_eq!(rebaked.items[2].clip, direct.items[2].clip);
            }
            scene.prepared.clear();
        }
        assert_eq!(serde_json::to_vec(&scene.primitives)?, original);
        Ok(())
    }

    /// B0279: the posed body (what an attached edge tab rides) keeps its anchor side and grows its inner
    /// edge with the progress under a reveal (with or without a slide distance, B0431), and moves whole
    /// with a plain slide, opening and closing alike.
    #[test]
    fn posed_body_tracks_the_revealed_inner_edge_and_the_slid_scene() {
        use bead_core::Edge;
        let body = Rect::new(32., 32., 300., 200.);
        let mut scene = Scene::empty(364., 264.);
        scene.offset = (10., 20.);
        scene.primitives = vec![Primitive::Rounded {
            rect: body,
            radius: 18.,
            fill: [1, 2, 3, 255],
            border: None,
            radial: None,
        }];
        let motion = |edge, reveal, slide_distance| Motion {
            id: "m".into(),
            open: true,
            duration: 0.3,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge,
            slide_distance,
            scale_from: None,
            fade: false,
            reveal,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: Some(body),
            origin: None,
        };
        for (edge, slide) in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right]
            .into_iter()
            .flat_map(|edge| [(edge, None), (edge, Some(300.))])
        {
            scene.motion = Some(motion(edge, true, slide));
            scene.offset = (10., 20.);
            for opening in [true, false] {
                for p in [0., 0.25, 0.5, 1.] {
                    scene.panel_offset(p, opening);
                    let posed = scene.posed_body().unwrap();
                    let expected = match edge {
                        Edge::Top => Rect::new(42., 52., 300., 200. * p),
                        Edge::Bottom => Rect::new(42., 52. + 200. * (1. - p), 300., 200. * p),
                        Edge::Left => Rect::new(42., 52., 300. * p, 200.),
                        Edge::Right => Rect::new(42. + 300. * (1. - p), 52., 300. * p, 200.),
                    };
                    assert_eq!(posed, expected, "{edge:?} {slide:?} open={opening} p={p}");
                }
            }
            // A plain slide's close moves the whole body with the scene offset the presenter sets.
            scene.motion = Some(motion(edge, false, Some(300.)));
            let (dx, dy) = scene.panel_offset(0.5, false);
            scene.offset = (10. + dx, 20. + dy);
            assert_eq!(
                scene.posed_body().unwrap(),
                Rect::new(42. + dx, 52. + dy, 300., 200.),
                "{edge:?} slide"
            );
            assert!(dx != 0. || dy != 0.);
        }
    }

    /// B0431: a reveal with a slide distance (a launcher on the bottom edge, a docked side panel) closes
    /// as its open reversed: at each progress the close pose is the open pose, pixel for pixel (body shrunk
    /// into its edge, content slid back behind the reveal window), with no scene travel.
    #[test]
    fn sliding_reveal_close_is_the_open_pose_for_pose() {
        use bead_core::Edge;
        let body = Rect::new(32., 32., 300., 200.);
        let paint = |scene: &Scene| {
            let mut pixels = vec![0; 364 * 264 * 4];
            let mut renderer = tree::TreeCpuRenderer::default();
            renderer.prepare_on_ui(scene, 1.).unwrap();
            let target = ShmTarget {
                bytes: &mut pixels,
                width: 364,
                height: 264,
                scale: 1.,
                format: PixelFormat::Rgba,
            };
            renderer
                .render(scene, target, Damage::full(364, 264))
                .unwrap();
            pixels
        };
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            let mut scene = Scene::empty(364., 264.);
            scene.primitives = vec![
                Primitive::Rounded {
                    rect: body,
                    radius: 18.,
                    fill: [1, 2, 3, 255],
                    border: Some(([200, 100, 50, 255], 2.)),
                    radial: None,
                },
                // Content along the body's bottom, like a launcher's search field.
                Primitive::Rounded {
                    rect: Rect::new(48., 180., 268., 40.),
                    radius: 6.,
                    fill: [90, 80, 40, 255],
                    border: None,
                    radial: None,
                },
            ];
            scene.motion = Some(Motion {
                id: "m".into(),
                open: true,
                duration: 0.3,
                return_duration: None,
                return_curve: None,
                auto_open: false,
                spring: false,
                curve: None,
                edge,
                slide_distance: Some(200.),
                scale_from: None,
                fade: false,
                reveal: true,
                progress: 1.,
                parts: Vec::new(),
                art: None,
                body: None,
                origin: None,
            });
            for progress in [0.75, 0.5, 0.25, 0.02] {
                let tag = format!("{edge:?} {progress}");
                let (mut open, mut close) = (scene.clone(), scene.clone());
                assert_eq!(open.panel_offset(progress, true), (0., 0.));
                let travel = close.panel_offset(progress, false);
                assert_eq!(travel, (0., 0.), "{tag}: no scene travel");
                let shrunk = Scene::revealed(body, edge, progress);
                assert_eq!(close.posed_body(), Some(shrunk), "{tag}: into its edge");
                assert_eq!(close.posed_body(), open.posed_body(), "{tag}");
                assert_ne!(close.content_offset(1), (0., 0.), "{tag}: content slides");
                assert_eq!(close.content_offset(1), open.content_offset(1), "{tag}");
                assert_eq!(close.clip_at(1), open.clip_at(1), "{tag}");
                assert_eq!(
                    serde_json::to_vec(&close.primitives).unwrap(),
                    serde_json::to_vec(&open.primitives).unwrap(),
                    "{tag}"
                );
                assert!(paint(&close) == paint(&open), "{tag}: pixels differ");
            }
        }
    }

    /// B0277: a reveal close with no slide distance mirrors the open (the body shrinks back into its anchor
    /// edge, plane offset 0), so no border, shadow or corner can travel across the surface.
    #[test]
    fn reveal_close_mirrors_the_open_and_settles_into_every_anchor_edge() {
        use bead_core::Edge;
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            let mut scene = Scene::empty(364., 264.);
            scene.primitives = vec![
                Primitive::Shadow {
                    rect: Rect::new(2., 2., 360., 260.),
                    radius: 18.,
                    blur: 10.,
                    spread: 0.,
                    dy: 0.,
                    alpha: 1.,
                },
                Primitive::Rounded {
                    rect: Rect::new(32., 32., 300., 200.),
                    radius: 18.,
                    fill: [1, 2, 3, 255],
                    border: Some(([200, 100, 50, 255], 2.)),
                    radial: None,
                },
            ];
            scene.motion = Some(Motion {
                id: "m".into(),
                open: true,
                duration: 0.3,
                return_duration: None,
                return_curve: None,
                auto_open: false,
                spring: false,
                curve: None,
                edge,
                slide_distance: None,
                scale_from: None,
                fade: false,
                reveal: true,
                progress: 1.,
                parts: Vec::new(),
                art: None,
                body: None,
                origin: None,
            });
            for progress in [1., 0.75, 0.5, 0.25, 0.01, 0.] {
                let (mut open, mut close) = (scene.clone(), scene.clone());
                assert_eq!(open.panel_offset(progress, true), (0., 0.));
                assert_eq!(close.panel_offset(progress, false), (0., 0.), "{edge:?}");
                assert_eq!(
                    serde_json::to_vec(&open.primitives).unwrap(),
                    serde_json::to_vec(&close.primitives).unwrap(),
                    "{edge:?} {progress}"
                );
                assert_eq!(open.reveal_window(), close.reveal_window());
                assert_eq!(open.clip_at(5), close.clip_at(5));
            }
            // The last close frame is hidden by opacity; the frames before it keep every
            // border, shadow and corner pixel within the shrinking body at its anchor edge.
            assert_eq!(scene.motion.as_ref().unwrap().opacity(0.), 0.);
            let body = Rect::new(32., 32., 300., 200.);
            for progress in [0.5, 0.1, 0.02] {
                let mut posed = scene.clone();
                posed.panel_offset(progress, false);
                posed.motion = None;
                let mut pixels = vec![0; 364 * 264 * 4];
                let mut renderer = tree::TreeCpuRenderer::default();
                renderer.prepare(&posed, 1.).unwrap();
                renderer
                    .render(
                        &posed,
                        ShmTarget {
                            bytes: &mut pixels,
                            width: 364,
                            height: 264,
                            scale: 1.,
                            format: PixelFormat::Rgba,
                        },
                        Damage::full(364, 264),
                    )
                    .unwrap();
                // Body plus its 30 px shadow reach and blur.
                let allowed = Scene::revealed(body, edge, progress);
                let allowed = Rect::new(
                    allowed.x - 40.,
                    allowed.y - 40.,
                    allowed.w + 80.,
                    allowed.h + 80.,
                );
                for (i, pixel) in pixels.chunks(4).enumerate() {
                    let (x, y) = ((i % 364) as f32 + 0.5, (i / 364) as f32 + 0.5);
                    assert!(
                        pixel[3] == 0
                            || (x >= allowed.x
                                && x <= allowed.x + allowed.w
                                && y >= allowed.y
                                && y <= allowed.y + allowed.h),
                        "{edge:?} {progress}: ink at ({x}, {y}) outside the revealed body"
                    );
                }
            }
        }
    }

    /// B0431: a sliding reveal's close (once a whole-scene slide, eed9aa56) is the open reversed at
    /// 120 Hz: no scene travel, the body shrinks into its edge, still accelerating to the end.
    #[test]
    fn revealing_panel_close_shrinks_into_its_edge_at_120_hz() {
        let body = Rect::new(32., 32., 300., 200.);
        let mut scene = Scene {
            opacity: 1.,
            motion: Some(Motion {
                id: "close-ghost".into(),
                open: true,
                duration: 0.3,
                return_duration: None,
                return_curve: None,
                auto_open: false,
                spring: false,
                curve: None,
                edge: bead_core::Edge::Bottom,
                slide_distance: Some(200.),
                scale_from: None,
                fade: false,
                reveal: true,
                progress: 1.,
                parts: Vec::new(),
                art: None,
                body: None,
                origin: None,
            }),
            resource_revision: 0,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: Vec::new(),
            prepared: Default::default(),
            font_files: Vec::new(),
            width: 364.,
            slide: None,
            primitives: vec![
                Primitive::Rounded {
                    rect: body,
                    radius: 12.,
                    fill: [1, 2, 3, 255],
                    border: None,
                    radial: None,
                },
                Primitive::Text {
                    rect: Rect::new(48., 48., 120., 24.),
                    text: "header".into(),
                    family: "IBM Plex Sans".into(),
                    size: 14.,
                    weight: 400,
                    align: None,
                    color: [255; 4],
                    shadow: None,
                    features: Vec::new(),
                },
                Primitive::Rounded {
                    rect: Rect::new(32., 40., 4., 180.),
                    radius: 2.,
                    fill: [4, 5, 6, 255],
                    border: None,
                    radial: None,
                },
                Primitive::Arc {
                    rect: Rect::new(270., 48., 20., 20.),
                    start_angle: 0.,
                    sweep_angle: 180.,
                    stroke_width: 2.,
                    color: [7, 8, 9, 255],
                    round_caps: false,
                },
            ],
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 364., 264.),
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        let mut animations = bead_core::animation::Animations::default();
        animations.open_to("panel", true, 0., 0.3, bead_core::animation::Curve::EaseOut);
        animations.committed("panel", 0., 0.);
        assert_eq!(animations.value("panel", 0.3), Some((1., false)));
        let (duration, curve) = scene.motion.as_ref().unwrap().transition(false);
        assert!((duration - 0.18).abs() < 0.001);
        assert_eq!(curve, bead_core::animation::Curve::EmphasizedAccelerate);
        animations.open_to("panel", false, 0.3, duration, curve);
        let mut last_positions = Vec::new();
        for frame in 0..=22 {
            let now = 0.3 + frame as f64 / 120.;
            let progress = animations.value("panel", now).unwrap().0;
            assert_eq!(scene.panel_offset(progress, false), (0., 0.), "{frame}");
            let posed = scene.posed_body().unwrap();
            assert_eq!(posed.y + posed.h, body.y + body.h, "anchored at {frame}");
            last_positions.push(posed.y);
            assert_eq!(scene.reveal_window().is_some(), progress < 1.);
            // The content slides back behind the shrinking window by the open's rule.
            assert_eq!(scene.content_offset(1), (0., 200. * (1. - progress)));
            animations.committed("panel", now, now);
            if frame == 22 {
                assert_eq!(progress, 0.);
                assert_eq!(scene.motion.as_ref().unwrap().opacity(progress), 0.);
            } else {
                assert!(scene.motion.as_ref().unwrap().opacity(progress) > 0.);
            }
        }
        let travel = (last_positions[0] - last_positions[22]).abs();
        let final_three = (last_positions[19] - last_positions[22]).abs();
        assert!(
            final_three >= travel * 0.25,
            "last three 120 Hz frames moved {final_three}/{travel}"
        );
    }
    fn font_pool_scene() -> Scene {
        let font = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../bead-test/fonts/IBMPlexSans.ttf");
        Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: Default::default(),
            clips: Default::default(),
            layers: vec![],
            prepared: Default::default(),
            font_files: vec![font],
            width: 240.,
            slide: None,
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 240., 40.),
            primitives: vec![Primitive::Text {
                rect: Rect::new(0., 0., 240., 32.),
                text: "office café".into(),
                family: "IBM Plex Sans".into(),
                size: 17.,
                color: [13, 27, 41, 255],
                weight: 400,
                align: None,
                shadow: None,
                features: Vec::new(),
            }],
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        }
    }
    #[test]
    fn text_opacity_multiplies_glyph_coverage() {
        let mut scene = font_pool_scene();
        let Primitive::Text { color, .. } = &mut scene.primitives[0] else {
            panic!("text")
        };
        color[3] = 102;
        let mut renderer = CpuRenderer::default();
        renderer.prepare(&scene, 1.).unwrap();
        let pixmap = renderer
            .textures
            .get(&key(&scene.primitives[0], 1.))
            .unwrap();
        let maximum = pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| pixel[3])
            .max()
            .unwrap();
        assert!((100..=102).contains(&maximum), "alpha {maximum}");
    }
    /// The bundled fixture has no `tnum`; `sups` changes figure advances, which proves features reach the shaper.
    const SUPS: &[([u8; 4], u16)] = &[(*b"sups", 1)];
    #[test]
    fn font_features_reach_measurement_paint_and_cache_key() {
        let mut scene = font_pool_scene();
        let family = "IBM Plex Sans";
        let Primitive::Text { text, .. } = &mut scene.primitives[0] else {
            panic!("text")
        };
        *text = "office 1234".into();
        let plain = text_width_styled(&scene, "1234", (family, 400, &[]), 16.).unwrap();
        let sups = text_width_styled(&scene, "1234", (family, 400, SUPS), 16.).unwrap();
        assert!(sups < plain, "{sups} vs {plain}");
        let mut featured = scene.primitives[0].clone();
        let Primitive::Text { features, .. } = &mut featured else {
            panic!("text")
        };
        *features = SUPS.to_vec();
        assert_ne!(key(&scene.primitives[0], 1.), key(&featured, 1.));
        let mut renderer = CpuRenderer::default();
        let mut with = scene.clone();
        with.primitives = vec![featured];
        renderer.prepare(&scene, 1.).unwrap();
        renderer.prepare(&with, 1.).unwrap();
        let (a, b) = (&scene.primitives[0], &with.primitives[0]);
        let pixels = |p| renderer.textures.get(&key(p, 1.)).unwrap().data().to_vec();
        assert_ne!(pixels(a), pixels(b));
        // No features is the plain constructor's output, byte for byte.
        let built = Primitive::text(
            Rect::new(0., 0., 240., 32.),
            "office 1234",
            family,
            17.,
            [13, 27, 41, 255],
        );
        assert_eq!(key(&built, 1.), key(a, 1.));
    }
    #[test]
    fn text_width_honours_variable_font_weight() {
        let scene = font_pool_scene();
        let at = |weight| {
            text_width_styled(&scene, "Hamburgefons", ("IBM Plex Sans", weight, &[]), 16.).unwrap()
        };
        assert!(
            at(700) > at(400) && at(450) > at(400),
            "{} {} {}",
            at(400),
            at(450),
            at(700)
        );
    }
    #[test]
    fn glyph_text_shadow_is_soft_and_stays_behind_solid_ink() {
        let mut pixmap = Pixmap::new(64, 64).unwrap();
        for y in 24..40 {
            for x in 24..40 {
                let pixel = &mut pixmap.data_mut()[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
                pixel.copy_from_slice(&[238, 246, 243, 255]);
            }
        }
        blur_text_shadow(
            &mut pixmap,
            TextShadow {
                color: [0, 0, 0, 128],
                blur: 8.,
                offset_y: 2.,
            },
            1.,
        );
        let foreground = &pixmap.data()[(32 * 64 + 32) * 4..(32 * 64 + 32) * 4 + 4];
        assert!(foreground[0] > 220 && foreground[1] > 230 && foreground[2] > 225);
        let halo = &pixmap.data()[(30 * 64 + 22) * 4..(30 * 64 + 22) * 4 + 4];
        assert!(
            halo[3] > 0 && halo[3] < 255,
            "shadow edge must stay softly blurred: {halo:?}"
        );
    }
    #[test]
    fn text_shadow_blur_cost_does_not_grow_with_its_radius() {
        let blur = |radius: f32| {
            let mut pixmap = Pixmap::new(640, 320).unwrap();
            pixmap.fill(tiny_skia::Color::from_rgba8(240, 240, 240, 255));
            let started = std::time::Instant::now();
            for _ in 0..3 {
                blur_text_shadow(
                    &mut pixmap,
                    TextShadow {
                        color: [0, 0, 0, 128],
                        blur: radius,
                        offset_y: 2.,
                    },
                    1.5,
                );
            }
            started.elapsed()
        };
        let (small, large) = (blur(2.), blur(40.));
        // The old direct Gaussian scaled with the tap count (about 13x here).
        assert!(
            large < small * 3,
            "radius 40 took {large:?}, radius 2 took {small:?}"
        );
    }
    #[test]
    fn caret_uses_existing_font_pool_with_exact_advances() {
        let scene = font_pool_scene();
        let mut renderer = CpuRenderer::default();
        renderer.prepare(&scene, 1.).unwrap();
        let held = renderer.fonts.as_ref().unwrap().clone();
        assert!(std::sync::Arc::ptr_eq(&held, &scene_fonts(&scene).unwrap()));
        let mut fresh = load_scene_fonts(&scene).unwrap();
        let text = "office café";
        for boundary in text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
        {
            assert_eq!(
                text_boundary_x(&scene, text, boundary, "IBM Plex Sans", 17., 240.).unwrap(),
                boundary_x(&mut fresh, text, boundary, "IBM Plex Sans", 17., 240.).unwrap()
            );
        }
        let index = font_pool_index().lock().unwrap();
        assert!(
            index.iter().map(|item| item._charge.bytes()).sum::<usize>() <= FONT_POOL_MAX_BYTES
        );
        drop(index);
        drop(held);
        drop(renderer);
    }
    #[test]
    fn font_pool_is_shared_between_workers_and_releases_weakly() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("bead-font-workers-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let guard = Temp(dir);
        let mut scene = font_pool_scene();
        let path = guard.0.join("shared.ttf");
        std::fs::copy(&scene.font_files[0], &path).unwrap();
        scene.font_files = vec![path];
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let workers = (0..2)
            .map(|_| {
                let scene = scene.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    scene_fonts(&scene).unwrap()
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let a = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert!(std::sync::Arc::ptr_eq(&a[0], &a[1]));
        let weak = std::sync::Arc::downgrade(&a[0]);
        drop(a);
        assert!(
            weak.upgrade().is_none(),
            "global index must not own font data"
        );
    }
    #[test]
    fn font_pool_index_invalidates_changed_file_metadata() {
        struct Temp(std::path::PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("bead-font-index-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let guard = Temp(dir);
        let mut scene = font_pool_scene();
        let path = guard.0.join("fixture.ttf");
        std::fs::copy(&scene.font_files[0], &path).unwrap();
        scene.font_files = vec![path.clone()];
        let first = scene_fonts(&scene).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &scene_fonts(&scene).unwrap()
        ));
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        let second = scene_fonts(&scene).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &second));
    }
    #[test]
    fn missing_font_files_are_skipped_not_fatal() {
        let dir = std::env::temp_dir().join(format!("bead-font-skip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut scene = font_pool_scene();
        let (kept, gone) = (dir.join("kept.ttf"), dir.join("gone.ttf"));
        std::fs::copy(&scene.font_files[0], &kept).unwrap();
        scene.font_files = vec![kept.clone(), gone.clone()];
        let width = |scene: &Scene| text_width(scene, "office café", "IBM Plex Sans", 17.).unwrap();
        let reference = width(&scene);
        assert!(reference > 0.);
        // Restore the second file: the stamp differs, so the set reloads.
        let one = scene_fonts(&scene).unwrap();
        std::fs::copy(&kept, &gone).unwrap();
        let two = scene_fonts(&scene).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&one, &two));
        assert_eq!(width(&scene), reference);
        // Every file missing: system fonts, no Err.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(width_ok(&scene));
    }
    #[test]
    fn system_fonts_are_cached_until_the_stamp_changes() {
        let dir = std::env::temp_dir().join(format!("bead-sysfont-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let dirs = [dir.clone(), dir.join("absent")];
        let stamp = system_font_stamp(&dirs);
        assert_eq!(stamp.len(), 3);
        assert!(stamp[2].1.is_none());
        let load = || {
            let db = fontdb::Database::new();
            Ok(FontSystem::new_with_locale_and_db("en-US".into(), db))
        };
        // A local slot: other tests fill the process-global one concurrently.
        let slot = SystemSlot::new(None);
        let first = cached_system_fonts(&slot, stamp.clone(), "b0350-test".into(), load).unwrap();
        let again = cached_system_fonts(&slot, stamp.clone(), "b0350-test".into(), || {
            panic!("reloaded")
        })
        .unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &again));
        let mut changed = stamp;
        changed[0].1 = Some(std::time::UNIX_EPOCH);
        let second = cached_system_fonts(&slot, changed, "b0350-test".into(), load).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &second));
        std::fs::remove_dir_all(&dir).unwrap();
        // The real system database: an empty file list reuses one Arc, and the
        // retained cost is reported for the spec (run with --nocapture).
        let scene = Scene {
            font_files: Vec::new(),
            ..font_pool_scene()
        };
        let (one, two) = (scene_fonts(&scene).unwrap(), scene_fonts(&scene).unwrap());
        assert!(std::sync::Arc::ptr_eq(&one, &two));
        let faces = one.lock().unwrap().db().faces().count();
        let bytes = faces * std::mem::size_of::<fontdb::FaceInfo>();
        eprintln!("B0350 system faces={faces} info_bytes={bytes}");
    }
    fn width_ok(scene: &Scene) -> bool {
        text_width(scene, "office café", "IBM Plex Sans", 17.).is_ok() && scene_fonts(scene).is_ok()
    }
    #[test]
    fn clipped_primitives_leave_pixels_outside_the_scroll_viewport_intact() {
        let scene = Scene {
            opacity: 1.,
            motion: None,
            resource_revision: 1,
            asset_data: Default::default(),
            clips: std::collections::BTreeMap::from([(1, Rect::new(0., 0., 2., 2.))]),
            layers: Vec::new(),
            prepared: Default::default(),
            font_files: vec![],
            width: 4.,
            slide: None,
            offset: (0., 0.),
            bounds: Rect::new(0., 0., 4., 4.),
            primitives: vec![
                Primitive::Rounded {
                    rect: Rect::new(0., 0., 4., 4.),
                    radius: 0.,
                    fill: [0, 255, 0, 255],
                    border: None,
                    radial: None,
                },
                Primitive::Rounded {
                    rect: Rect::new(0., 0., 4., 4.),
                    radius: 0.,
                    fill: [255, 0, 0, 255],
                    border: None,
                    radial: None,
                },
            ],
            input_islands: None,
            key_repeat: None,
            palette_at_rest: false,
        };
        let mut renderer = CpuRenderer::default();
        let mut bytes = vec![0; 64];
        renderer.prepare(&scene, 1.).unwrap();
        renderer
            .render(
                &scene,
                ShmTarget {
                    bytes: &mut bytes,
                    width: 4,
                    height: 4,
                    scale: 1.,
                    format: PixelFormat::Rgba,
                },
                Damage::full(4, 4),
            )
            .unwrap();
        assert_eq!(&bytes[0..4], &[255, 0, 0, 255]);
        assert_eq!(&bytes[12..16], &[0, 255, 0, 255]);
    }
    #[test]
    fn vivid_roles_fall_back_to_base_roles() {
        let base: HashMap<String, [u8; 4]> = [
            ("primary", [1, 0, 0, 255]),
            ("secondary", [2, 0, 0, 255]),
            ("tertiary", [3, 0, 0, 255]),
            ("onPrimary", [4, 0, 0, 255]),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let mut vivid = base.clone();
        for (k, v) in [
            ("primaryVivid", 11),
            ("secondaryVivid", 12),
            ("tertiaryVivid", 13),
            ("onPrimaryVivid", 14),
        ] {
            vivid.insert(k.into(), [v, 0, 0, 255]);
        }
        let json = |m: &HashMap<String, [u8; 4]>| {
            let c: Vec<String> = m
                .iter()
                .map(|(k, v)| format!(r#""{k}":"{:02x}0000""#, v[0]))
                .collect();
            format!(r#"{{"formatVersion":1,"colours":{{{}}}}}"#, c.join(","))
        };
        for (map, vivid_on) in [(&base, false), (&vivid, true)] {
            let direct = Palette(std::sync::Arc::new(map.clone()));
            let parsed = Palette::parse(json(map).as_bytes()).unwrap();
            for p in [direct, parsed] {
                for (v, b) in [
                    ("primaryVivid", "primary"),
                    ("secondaryVivid", "secondary"),
                    ("tertiaryVivid", "tertiary"),
                    ("onPrimaryVivid", "onPrimary"),
                ] {
                    let want = if vivid_on { map[v] } else { map[b] };
                    assert_eq!(p.get(v).unwrap(), want);
                }
            }
        }
        assert!(Palette(Default::default()).get("primaryVivid").is_err());
    }
    #[test]
    fn rejects_invalid_palette_versions_and_colors() {
        assert!(Palette::parse(br#"{"formatVersion":2,"colours":{}}"#).is_err());
        assert!(
            Palette::parse(br##"{"formatVersion":1,"colours":{"surface":"#ff0000"}}"##).is_err()
        );
        assert_eq!(
            Palette::parse(br#"{"formatVersion":1,"colours":{"surface":"ff0000"},"future":42}"#)
                .unwrap()
                .get("surface")
                .unwrap(),
            [255, 0, 0, 255]
        );
    }
    #[test]
    fn aged_partial_buffers_match_full_redraw_in_both_formats() {
        struct TemporaryImage(std::path::PathBuf);
        impl Drop for TemporaryImage {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        static NEXT_IMAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let image_path = TemporaryImage(std::env::temp_dir().join(format!(
            "bead-render-damage-image-{}-{}.png",
            std::process::id(),
            NEXT_IMAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )));
        let mut image = Pixmap::new(1, 1).unwrap();
        image.fill(tiny_skia::Color::from_rgba8(32, 64, 96, 255));
        std::fs::write(&image_path.0, image.encode_png().unwrap()).unwrap();
        for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
            let mut renderer = CpuRenderer::default();
            let mut reference = CpuRenderer::default();
            let mut buffers = [
                vec![0; 120 * 90 * 4],
                vec![0; 120 * 90 * 4],
                vec![0; 120 * 90 * 4],
            ];
            let mut pending = [Damage::full(120, 90); 3];
            let mut full = vec![0; 120 * 90 * 4];
            let mut previous = Rect::new(0., 0., 0., 0.);
            for frame in 0..30 {
                let mut scene = Scene {
                    opacity: 1.,
                    motion: None,
                    resource_revision: 0,
                    asset_data: Default::default(),
                    clips: Default::default(),
                    layers: Vec::new(),
                    prepared: Default::default(),
                    font_files: Vec::new(),
                    width: 40.,
                    slide: None,
                    offset: ((frame * 7 % 60) as f32, (frame * 3 % 30) as f32),
                    bounds: Rect::new(0., 0., 40., 30.),
                    primitives: vec![
                        Primitive::Rounded {
                            rect: Rect::new(1., 1., 38., 28.),
                            radius: 7.,
                            fill: [210, 20, 40, 180],
                            border: Some(([20, 190, 230, 255], 1.)),
                            radial: None,
                        },
                        Primitive::Text {
                            rect: Rect::new(3., 3., 34., 20.),
                            text: "A 😀".into(),
                            family: "sans-serif".into(),
                            weight: 400,
                            align: None,
                            size: 10.,
                            color: [20, 120, 210, 255],
                            shadow: None,
                            features: Vec::new(),
                        },
                        Primitive::Image {
                            opacity: 1.,
                            blur: 0.,
                            fit: crate::ImageFit::Fill,
                            clip_polygon: None,
                            bake_size: None,
                            radius: 0.,
                            tint: None,
                            rect: Rect::new(14., 8., 15., 15.),
                            path: image_path.0.clone(),
                        },
                        Primitive::Shadow {
                            rect: Rect::new(0., 0., 40., 30.),
                            radius: 4.,
                            blur: 2.,
                            spread: 0.,
                            dy: 0.,
                            alpha: 1.,
                        },
                    ],
                    input_islands: None,
                    key_repeat: None,
                    palette_at_rest: false,
                };
                // Include fractional scaling and abrupt movement / erasure.
                if frame % 7 == 0 {
                    scene.offset = (-20., -10.);
                }
                let damage = previous.union(scene.bounds()).pixels(1.5, 120, 90);
                previous = scene.bounds();
                for p in &mut pending {
                    *p = p.union(damage);
                }
                let index = frame as usize % 3;
                renderer.prepare(&scene, 1.5).unwrap();
                reference.prepare(&scene, 1.5).unwrap();
                renderer
                    .render(
                        &scene,
                        ShmTarget {
                            bytes: &mut buffers[index],
                            width: 120,
                            height: 90,
                            scale: 1.5,
                            format,
                        },
                        pending[index],
                    )
                    .unwrap();
                pending[index] = Damage::full(0, 0);
                reference
                    .render(
                        &scene,
                        ShmTarget {
                            bytes: &mut full,
                            width: 120,
                            height: 90,
                            scale: 1.5,
                            format,
                        },
                        Damage::full(120, 90),
                    )
                    .unwrap();
                assert_eq!(buffers[index], full, "frame {frame}, {format:?}");
            }
        }
    }
    /// B0320: `shadow = true` rasters exactly as before the parameters existed (the legacy SVG, opacity `.32`).
    #[test]
    fn default_shadow_raster_is_the_legacy_raster_and_alpha_scales_coverage() {
        let legacy = |w: f32, h: f32, radius: f32| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'><defs><filter id='s' filterUnits='userSpaceOnUse' x='0' y='0' width='{w}' height='{h}'><feGaussianBlur stdDeviation='10'/></filter></defs><rect x='30' y='30' width='{}' height='{}' rx='{radius}' fill='black' fill-opacity='.32' filter='url(#s)'/></svg>",
                w - 60.,
                h - 60.
            )
        };
        // A panel (radius 12 at 1.5x) and a box (radius 6 at 1x), both small enough for the exact raster path.
        for (rect, radius, scale) in [
            (Rect::new(0., 0., 100., 70.), 12., 1.5),
            (Rect::new(0., 0., 90., 90.), 6., 1.),
        ] {
            let (w, h) = dimensions(rect, scale);
            let old = svg_pixmap(legacy(rect.w, rect.h, radius).as_bytes(), w, h).unwrap();
            let new = shadow_raster(rect, radius, 10., 1., scale).unwrap();
            assert_eq!(old.data(), new.data(), "radius {radius} at {scale}x");
            let half = shadow_raster(rect, radius, 10., 0.5, scale).unwrap();
            for (full, half) in new.data().chunks(4).zip(half.data().chunks(4)) {
                assert!(
                    half[3].abs_diff(full[3] / 2) <= 1,
                    "{} vs {}",
                    half[3],
                    full[3]
                );
            }
            assert_ne!(
                shadow_key(rect, radius, 10., 1., scale),
                shadow_key(rect, radius, 10., 0.5, scale)
            );
        }
        let shadow = |alpha| Primitive::Shadow {
            rect: Rect::new(0., 0., 90., 90.),
            radius: 6.,
            blur: 10.,
            spread: 0.,
            dy: 0.,
            alpha,
        };
        assert_ne!(key(&shadow(1.), 1.), key(&shadow(0.5), 1.));
        // A nine-patch (large) shadow keeps alpha too: the half raster stays within 1/255 of half the full one.
        let big = Rect::new(0., 0., 400., 300.);
        let (full, half) = (
            shadow_raster(big, 12., 10., 1., 1.).unwrap(),
            shadow_raster(big, 12., 10., 0.5, 1.).unwrap(),
        );
        assert!(
            full.data()
                .chunks(4)
                .zip(half.data().chunks(4))
                .all(|(f, h)| h[3].abs_diff(f[3] / 2) <= 1)
        );
    }
    /// B0320: a table shadow's raster follows the body at its own offsets while a panel reveals.
    #[test]
    fn reveal_follows_a_table_shadow_at_its_own_extent() {
        let body = Rect::new(32., 32., 300., 200.);
        let mut scene = font_pool_scene();
        // blur 4, spread 2, dy 3: the raster is the body grown by 14, moved down by 3.
        scene.primitives = vec![
            Primitive::Shadow {
                rect: Rect::new(18., 21., 328., 228.),
                radius: 20.,
                blur: 4.,
                spread: 2.,
                dy: 3.,
                alpha: 0.5,
            },
            Primitive::Rounded {
                rect: body,
                radius: 18.,
                fill: [1, 2, 3, 255],
                border: None,
                radial: None,
            },
        ];
        scene.motion = Some(Motion {
            id: "m".into(),
            open: true,
            duration: 0.36,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        scene.reveal(0.5);
        let Primitive::Shadow { rect, alpha, .. } = &scene.primitives[0] else {
            panic!()
        };
        assert_eq!((rect.y, rect.h, *alpha), (21., 128., 0.5));
        scene.reveal(1.);
        let Primitive::Shadow { rect, .. } = &scene.primitives[0] else {
            panic!()
        };
        assert_eq!(*rect, Rect::new(18., 21., 328., 228.));
    }
    #[test]
    fn nine_patch_shadow_preserves_gaussian_appearance() {
        let rect = Rect::new(0., 0., 500., 300.);
        let scale = 1.5;
        let (w, h) = dimensions(rect, scale);
        let exact = svg_pixmap(shadow_svg(rect.w, rect.h, 12., 10., 1.).as_bytes(), w, h).unwrap();
        let fast = shadow_pixmap(rect, 12., 10., 1., scale).unwrap();
        let max = exact
            .data()
            .iter()
            .zip(fast.data())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(max <= 2, "shadow channel difference {max}/255");
    }
    /// B0597: the nine-patch's texel copies are the nine `draw_pixmap`s' bytes. Real templates
    /// sweep radius, blur, alpha and scale over tiny (under twice the corner), odd, fractional and
    /// large sizes (the raster ignores the origin, so sub-pixel origins are cycled); noise
    /// templates, whose neighbouring texels differ, catch a wrong index the Gaussian's flat middle
    /// would hide.
    #[test]
    fn shadow_nine_patch_copies_are_the_nine_draw_pixmaps() {
        let origins = [(0., 0.), (0.37, 0.5), (0.5, 0.81)];
        let mut case = 0;
        for scale in [1., 1.25, 1.5, 2.] {
            for (radius, blur, alpha) in [
                (0., 0.5, 1.),
                (6., 4., 0.45),
                (12., 10., 1.),
                (20., 2.5, 0.7),
            ] {
                let cut = f32::ceil((radius + 6. * blur) * scale) as u32;
                let side = 2 * cut + 2;
                let big = [side, side + 1, side + 2, 2 * side + 3, 3 * side + 8];
                let mut sizes: Vec<_> = big.into_iter().zip(big.into_iter().rev()).collect();
                for tiny in [1, 2 * cut - 1, side - 1] {
                    sizes.extend(big.map(|n| (n, tiny)));
                    sizes.extend(big.map(|n| (tiny, n)));
                }
                for (w, h) in sizes {
                    let (x, y) = origins[case % 3];
                    case += 1;
                    // (p - 0.5) / scale logical px rasters at p px: fractional sizes.
                    let rect = Rect::new(x, y, (w as f32 - 0.5) / scale, (h as f32 - 0.5) / scale);
                    assert_eq!(dimensions(rect, scale), (w, h));
                    let raster = |old| {
                        NINE_DRAWS.set(old);
                        let pixmap = shadow_raster(rect, radius, blur, alpha, scale).unwrap();
                        NINE_DRAWS.set(false);
                        pixmap
                    };
                    let what = format!("{w}x{h} r{radius} b{blur} a{alpha} {scale}x");
                    assert!(raster(true).data() == raster(false).data(), "{what}");
                }
            }
        }
        let mut seed = 0x2545_f491_u32;
        let mut noise = |w, h| {
            let mut template = Pixmap::new(w, h).unwrap();
            for texel in template.data_mut().as_chunks_mut::<4>().0 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let [r, g, b, a] = seed.to_le_bytes();
                *texel = [r.min(a), g.min(a), b.min(a), a];
            }
            template
        };
        for cut in [1, 2, 3, 7, 16] {
            let side = 2 * cut + 2;
            let axis = |n| if n >= side { side } else { n };
            let small = [1, cut, 2 * cut - 1, side - 1, side, side + 1];
            let large = [side + 2, side + 3, 2 * side + 1, 3 * side + 4, 5 * side + 7];
            let spans: Vec<u32> = small.into_iter().chain(large).collect();
            for (&w, &h) in spans.iter().flat_map(|w| spans.iter().map(move |h| (w, h))) {
                if (axis(w), axis(h)) == (w, h) {
                    continue; // rastered whole, no nine-patch
                }
                let template = noise(axis(w), axis(h));
                let old = nine_draws(&template, (w, h), cut).unwrap();
                let new = nine_copies(&template, (w, h), cut).unwrap();
                assert!(old.data() == new.data(), "noise {w}x{h}, cut {cut}");
            }
        }
    }

    #[test]
    fn thin_shadows_stretch_the_narrow_template_and_keep_the_gaussian_look() {
        // A top-edge reveal of a short body: wide, but shorter than the square template, so only
        // the x axis is a nine-patch (B0270: this was a full-width Gaussian per reveal frame).
        let scale = 1.5;
        for h in [62., 90., 150., 200.] {
            let rect = Rect::new(0., 0., 360., h);
            let (w, hp) = dimensions(rect, scale);
            let exact =
                svg_pixmap(shadow_svg(rect.w, rect.h, 16., 10., 1.).as_bytes(), w, hp).unwrap();
            let fast = shadow_pixmap(rect, 16., 10., 1., scale).unwrap();
            let max = exact
                .data()
                .iter()
                .zip(fast.data())
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(max <= 2, "h={h}: shadow channel difference {max}/255");
        }
    }
    /// B0600: one short shadow axis overlap-added from the square template against the span
    /// rendered at its own size, as before (`SHORT_OWN_SIZE`): RGB (black, premultiplied) is equal,
    /// and under n_min the span is still rendered. `every` takes each n from n_min to side - 1,
    /// else four. Returns the worst alpha difference and the set's line (where, and the mean).
    fn short_axis_difference(
        (scale, blur, radius, alpha): (f32, f32, f32, f32),
        x_short: bool,
        every: bool,
    ) -> (u8, String) {
        let side = 2 * ((radius + 6. * blur) * scale).ceil() as u32 + 2;
        let n_min = (2. * (3. * blur + radius) * scale).ceil() as u32;
        let spans: Vec<u32> = if every {
            (n_min..side).collect()
        } else {
            vec![n_min, n_min + 1, (n_min + side) / 2, side - 1]
        };
        let (mut worst, mut at, mut sum, mut count) = (0, 0, 0, 0);
        for n in [n_min - 2, n_min - 1].into_iter().chain(spans) {
            // A long axis of exactly side takes the same template (B0428's test).
            let long = side + 3;
            let (w, h) = if x_short { (n, long) } else { (long, n) };
            // (p - 0.5) / scale logical px rasters at p px.
            let rect = Rect::new(0., 0., (w as f32 - 0.5) / scale, (h as f32 - 0.5) / scale);
            let raster = |own| {
                SHORT_OWN_SIZE.set(own);
                let pixmap = shadow_raster(rect, radius, blur, alpha, scale).unwrap();
                SHORT_OWN_SIZE.set(false);
                pixmap
            };
            let (old, new) = (raster(true), raster(false));
            let what = format!("{w}x{h} r{radius} b{blur} a{alpha} {scale}x, n_min {n_min}");
            if n < n_min {
                assert!(
                    old.data() == new.data(),
                    "{what}: under n_min it is rendered"
                );
                continue;
            }
            let (old, new) = (old.data().as_chunks::<4>().0, new.data().as_chunks::<4>().0);
            assert!(
                old.iter().zip(new).all(|(o, n)| o[..3] == n[..3]),
                "{what}: RGB"
            );
            for (o, p) in old.iter().zip(new) {
                let d = o[3].abs_diff(p[3]);
                if d > worst {
                    (worst, at) = (d, n);
                }
                sum += u64::from(d);
            }
            count += old.len();
        }
        let axis = if x_short { "w" } else { "h" };
        let mean = sum as f64 / count as f64;
        let set = format!("{scale}x b{blur} r{radius} a{alpha} {axis} {n_min}..{side}");
        (worst, format!("{set}: max {worst} at {at}, mean {mean:.4}"))
    }
    #[test]
    fn short_shadow_axes_overlap_add_within_2_of_their_own_size() {
        for set in [
            (1., 2., 0., 0.4),
            (1.25, 4., 5., 1.),
            (1.5, 10., 16., 1.),
            (2., 4., 30., 0.4),
        ] {
            for x_short in [false, true] {
                let (worst, line) = short_axis_difference(set, x_short, false);
                assert!(worst <= 2, "{line}");
            }
        }
    }
    /// B0600's sweep, every n of every set; `--ignored --nocapture` prints each set's line (the
    /// checks build resvg and this crate optimised for it).
    #[test]
    #[ignore = "about 1.4 G px of Gaussians: the B0600 checks run it optimised"]
    fn short_shadow_axis_sweep() {
        let mut over = Vec::new();
        for scale in [1., 1.25, 1.5, 2.] {
            for blur in [2., 4., 10., 18.] {
                for radius in [0., 5., 16., 30.] {
                    for alpha in [0.4, 1.] {
                        for x_short in [false, true] {
                            let set = (scale, blur, radius, alpha);
                            let (worst, line) = short_axis_difference(set, x_short, true);
                            println!("B0600 {line}");
                            if worst > 2 {
                                over.push(line);
                            }
                        }
                    }
                }
            }
        }
        assert!(over.is_empty(), "over 2/255: {over:#?}");
    }
    /// B0616: one shape: when `alpha_gaussian` runs, it is resvg's filter on the same SVG
    /// (`svg_render`, uncached) byte for byte. Returns whether it ran.
    fn alpha_gaussian_matches(
        (lw, lh): (f32, f32),
        px: (u32, u32),
        (radius, blur, alpha): (f32, f32, f32),
    ) -> bool {
        let svg = shadow_svg(lw, lh, radius, blur, alpha);
        let Some(new) = alpha_gaussian(&svg, blur, px).unwrap() else {
            return false;
        };
        let old = svg_render(svg.as_bytes(), px.0, px.1).unwrap();
        let what = format!("{px:?} px from {lw}x{lh}: r{radius} b{blur} a{alpha}");
        assert!(new.data() == old.data(), "{what}");
        true
    }
    /// B0616: template shapes (`side` by a short axis n, at px / scale logical px) and own-size
    /// ones (both axes under `side`, fractional logical px), n from 1 to side: `every` takes each
    /// side/32-th n and every shape, else one n and one shape per set, rotating. Returns (shapes,
    /// shapes the alpha plane took).
    fn alpha_gaussian_sweep(every: bool) -> (usize, usize) {
        let (mut shapes, mut ran, mut case) = (0, 0, 0);
        for scale in [1f32, 1.25, 1.5, 2.] {
            for radius in [0f32, 8., 16., 24.] {
                for blur in [2f32, 10., 24.] {
                    for alpha in [1., 0.5, 0.04] {
                        let side = 2 * ((radius + 6. * blur) * scale).ceil() as u32 + 2;
                        let picks = [1, 2, 3, side / 3, side / 2, side - 1, side];
                        let ns: Vec<u32> = if every {
                            let step = (side as usize / 32).max(1);
                            (1..side).step_by(step).chain([side]).collect()
                        } else {
                            vec![picks[case % picks.len()]]
                        };
                        for n in ns {
                            let (m, o) = (n.min(side - 1) as f32, (side - n).max(1) as f32);
                            let own = Rect::new(0., 0., (m - 0.5) / scale, (o - 0.3) / scale);
                            let (nl, sl) = (n as f32 / scale, side as f32 / scale);
                            let mut kinds = vec![
                                ((sl, nl), (side, n)),
                                ((nl, sl), (n, side)),
                                ((own.w, own.h), dimensions(own, scale)),
                            ];
                            if !every {
                                kinds = vec![kinds.swap_remove(case % 3)];
                            }
                            for (size, px) in kinds {
                                let set = (radius, blur, alpha);
                                ran += usize::from(alpha_gaussian_matches(size, px, set));
                                shapes += 1;
                            }
                        }
                        case += 1;
                    }
                }
            }
        }
        (shapes, ran)
    }
    /// B0616: a shadow's Gaussian on the alpha plane is resvg's feGaussianBlur byte for byte (radius
    /// 0..24, blur 2..24, alpha 1..0.04, four scales), it is the path every one of those takes,
    /// shadow rasters reach it, and a blur under resvg's box cutoff stays resvg's IIR.
    #[test]
    fn shadow_gaussian_on_the_alpha_plane_is_resvgs_filter() {
        let before = ALPHA_GAUSSIANS.get();
        let (shapes, ran) = alpha_gaussian_sweep(false);
        assert_eq!(ran, shapes, "shapes that took the alpha plane");
        assert_eq!(ALPHA_GAUSSIANS.get() - before, ran);
        // Sigma 1.5 and 1.875 px: resvg's IIR, so resvg renders it.
        for scale in [1., 1.25] {
            let size = (61.5 / scale, 40.5 / scale);
            let iir = alpha_gaussian_matches(size, (62, 41), (8., 1.5, 1.));
            assert!(!iir, "blur 1.5 at {scale}x took the alpha plane");
        }
        // The shadow raster's own-size path reaches it (an odd size no other test caches).
        let before = ALPHA_GAUSSIANS.get();
        shadow_raster(Rect::new(0., 0., 97.3, 61.7), 11., 7., 0.9, 1.25).unwrap();
        assert_eq!(ALPHA_GAUSSIANS.get() - before, 1);
    }
    /// B0616's sweep, each side/32-th n and every shape of every set (run optimised).
    #[test]
    #[ignore = "about 0.5 G px of Gaussians: the B0616 checks run it optimised"]
    fn shadow_gaussian_alpha_plane_sweep() {
        let (shapes, ran) = alpha_gaussian_sweep(true);
        println!("B0616 sweep: {ran} of {shapes} shapes on the alpha plane");
        assert_eq!(ran, shapes);
    }
    /// B0600: a status-like panel (a 300x120 body, radius 16, `shadow = true`) revealing from the
    /// top at 1.5x renders no Gaussian on a pose whose shadow is at least n_min (138 px) tall.
    #[test]
    fn a_short_reveal_shadow_reuses_the_square_template_from_n_min() {
        let (radius, (margin, blur), scale) = (16., SURFACE_SHADOW, 1.5);
        let body = Rect::new(0., 0., 300., 120.);
        let mut scene = font_pool_scene();
        scene.primitives = vec![
            Primitive::Shadow {
                rect: Rect::new(-margin, -margin, body.w + 2. * margin, body.h + 2. * margin),
                radius,
                blur,
                spread: 0.,
                dy: 0.,
                alpha: 1.,
            },
            Primitive::Rounded {
                rect: body,
                radius,
                fill: [30, 30, 40, 255],
                border: None,
                radial: None,
            },
        ];
        (scene.offset, scene.bounds) = ((32., 32.), Rect::new(-32., -32., 364., 184.));
        scene.motion = Some(Motion {
            id: "status".into(),
            open: false,
            duration: 0.2,
            return_duration: None,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: true,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        });
        // Production order: the worker prepares the open state before any pose.
        let mut worker = tree::TreeCache::default();
        worker.prepare(&scene, scale).unwrap();
        scene
            .prepared
            .insert(scale.to_bits(), worker.frame.clone().unwrap());
        let mut cache = tree::TreeCache::default();
        let side = 2 * ((radius + 6. * blur) * scale).ceil() as u32 + 2;
        let n_min = (2. * (3. * blur + radius) * scale).ceil() as u32;
        // Other tests churn the shared template caches: keep the square one in the SVG cache.
        let square = shadow_svg(side as f32 / scale, side as f32 / scale, radius, blur, 1.);
        let mut short = 0;
        for progress in (1..20).map(|i| i as f32 / 20.) {
            scene.panel_offset(progress, true);
            let Primitive::Shadow { rect, .. } = scene.primitives[0] else {
                panic!()
            };
            let n = dimensions(rect, scale).1;
            svg_pixmap(square.as_bytes(), side, side).unwrap();
            let before = SVG_RENDER_COUNT.get();
            cache.prepare(&scene, scale).unwrap();
            let renders = SVG_RENDER_COUNT.get() - before;
            if n >= n_min {
                assert_eq!(renders, 0, "progress {progress}: {n} px tall");
                short += usize::from(n < side);
            }
        }
        assert!(short >= 8, "{short} poses from n_min to the square's side");
    }

    fn solid_png(color: [u8; 4]) -> Vec<u8> {
        use image::ImageEncoder;
        let source = image::RgbaImage::from_pixel(8, 8, image::Rgba(color));
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(source.as_raw(), 8, 8, image::ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    fn isolated_image_cache() -> Mutex<ImageCache> {
        Mutex::new(ImageCache {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            limit_bytes: IMAGE_CACHE_LIMIT,
            bytes: 0,
            raster_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            budget: bead_core::cache::Budget::new("image-raster-cache-test", IMAGE_CACHE_LIMIT),
        })
    }

    #[test]
    fn shared_image_cache_reuses_png_and_svg_decodes() {
        let png_path = Path::new("cache-reuse-unique.png");
        let png = solid_png([210, 30, 10, 255]);
        let cache = isolated_image_cache();
        let first = load_cached_image(&cache, png_path, &png, 8, 8, ImageFit::Fill, None).unwrap();
        let second = load_cached_image(&cache, png_path, &png, 8, 8, ImageFit::Fill, None).unwrap();
        assert_eq!(first.data(), second.data());
        assert_eq!(cache.lock().unwrap().hits, 1);

        let svg_path = Path::new("cache-reuse-unique.svg");
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#12ab34"/></svg>"##;
        let svg_first =
            load_cached_image(&cache, svg_path, svg, 8, 8, ImageFit::Fill, None).unwrap();
        let svg_second =
            load_cached_image(&cache, svg_path, svg, 8, 8, ImageFit::Fill, None).unwrap();
        assert_eq!(svg_first.data(), svg_second.data());
        assert_eq!(cache.lock().unwrap().hits, 2);
    }

    /// B0264: a tint replaces every pixel by the tint colour at the source pixel's coverage, for
    /// raster and vector sources alike, and the tinted raster is cached per (icon, size, tint).
    #[test]
    fn tinted_image_is_the_alpha_mask_filled_with_the_tint_and_cached() {
        use image::ImageEncoder;
        let source =
            image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 10, 200, 30, 128]).unwrap();
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(source.as_raw(), 2, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let tint = [40, 80, 120, 255];
        let cache = isolated_image_cache();
        let path = Path::new("tint-unique.png");
        let tinted =
            load_cached_image(&cache, path, &png, 2, 1, ImageFit::Fill, Some(tint)).unwrap();
        // Opaque red becomes the tint; a half-covered green pixel becomes the tint at half coverage.
        assert_eq!(tinted.data(), &[40, 80, 120, 255, 20, 40, 60, 128]);
        let again =
            load_cached_image(&cache, path, &png, 2, 1, ImageFit::Fill, Some(tint)).unwrap();
        assert_eq!(again.data(), tinted.data());
        assert_eq!(cache.lock().unwrap().hits, 1);
        // Another tint, or no tint, is a different cache entry rather than a stale raster.
        let plain = load_cached_image(&cache, path, &png, 2, 1, ImageFit::Fill, None).unwrap();
        assert_eq!(&plain.data()[..4], &[255, 0, 0, 255]);
        assert_eq!(cache.lock().unwrap().entries.len(), 2);
        // A translucent tint scales the coverage; a vector icon is masked the same way.
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="1" height="2" fill="#000"/></svg>"##;
        let vector = load_cached_image(
            &cache,
            Path::new("tint-unique.svg"),
            svg,
            2,
            2,
            ImageFit::Fill,
            Some([200, 100, 0, 128]),
        )
        .unwrap();
        assert_eq!(&vector.data()[..8], &[100, 50, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn image_cache_invalidates_content_dimensions_and_fit() {
        let path = Path::new("cache-invalidation-unique.png");
        let first = solid_png([255, 0, 0, 255]);
        let changed = solid_png([0, 255, 0, 255]);
        let cache = isolated_image_cache();
        let red = load_cached_image(&cache, path, &first, 8, 8, ImageFit::Fill, None).unwrap();
        let green = load_cached_image(&cache, path, &changed, 8, 8, ImageFit::Fill, None).unwrap();
        assert_ne!(red.data(), green.data());
        assert_eq!(green.data()[1], 255);

        load_cached_image(&cache, path, &changed, 9, 8, ImageFit::Fill, None).unwrap();
        load_cached_image(&cache, path, &changed, 8, 8, ImageFit::Cover, None).unwrap();
        assert_eq!(cache.lock().unwrap().entries.len(), 4);
    }

    #[test]
    fn image_cache_lru_and_metadata_stay_within_budget() {
        let mut cache = ImageCache {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            limit_bytes: 8 * 1024,
            bytes: 0,
            raster_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            budget: bead_core::cache::Budget::new("image-raster-cache-test", 8 * 1024),
        };
        let pixmap = Arc::new(Pixmap::new(8, 8).unwrap());
        let keys: Vec<_> = (0..40)
            .map(|index| ImageCacheKey {
                path: PathBuf::from(format!("lru-{index}.png")),
                content_hash: index,
                width: 8,
                height: 8,
                fit: ImageFit::Fill,
                tint: None,
            })
            .collect();
        for key in keys.iter().take(8) {
            cache.insert(key.clone(), pixmap.clone());
        }
        assert!(
            cache.get(&keys[0]).is_some(),
            "recently touched entry should remain"
        );
        for key in keys.iter().skip(8) {
            cache.insert(key.clone(), pixmap.clone());
        }
        assert!(
            cache.get(&keys[1]).is_none(),
            "least recently used entry should be evicted"
        );
        assert!(cache.bytes <= 8 * 1024);
        assert!(cache.entries.len() <= IMAGE_CACHE_MAX_ENTRIES);
        assert!(cache.raster_bytes <= IMAGE_CACHE_LIMIT);
        assert!(cache.budget.used() <= 8 * 1024);
    }

    #[test]
    fn eviction_count_rises_once_per_entry_evicted_for_budget() {
        let mut cache = ImageCache {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            limit_bytes: 8 * 1024,
            bytes: 0,
            raster_bytes: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            budget: bead_core::cache::Budget::new("image-evictions-test", 8 * 1024),
        };
        let pixmap = Arc::new(Pixmap::new(8, 8).unwrap());
        let key = |index: u64| ImageCacheKey {
            path: PathBuf::from(format!("ev-{index}.png")),
            content_hash: index,
            width: 8,
            height: 8,
            fit: ImageFit::Fill,
            tint: None,
        };
        cache.insert(key(0), pixmap.clone());
        assert!(cache.get(&key(0)).is_some());
        assert_eq!(cache.evictions, 0);
        let fits = cache.entries.len();
        for index in 1..40 {
            cache.insert(key(index), pixmap.clone());
        }
        assert_eq!(cache.evictions as usize, 40 - cache.entries.len());
        assert!(cache.evictions > 0 && fits > 0);
    }

    #[test]
    fn explicitly_warmed_large_rasters_are_reused_inside_their_budget() {
        use image::ImageEncoder;
        let path = std::env::temp_dir().join(format!("large-warm-{}.png", std::process::id()));
        let source = image::RgbaImage::from_pixel(320, 240, image::Rgba([40, 90, 180, 255]));
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(source.as_raw(), 320, 240, image::ExtendedColorType::Rgba8)
            .unwrap();
        let rect = Rect::new(0., 0., 320., 240.);
        prewarm_image(&path, &bytes, rect, 1., ImageFit::Cover).unwrap();
        let before = large_image_cache_stats();
        let pixels = load_image(&path, rect, 1., Some(&bytes), ImageFit::Cover, None).unwrap();
        let after = large_image_cache_stats();
        assert_eq!(pixels.width(), 320);
        assert_eq!(pixels.height(), 240);
        assert_eq!(after.hits, before.hits + 1);
        assert!(after.raster_bytes <= LARGE_IMAGE_CACHE_LIMIT);
        assert!(after.charged_bytes <= LARGE_IMAGE_CACHE_LIMIT);
        assert!(large_image_cache().lock().unwrap().budget.used() <= LARGE_IMAGE_CACHE_LIMIT);
        assert!(
            prewarm_image(
                &path,
                &bytes,
                Rect::new(0., 0., 10_000., 10_000.),
                1.,
                ImageFit::Cover,
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod weight_tests {
    use super::*;
    #[test]
    fn weight_defaults_and_invalidates_text_rasters() {
        let json = r#"{"type":"text","rect":{"x":0,"y":0,"w":120,"h":24},"text":"Title","family":"sans-serif","size":16,"color":[0,0,0,255]}"#;
        let normal: Primitive = serde_json::from_str(json).unwrap();
        let mut medium = normal.clone();
        let Primitive::Text { weight, .. } = &mut medium else {
            panic!("text")
        };
        assert_eq!(*weight, 400);
        *weight = 500;
        assert_ne!(key(&normal, 1.), key(&medium, 1.));
    }

    #[test]
    fn prewarmed_shadows_are_pinned_and_replaced_per_call() {
        // The review's OSD pill: a 360 x 64 box, radius 32, at 1.5x (a 420 x 124 shadow).
        let pill = (Rect::new(0., 0., 360., 64.), 32.);
        let shadow = Rect::new(10., 20., 420., 124.);
        let cold = shadow_raster(shadow, 32., 10., 1., 1.5).unwrap();
        prewarm_shadows(&[pill], 1.5).unwrap();
        let started = std::time::Instant::now();
        let warm = shadow_pixmap(shadow, 32., 10., 1., 1.5).unwrap();
        let warm_ms = started.elapsed().as_secs_f64() * 1000.;
        assert_eq!(
            warm.data(),
            cold.data(),
            "a pinned shadow is the same pixels"
        );
        assert!(warm_ms < 16.7, "pinned shadow took {warm_ms:.3} ms");
        let key = shadow_key(shadow, 32., 10., 1., 1.5);
        let pinned = |key| {
            PINNED_SHADOWS
                .lock()
                .unwrap()
                .iter()
                .any(|(k, _)| *k == key)
        };
        assert!(pinned(key));
        prewarm_shadows(&[], 1.5).unwrap();
        assert!(!pinned(key), "each call replaces the pinned set");
    }
}

#[cfg(test)]
mod symbol_ink_tests {
    use super::*;

    /// The fixture subset resolves each status glyph name to one ligature glyph, so its advance
    /// is one em wide rather than the width of the spelled-out letters.
    #[test]
    fn fixture_symbols_resolve_status_glyph_names() {
        let font = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../bead-test/fonts/FixtureSymbols.ttf");
        let mut scene = Scene::empty(200., 40.);
        scene.font_files = vec![font];
        for name in [
            "battery_full",
            "battery_android_0",
            "battery_android_question",
            "question_mark",
            "wifi",
        ] {
            let advance =
                text_boundary_x(&scene, name, name.len(), "Bead Test Symbols", 24., 200.).unwrap();
            assert!(
                advance > 12. && advance <= 26.4,
                "{name} advance {advance} is not one 24 px glyph"
            );
        }
    }

    #[test]
    fn material_symbol_ink_centres_in_its_box_at_fractional_scales() {
        let font = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../bead-test/fonts/FixtureSymbols.ttf");
        for scale in [1., 1.5] {
            for (text, font_size, box_width, box_height) in [
                ("check", 24., 40., 40.),
                ("wifi", 24., 40., 40.),
                ("play_arrow", 24., 40., 40.),
                ("bluetooth", 24., 40., 40.),
                ("volume_up", 24., 40., 40.),
                // The status glyph box must contain the font ink at20px.
                ("battery_full", 20., 24., 28.),
            ] {
                let scene = Scene {
                    opacity: 1.,
                    motion: None,
                    resource_revision: 1,
                    asset_data: Default::default(),
                    clips: Default::default(),
                    layers: vec![],
                    prepared: Default::default(),
                    font_files: vec![font.clone()],
                    width: 80.,
                    slide: None,
                    primitives: vec![Primitive::Text {
                        rect: Rect::new(20., 20., box_width, box_height),
                        text: text.into(),
                        family: "Bead Test Symbols".into(),
                        size: font_size,
                        color: [255, 255, 255, 255],
                        weight: 400,
                        align: Some(TextAlign::Center),
                        shadow: None,
                        features: Vec::new(),
                    }],
                    offset: (0., 0.),
                    bounds: Rect::new(0., 0., 80., 80.),
                    input_islands: None,
                    key_repeat: None,
                    palette_at_rest: false,
                };
                let width = (80. * scale) as u32;
                let mut pixels = vec![0; width as usize * width as usize * 4];
                let mut renderer = CpuRenderer::default();
                renderer.prepare(&scene, scale).unwrap();
                renderer
                    .render(
                        &scene,
                        ShmTarget {
                            bytes: &mut pixels,
                            width,
                            height: width,
                            scale,
                            format: PixelFormat::Rgba,
                        },
                        Damage::full(width, width),
                    )
                    .unwrap();
                if text == "battery_full" {
                    let mut wide = scene.clone();
                    let Primitive::Text { rect, .. } = &mut wide.primitives[0] else {
                        unreachable!()
                    };
                    rect.x = 12.;
                    rect.w = 40.;
                    let mut wide_pixels = vec![0; width as usize * width as usize * 4];
                    let mut wide_renderer = CpuRenderer::default();
                    wide_renderer.prepare(&wide, scale).unwrap();
                    wide_renderer
                        .render(
                            &wide,
                            ShmTarget {
                                bytes: &mut wide_pixels,
                                width,
                                height: width,
                                scale,
                                format: PixelFormat::Rgba,
                            },
                            Damage::full(width, width),
                        )
                        .unwrap();
                    let ink_pixels = pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] > 0)
                        .count();
                    let wide_ink_pixels = wide_pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] > 0)
                        .count();
                    assert_eq!(
                        ink_pixels, wide_ink_pixels,
                        "battery_full narrow box clipped ink at scale {scale}"
                    );
                }
                let (mut left, mut top) = (width, width);
                let (mut right, mut bottom) = (0, 0);
                for y in 0..width {
                    for x in 0..width {
                        if pixels[(y as usize * width as usize + x as usize) * 4 + 3] > 0 {
                            left = left.min(x);
                            top = top.min(y);
                            right = right.max(x);
                            bottom = bottom.max(y);
                        }
                    }
                }
                assert!(right >= left && bottom >= top, "{text} rendered no ink");
                let ink_x = (left + right + 1) as f32 / 2. / scale;
                let ink_y = (top + bottom + 1) as f32 / 2. / scale;
                let center_x = 20. + box_width / 2.;
                let center_y = 20. + box_height / 2.;
                assert!(
                    (ink_x - center_x).abs() <= 0.5 && (ink_y - center_y).abs() <= 0.5,
                    "{text} ink centre ({ink_x:.3}, {ink_y:.3}) is not within 0.5 logical px of button centre ({center_x:.3}, {center_y:.3}) at scale {scale}"
                );
            }
        }
    }
}

#[cfg(test)]
mod motion_transition_tests {
    use super::*;

    fn motion(duration: f64, return_duration: Option<f64>) -> Motion {
        Motion {
            id: "m".into(),
            open: true,
            duration,
            return_duration,
            return_curve: None,
            auto_open: false,
            spring: false,
            curve: None,
            edge: bead_core::Edge::Top,
            slide_distance: None,
            scale_from: None,
            fade: false,
            reveal: false,
            progress: 1.,
            parts: Vec::new(),
            art: None,
            body: None,
            origin: None,
        }
    }

    /// B0274: a host-authored close duration is used as written, longer than the open too
    /// (the review's OSD opens in .16 s and closes in .2 s); B0307: otherwise the panel profile's close.
    #[test]
    fn close_duration_may_exceed_the_open_and_defaults_to_the_profile() {
        assert_eq!(motion(0.16, Some(0.2)).transition(false).0, 0.2);
        assert_eq!(motion(0.22, Some(0.2)).transition(false).0, 0.2);
        assert_eq!(motion(0.36, None).transition(false).0, 0.18);
        assert_eq!(motion(0.2, None).transition(false).0, 0.18);
        assert_eq!(motion(0.16, Some(0.2)).transition(true).0, 0.16);
    }

    #[test]
    fn return_curve_is_honoured_and_defaults_to_the_accelerating_exit() {
        use bead_core::animation::Curve;
        assert_eq!(
            motion(0.2, None).transition(false).1,
            Curve::EmphasizedAccelerate
        );
        let mut m = motion(0.2, None);
        m.return_curve = Some(Curve::EaseInOut);
        assert_eq!(m.transition(false).1, Curve::EaseInOut);
    }

    fn settled(edge: bead_core::Edge, slide: Option<f32>, auto: bool) -> f64 {
        let mut scene = Scene::empty(800., 600.);
        let mut m = motion(0.2, None);
        (m.edge, m.slide_distance, m.auto_open) = (edge, slide, auto);
        m.body = Some(Rect::new(0., 0., 400., 800.));
        scene.motion = Some(m);
        scene.settle_open_duration();
        scene.motion.unwrap().duration
    }

    /// B0307: an unauthored open takes travel / 1600 px/s clamped to .18..=.32 s; the travel is
    /// `slide_distance`, else the body extent along its edge (width for left/right, height for top/bottom).
    #[test]
    fn an_unauthored_open_duration_follows_the_travel() {
        use bead_core::Edge::*;
        assert_eq!(
            settled(Left, Some(100.), true),
            0.18,
            "short travel clamps up"
        );
        assert!((settled(Left, Some(400.), true) - 0.25).abs() < 1e-9);
        assert_eq!(
            settled(Left, Some(2000.), true),
            0.32,
            "long travel clamps down"
        );
        assert!(
            (settled(Right, None, true) - 0.25).abs() < 1e-9,
            "width 400"
        );
        assert_eq!(settled(Top, None, true), 0.32, "height 800 clamps");
        assert!((settled(Left, Some(400.), true) - settled(Bottom, Some(400.), true)).abs() < 1e-9);
        assert_eq!(
            settled(Left, Some(400.), false),
            0.2,
            "an authored duration wins"
        );
    }
}
