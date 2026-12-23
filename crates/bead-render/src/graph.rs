// SPDX-License-Identifier: MIT
//! GraphCanvas geometry and its CPU painter (spec 0232, phase 2a). One `Primitive::Graph`
//! references shared, versioned geometry; frames compare `revision`, camera, style and
//! interaction state instead of every edge. Edges are anti-aliased hairlines and nodes
//! are coverage discs written straight into the premultiplied RGBA strip, with viewport
//! culling and edge decimation below the theme's `lod_zoom`.
use crate::{Damage, Rect};
use serde::{Deserialize, Serialize};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// World-space graph geometry, replaced as a whole whenever anything in it changes.
#[derive(Clone, Debug, Default)]
pub struct GraphGeometry {
    pub revision: u64,
    pub positions: Arc<[[f32; 2]]>,
    pub radii: Arc<[f32]>,
    pub edges: Arc<[[u32; 2]]>,
    /// Per-node highlight mask; empty means no highlight set, so nothing is dimmed.
    pub highlight: Arc<[bool]>,
    /// Per-node colour from the node's group; empty means every node uses `style.node`.
    pub colors: Arc<[[u8; 4]]>,
}
pub const MAX_GROUPS: usize = 16;
/// Alpha of nodes and edges outside a non-empty highlight set.
pub const DIM_ALPHA: u8 = 70;
/// `screen = rect.center + (world - center) * zoom`, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    pub center: [f32; 2],
    pub zoom: f32,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            center: [0., 0.],
            zoom: 1.,
        }
    }
}
impl Camera {
    pub fn to_screen(self, rect: Rect, p: [f32; 2]) -> [f32; 2] {
        [
            rect.x + rect.w * 0.5 + (p[0] - self.center[0]) * self.zoom,
            rect.y + rect.h * 0.5 + (p[1] - self.center[1]) * self.zoom,
        ]
    }
    pub fn to_world(self, rect: Rect, s: [f32; 2]) -> [f32; 2] {
        [
            self.center[0] + (s[0] - rect.x - rect.w * 0.5) / self.zoom,
            self.center[1] + (s[1] - rect.y - rect.h * 0.5) / self.zoom,
        ]
    }
}
/// Colours and thresholds resolved from theme tokens by the view layer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphStyle {
    pub node: [u8; 4],
    pub edge: [u8; 4],
    pub hover: [u8; 4],
    pub selected: [u8; 4],
    /// Ring of the keyboard-focused node.
    pub focus: [u8; 4],
    pub label: [u8; 4],
    /// Colours of node groups 1..=`group_count`; other nodes use `node`.
    pub groups: [[u8; 4]; MAX_GROUPS],
    pub group_count: u8,
    pub label_size: f32,
    /// From this zoom on, visible nodes get labels by weight until `max_labels`.
    pub label_zoom: f32,
    pub max_labels: u16,
    /// World radius of a weight-1 node.
    pub node_radius: f32,
    /// Below this zoom only every fourth unfocused edge is drawn, at `far_edge_alpha`.
    pub lod_zoom: f32,
    pub far_edge_alpha: u8,
}
impl Default for GraphStyle {
    fn default() -> Self {
        Self {
            node: [95, 150, 210, 255],
            edge: [105, 115, 130, 150],
            hover: [255, 190, 40, 255],
            selected: [255, 255, 255, 255],
            focus: [120, 190, 255, 255],
            label: [220, 220, 220, 255],
            groups: [[0; 4]; MAX_GROUPS],
            group_count: 0,
            label_size: 13.,
            label_zoom: 1.2,
            max_labels: 32,
            node_radius: 3.,
            lod_zoom: 0.8,
            far_edge_alpha: 85,
        }
    }
}
pub(crate) fn hash_graph(
    geometry: &GraphGeometry,
    camera: &Camera,
    style: &GraphStyle,
    hover: Option<u32>,
    selected: Option<u32>,
    focus: Option<u32>,
    hash: &mut impl Hasher,
) {
    // Independent canvases can have equal revision counters. Include the resource
    // identity, which stays stable across scene clones without walking its edges.
    std::ptr::hash(geometry, hash);
    geometry.revision.hash(hash);
    for v in [
        camera.center[0],
        camera.center[1],
        camera.zoom,
        style.lod_zoom,
        style.label_size,
        style.label_zoom,
        style.node_radius,
    ] {
        v.to_bits().hash(hash);
    }
    (
        style.node,
        style.edge,
        style.hover,
        style.selected,
        style.focus,
        style.label,
        style.max_labels,
        style.far_edge_alpha,
        hover,
        selected,
        focus,
    )
        .hash(hash);
}
/// The alpha edge `index` draws with (0: not drawn), given whether an end is focused.
fn edge_alpha(style: &GraphStyle, far: bool, dimmed: bool, index: usize, focus: bool) -> u8 {
    if far && !focus && !index.is_multiple_of(4) {
        return 0;
    }
    let alpha = if far {
        style.far_edge_alpha
    } else {
        style.edge[3]
    };
    if dimmed && !focus {
        (u16::from(alpha) * u16::from(DIM_ALPHA) / 255) as u8
    } else {
        alpha
    }
}

/// Local damage for an interaction-only update. Camera/style/geometry changes use
/// the ordinary viewport damage; only changed focus nodes and affected edges are visited.
pub(crate) fn interaction_damage(
    old: &crate::Primitive,
    new: &crate::Primitive,
    scale: f32,
) -> Option<Vec<Rect>> {
    let crate::Primitive::Graph {
        rect,
        geometry,
        camera,
        style,
        hover,
        selected,
        focus,
    } = new
    else {
        return None;
    };
    let crate::Primitive::Graph {
        rect: old_rect,
        geometry: old_geometry,
        camera: old_camera,
        style: old_style,
        hover: old_hover,
        selected: old_selected,
        focus: old_focus,
    } = old
    else {
        return None;
    };
    if rect != old_rect
        || !std::sync::Arc::ptr_eq(geometry, old_geometry)
        || camera != old_camera
        || style != old_style
    {
        return None;
    }
    let mut changed = Vec::new();
    for (a, b) in [
        (hover, old_hover),
        (selected, old_selected),
        (focus, old_focus),
    ] {
        if a != b {
            for id in [*a, *b].into_iter().flatten() {
                if !changed.contains(&id) {
                    changed.push(id);
                }
            }
        }
    }
    let mut regions = Vec::new();
    for &id in &changed {
        let i = id as usize;
        let Some(&p) = geometry.positions.get(i) else {
            continue;
        };
        let p = camera.to_screen(*rect, p);
        let radius = (geometry.radii.get(i).copied().unwrap_or(3.) * camera.zoom * scale)
            .clamp(1., 64.)
            / scale
            + 2.
            + 1. / scale;
        regions.push(Rect::new(
            p[0] - radius,
            p[1] - radius,
            radius * 2.,
            radius * 2.,
        ));
    }
    // B0582: only edges whose drawn alpha changes: below the LOD zoom a focused end draws a
    // decimated edge, and under a highlight it lifts the dimming (at any zoom).
    let (far, dimmed) = (camera.zoom < style.lod_zoom, !geometry.highlight.is_empty());
    let lit = |i: u32| geometry.highlight.get(i as usize).copied().unwrap_or(false);
    let focused = |ids: [Option<u32>; 3], i: u32| ids.contains(&Some(i)) || lit(i);
    let (old_ids, new_ids) = (
        [*old_hover, *old_selected, *old_focus],
        [*hover, *selected, *focus],
    );
    for (i, [a, b]) in geometry.edges.iter().enumerate() {
        if !changed.contains(a) && !changed.contains(b) {
            continue;
        }
        let alpha = |ids| edge_alpha(style, far, dimmed, i, focused(ids, *a) || focused(ids, *b));
        if alpha(old_ids) == alpha(new_ids) {
            continue;
        }
        let (Some(&a), Some(&b)) = (
            geometry.positions.get(*a as usize),
            geometry.positions.get(*b as usize),
        ) else {
            continue;
        };
        let (a, b) = (camera.to_screen(*rect, a), camera.to_screen(*rect, b));
        let pad = 2. / scale;
        regions.push(Rect::new(
            a[0].min(b[0]) - pad,
            a[1].min(b[1]) - pad,
            (a[0] - b[0]).abs() + 2. * pad,
            (a[1] - b[1]).abs() + 2. * pad,
        ));
    }
    Some(regions)
}

/// A damage strip of premultiplied RGBA pixels: rows `strip_y..` of a `width`-wide target.
pub struct Strip<'a> {
    pub bytes: &'a mut [u8],
    pub width: u32,
    pub strip_y: u32,
    /// Pixels this paint may touch, inside the strip.
    pub clip: Damage,
    pub scale: f32,
    pub offset: (f32, f32),
}
/// Steps a hairline prefetches ahead of the pixel it blends.
const AHEAD: i32 = 16;
/// `y.floor()` without the libm call (x86-64 has no SSE4.1 baseline), the same for every
/// value the hairline uses: only a sign of zero can differ, which blends identically.
fn floor(y: f32) -> f32 {
    if y.abs() < 8_388_608. {
        let t = y as i32 as f32;
        if t > y { t - 1. } else { t }
    } else {
        y.floor()
    }
}
/// The painter's blend: `color` at alpha `a` (its own alpha included, so its alpha lane counts
/// as 255) over the premultiplied pixel `px`, rounded half up.
#[cfg(any(test, not(target_arch = "x86_64")))]
fn over_scalar(mut px: [u8; 4], color: [u8; 4], a: f32) -> [u8; 4] {
    let inv = 1. - a;
    for c in 0..3 {
        px[c] = (f32::from(color[c]) * a + f32::from(px[c]) * inv + 0.5) as u8;
    }
    px[3] = (255. * a + f32::from(px[3]) * inv + 0.5) as u8;
    px
}
#[cfg(not(target_arch = "x86_64"))]
use self::over_scalar as over;
/// B0595: `over_scalar` in one SSE2 f32x4 (x86-64 baseline), byte for byte: each lane takes its
/// rounded f32 steps in its order (rustc never fuses them), and cvttps and the packs truncate and
/// saturate as `as u8` does for any sum below 2^31 (with `a` in (0, 1] it lies in [0, 256)).
#[cfg(target_arch = "x86_64")]
#[inline]
#[allow(unused_unsafe)] // The intrinsics are safe fns on newer toolchains.
fn over(px: [u8; 4], color: [u8; 4], a: f32) -> [u8; 4] {
    use std::arch::x86_64::*;
    // SAFETY: SSE2 is in the x86-64 baseline, and these intrinsics touch registers only.
    unsafe {
        let zero = _mm_setzero_si128();
        let wide = |v: [u8; 4]| {
            let v = _mm_unpacklo_epi8(_mm_cvtsi32_si128(i32::from_ne_bytes(v)), zero);
            _mm_cvtepi32_ps(_mm_unpacklo_epi16(v, zero))
        };
        let ca = _mm_mul_ps(wide([color[0], color[1], color[2], 255]), _mm_set1_ps(a));
        let pi = _mm_mul_ps(wide(px), _mm_set1_ps(1. - a));
        let v = _mm_cvttps_epi32(_mm_add_ps(_mm_add_ps(ca, pi), _mm_set1_ps(0.5)));
        _mm_cvtsi128_si32(_mm_packus_epi16(_mm_packs_epi32(v, zero), zero)).to_ne_bytes()
    }
}
struct Canvas<'a> {
    strip: Strip<'a>,
    // Inclusive pixel bounds.
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    /// B0582: inclusive bounds a hairline is clipped to whatever the damage (the graph rect in
    /// the target's columns), so a repair steps every line from the start a full paint does.
    frame: [i32; 4],
}
impl Canvas<'_> {
    #[inline]
    fn blend(&mut self, x: i32, y: i32, color: [u8; 4], coverage: f32) {
        if x < self.x0 || x > self.x1 || y < self.y0 || y > self.y1 {
            return;
        }
        let a = f32::from(color[3]) / 255. * coverage;
        if a <= 0. {
            return;
        }
        let i = self.offset((x, y));
        let px: &mut [u8; 4] = (&mut self.strip.bytes[i..i + 4]).try_into().unwrap();
        *px = over(*px, color, a);
    }
    /// Wu's anti-aliased hairline, after Liang–Barsky clipping to the frame.
    fn line(&mut self, mut p0: [f32; 2], mut p1: [f32; 2], color: [u8; 4]) {
        let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
        let (mut t0, mut t1) = (0f32, 1f32);
        let [x0, y0, x1, y1] = self.frame.map(|v| v as f32);
        let bounds = [
            (-dx, p0[0] - x0),
            (dx, x1 + 1. - p0[0]),
            (-dy, p0[1] - y0),
            (dy, y1 + 1. - p0[1]),
        ];
        for (p, q) in bounds {
            if p == 0. {
                if q < 0. {
                    return;
                }
            } else {
                let t = q / p;
                if p < 0. {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
            }
        }
        if t0 > t1 {
            return;
        }
        (p0, p1) = (
            [p0[0] + dx * t0, p0[1] + dy * t0],
            [p0[0] + dx * t1, p0[1] + dy * t1],
        );
        let steep = (p1[1] - p0[1]).abs() > (p1[0] - p0[0]).abs();
        let swap = |p: [f32; 2]| if steep { [p[1], p[0]] } else { p };
        let (mut a, mut b) = (swap(p0), swap(p1));
        if a[0] > b[0] {
            std::mem::swap(&mut a, &mut b);
        }
        let gradient = if b[0] == a[0] {
            1.
        } else {
            (b[1] - a[1]) / (b[0] - a[0])
        };
        let plot = |canvas: &mut Self, x: f32, y: f32, c: f32| {
            let (px, py) = if steep { (y, x) } else { (x, y) };
            canvas.blend(px as i32, py as i32, color, c);
        };
        let mut y = a[1] + gradient * (a[0].round() - a[0]);
        let (x_start, x_end) = (a[0].round() as i32, b[0].round() as i32);
        let ahead = gradient * AHEAD as f32;
        let (lo, hi) = if steep {
            (self.y0, self.y1)
        } else {
            (self.x0, self.x1)
        };
        for x in x_start..=x_end.min(hi) {
            if x >= lo {
                // B0582: a steep line enters another row (another page) at every step, so the
                // blend's load of the pixel stalled; ask for the pixel AHEAD steps on early.
                let (ax, ay) = (x + AHEAD, (y + ahead) as i32);
                self.prefetch(if steep { (ay, ax) } else { (ax, ay) });
                let fy = floor(y);
                let frac = y - fy;
                plot(self, x as f32, fy, 1. - frac);
                plot(self, x as f32, fy + 1., frac);
            }
            y += gradient;
        }
    }
    /// The byte offset of pixel (x, y), clamped into the canvas.
    fn offset(&self, (x, y): (i32, i32)) -> usize {
        let (x, y) = (x.clamp(self.x0, self.x1), y.clamp(self.y0, self.y1));
        ((y as u32 - self.strip.strip_y) as usize * self.strip.width as usize + x as usize) * 4
    }
    /// A hint only: no architectural effect, so the pixels cannot change.
    #[inline]
    #[allow(unused_unsafe)] // The intrinsic is a safe fn on newer toolchains.
    fn prefetch(&self, pixel: (i32, i32)) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            let p = self.strip.bytes[self.offset(pixel)..].as_ptr().cast::<i8>();
            // SAFETY: a prefetch reads nothing architecturally and never faults.
            unsafe { _mm_prefetch::<_MM_HINT_T0>(p) };
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = pixel;
    }
    fn disc(&mut self, c: [f32; 2], r: f32, color: [u8; 4]) {
        let x0 = ((c[0] - r - 1.).floor() as i32).max(self.x0);
        let x1 = ((c[0] + r + 1.).ceil() as i32).min(self.x1);
        let y0 = ((c[1] - r - 1.).floor() as i32).max(self.y0);
        let y1 = ((c[1] + r + 1.).ceil() as i32).min(self.y1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (dx, dy) = (x as f32 + 0.5 - c[0], y as f32 + 0.5 - c[1]);
                let coverage = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0., 1.);
                if coverage > 0. {
                    self.blend(x, y, color, coverage);
                }
            }
        }
    }
}
/// Paint `geometry` through `camera` into `rect`, clipped to the strip's clip and the rect.
#[allow(clippy::too_many_arguments)] // One painter for every interaction state.
pub fn paint(
    strip: Strip<'_>,
    rect: Rect,
    geometry: &GraphGeometry,
    camera: Camera,
    style: &GraphStyle,
    hover: Option<u32>,
    selected: Option<u32>,
    focus: Option<u32>,
) {
    let scale = strip.scale;
    let (ox, oy) = strip.offset;
    let left = ((rect.x + ox) * scale).floor() as i32;
    let top = ((rect.y + oy) * scale).floor() as i32;
    let right = ((rect.x + ox + rect.w) * scale).ceil() as i32 - 1;
    let bottom = ((rect.y + oy + rect.h) * scale).ceil() as i32 - 1;
    let (clip, last) = (strip.clip, strip.width as i32 - 1);
    let mut canvas = Canvas {
        x0: left.max(clip.x as i32),
        y0: top.max(clip.y as i32),
        x1: right.min((clip.x + clip.w) as i32 - 1),
        y1: bottom.min((clip.y + clip.h) as i32 - 1),
        frame: [left.max(0), top.max(0), right.min(last), bottom],
        strip,
    };
    if canvas.x1 < canvas.x0 || canvas.y1 < canvas.y0 || !camera.zoom.is_finite() {
        return;
    }
    let a = camera.zoom * scale;
    let bx = (rect.x + ox + rect.w * 0.5) * scale - camera.center[0] * a;
    let by = (rect.y + oy + rect.h * 0.5) * scale - camera.center[1] * a;
    let device = |p: [f32; 2]| [p[0] * a + bx, p[1] * a + by];
    let n = geometry.positions.len();
    let far = camera.zoom < style.lod_zoom;
    let dimmed = !geometry.highlight.is_empty();
    let focused = |i: usize| {
        [hover, selected, focus].contains(&Some(i as u32))
            || geometry.highlight.get(i).copied().unwrap_or(false)
    };
    let dim = |mut color: [u8; 4], focus: bool| {
        if dimmed && !focus {
            color[3] = (u16::from(color[3]) * u16::from(DIM_ALPHA) / 255) as u8;
        }
        color
    };
    // A hairline's plots reach 1.5 px past its ends (half a step, then the row below).
    let (fx0, fy0, fx1, fy1) = (
        canvas.x0 as f32 - 2.,
        canvas.y0 as f32 - 2.,
        canvas.x1 as f32 + 2.,
        canvas.y1 as f32 + 2.,
    );
    for (i, [s, t]) in geometry.edges.iter().enumerate() {
        let (s, t) = (*s as usize, *t as usize);
        if s >= n || t >= n {
            continue;
        }
        let alpha = edge_alpha(style, far, dimmed, i, focused(s) || focused(t));
        if alpha == 0 {
            continue;
        }
        let (p, q) = (device(geometry.positions[s]), device(geometry.positions[t]));
        if p[0].max(q[0]) < fx0
            || p[0].min(q[0]) > fx1
            || p[1].max(q[1]) < fy0
            || p[1].min(q[1]) > fy1
        {
            continue;
        }
        let [r, g, b, _] = style.edge;
        canvas.line(p, q, [r, g, b, alpha]);
    }
    for i in 0..n {
        let p = device(geometry.positions[i]);
        let r = (geometry.radii.get(i).copied().unwrap_or(3.) * a).clamp(1., 64.);
        let ring = r + 2. * scale;
        if p[0] + ring < fx0 || p[0] - ring > fx1 || p[1] + ring < fy0 || p[1] - ring > fy1 {
            continue;
        }
        if Some(i as u32) == hover {
            canvas.disc(p, ring, style.hover);
        } else if Some(i as u32) == selected {
            canvas.disc(p, ring, style.selected);
        } else if Some(i as u32) == focus {
            canvas.disc(p, ring, style.focus);
        }
        let color = geometry.colors.get(i).copied().unwrap_or(style.node);
        canvas.disc(p, r, dim(color, focused(i)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PixelFormat, Primitive, ShmTarget};
    use std::sync::Arc;

    fn seeded(n: usize, m: usize) -> GraphGeometry {
        let mut state = 0xb0232_u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 32) as u32) as f32 / u32::MAX as f32
        };
        GraphGeometry {
            revision: 1,
            positions: (0..n)
                .map(|_| [next() * 1480. - 740., next() * 1000. - 500.])
                .collect::<Vec<_>>()
                .into(),
            radii: vec![3.; n].into(),
            edges: (0..m)
                .map(|_| {
                    [
                        (next() * n as f32) as u32 % n as u32,
                        (next() * n as f32) as u32 % n as u32,
                    ]
                })
                .collect::<Vec<_>>()
                .into(),
            ..Default::default()
        }
    }
    fn strip(w: u32, h: u32) -> Vec<u8> {
        vec![0; (w * h * 4) as usize]
    }
    fn paint_into(
        bytes: &mut [u8],
        w: u32,
        h: u32,
        geometry: &GraphGeometry,
        camera: Camera,
        hover: Option<u32>,
    ) {
        paint(
            Strip {
                bytes,
                width: w,
                strip_y: 0,
                clip: Damage::full(w, h),
                scale: 1.,
                offset: (0., 0.),
            },
            Rect::new(0., 0., w as f32, h as f32),
            geometry,
            camera,
            &GraphStyle::default(),
            hover,
            None,
            None,
        );
    }
    fn alpha_sum(bytes: &[u8]) -> u64 {
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[3]))
            .sum()
    }

    #[test]
    fn paints_inside_the_rect_and_marks_hover() {
        let geometry = GraphGeometry {
            revision: 1,
            positions: Arc::from([[-10., 0.], [10., 0.], [500., 500.]]),
            radii: Arc::from([3.; 3]),
            edges: Arc::from([[0, 1], [1, 2]]),
            ..Default::default()
        };
        let (w, h) = (64, 64);
        let mut plain = strip(w, h);
        paint_into(&mut plain, w, h, &geometry, Camera::default(), None);
        assert!(alpha_sum(&plain) > 0);
        // Nothing lands outside the rect, even with an edge leaving it.
        let mut bytes = strip(w, h);
        paint(
            Strip {
                bytes: &mut bytes,
                width: w,
                strip_y: 0,
                clip: Damage::full(w, h),
                scale: 1.,
                offset: (0., 0.),
            },
            Rect::new(8., 8., 16., 16.),
            &geometry,
            Camera::default(),
            &GraphStyle::default(),
            None,
            None,
            None,
        );
        for y in 0..h {
            for x in 0..w {
                let a = bytes[((y * w + x) * 4 + 3) as usize];
                assert!(
                    (8..24).contains(&x) && (8..24).contains(&y) || a == 0,
                    "pixel {x},{y} painted outside the rect"
                );
            }
        }
        let mut hovered = strip(w, h);
        paint_into(&mut hovered, w, h, &geometry, Camera::default(), Some(0));
        assert!(
            alpha_sum(&hovered) > alpha_sum(&plain),
            "hover ring adds coverage"
        );
    }
    #[test]
    fn highlight_keeps_its_nodes_and_edges_and_dims_the_rest() {
        // Node 0 is lit; edge 0-1 touches it, edge 2-3 does not.
        let positions: Arc<[[f32; 2]]> =
            Arc::from([[-20., -10.], [20., -10.], [-20., 10.], [20., 10.]]);
        let plain = GraphGeometry {
            revision: 1,
            positions,
            radii: Arc::from([3.; 4]),
            edges: Arc::from([[0, 1], [2, 3]]),
            ..Default::default()
        };
        let lit = GraphGeometry {
            highlight: Arc::from([true, false, false, false]),
            ..plain.clone()
        };
        let (w, h) = (64, 64);
        let (mut a, mut b) = (strip(w, h), strip(w, h));
        paint_into(&mut a, w, h, &plain, Camera::default(), None);
        paint_into(&mut b, w, h, &lit, Camera::default(), None);
        let alpha = |p: &[u8], x: u32, y: u32| p[((y * w + x) * 4 + 3) as usize];
        // Node centres sit at (12, 22), (52, 22), (12, 42), (52, 42); edge midpoints at x 32.
        assert_eq!(alpha(&b, 12, 22), alpha(&a, 12, 22), "lit node");
        assert_eq!(alpha(&b, 32, 22), alpha(&a, 32, 22), "edge of the lit node");
        assert!(
            alpha(&a, 52, 22) > 0 && alpha(&b, 52, 22) < alpha(&a, 52, 22),
            "neighbour dims"
        );
        assert!(alpha(&b, 32, 42) < alpha(&a, 32, 42), "unrelated edge dims");
        assert!(alpha(&b, 12, 42) < alpha(&a, 12, 42), "unrelated node dims");
    }
    #[test]
    fn far_zoom_decimates_edges() {
        let geometry = seeded(400, 2000);
        let (w, h) = (256, 256);
        let near = Camera {
            center: [0., 0.],
            zoom: 1.,
        };
        let far = Camera {
            center: [0., 0.],
            zoom: 0.5,
        };
        let mut a = strip(w, h);
        paint_into(&mut a, w, h, &geometry, near, None);
        let mut b = strip(w, h);
        paint_into(&mut b, w, h, &geometry, far, None);
        assert!(alpha_sum(&b) < alpha_sum(&a));
    }

    #[test]
    fn the_hairline_floor_is_f32_floor_and_its_hint_stays_in_the_canvas() {
        for y in [-2.5, -0.75, -0., 0.25, 7.999, 1e6 + 0.5, 3e9, -3e9] {
            assert_eq!(floor(y), y.floor(), "{y}");
        }
        assert!(floor(f32::NAN).is_nan() && floor(f32::INFINITY) == f32::INFINITY);
        // A steep edge down to the last row: the hints 16 rows past its end clamp into the strip.
        let geometry = GraphGeometry {
            revision: 1,
            positions: Arc::from([[0., -31.], [1., 31.]]),
            radii: Arc::from([1.; 2]),
            edges: Arc::from([[0, 1]]),
            ..Default::default()
        };
        let (w, h) = (32, 64);
        let mut bytes = strip(w, h);
        paint_into(&mut bytes, w, h, &geometry, Camera::default(), None);
        let alpha = |x: u32, y: u32| bytes[((y * w + x) * 4 + 3) as usize];
        assert!(alpha(16, 20) > 0 && alpha(17, 62) > 0, "the edge is drawn");
    }
    #[test]
    fn a_hairline_repaired_in_any_region_matches_the_full_paint() {
        // Shallow, steep and diagonal edges at scale 1.5, painted whole, then region by region.
        let geometry = GraphGeometry {
            revision: 1,
            positions: Arc::from([[-19.3, -11.7], [17.9, 2.1], [3.3, 13.6], [-6.1, -14.2]]),
            radii: Arc::from([0.5; 4]),
            edges: Arc::from([[0, 1], [1, 2], [2, 3], [3, 1], [0, 2]]),
            ..Default::default()
        };
        let (w, h) = (64, 48);
        let draw = |bytes: &mut [u8], clip| {
            let strip = Strip {
                bytes,
                width: w,
                strip_y: 0,
                clip,
                scale: 1.5,
                offset: (0., 0.),
            };
            paint(
                strip,
                Rect::new(0., 0., 42., 32.),
                &geometry,
                Camera::default(),
                &GraphStyle::default(),
                None,
                None,
                None,
            );
        };
        let mut full = strip(w, h);
        draw(&mut full, Damage::full(w, h));
        for x in (0..w).step_by(7) {
            for y in (0..h).step_by(5) {
                let region = Damage {
                    x,
                    y,
                    w: (w - x).min(9),
                    h: (h - y).min(6),
                };
                let mut part = strip(w, h);
                draw(&mut part, region);
                for row in y..y + region.h {
                    let start = ((row * w + x) * 4) as usize;
                    let span = start..start + (region.w * 4) as usize;
                    assert_eq!(part[span.clone()], full[span], "{region:?} row {row}");
                }
            }
        }
    }
    #[test]
    fn the_sse2_blend_matches_the_scalar_blend_byte_for_byte() {
        // B0595: every byte in every pixel lane (odd strides), alphas 0, 1, 127, 254 and 255,
        // coverages 0, 1e-7, 0.5, 1, 1 - 1 ulp, 2 (both saturations), the hundredths (sums land
        // on exact halves there, so a reordered f32 add shows) and seeded random ones.
        let mut state = 0xb0595_u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 32) as u32) as f32 / u32::MAX as f32
        };
        let mut coverages = vec![0., 1e-7, 0.5, 1., 1f32.next_down(), 2.];
        coverages.extend((1..100).map(|k| k as f32 / 100.));
        coverages.extend((0..200).map(|_| next()));
        for alpha in [0u8, 1, 127, 254, 255] {
            for [r, g, b] in [[0; 3], [255; 3], [1, 128, 254], [37, 200, 99], [9, 0, 7]] {
                let color = [r, g, b, alpha];
                for &coverage in &coverages {
                    let a = f32::from(alpha) / 255. * coverage;
                    for v in 0..=255u8 {
                        let px = [1u8, 7, 31, 101].map(|m| v.wrapping_mul(m) ^ m);
                        assert_eq!(
                            over(px, color, a),
                            over_scalar(px, color, a),
                            "{color:?} {coverage} {px:?}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn a_far_hover_damages_only_the_edges_it_toggles() {
        // Edge 0 (to the far node 1) draws at every zoom, edge 1 (to node 2) only with a
        // focused end.
        let geometry = Arc::new(GraphGeometry {
            positions: Arc::from([[0., 0.], [150., 80.], [10., 10.]]),
            radii: Arc::from([3.; 3]),
            edges: Arc::from([[0, 1], [0, 2]]),
            ..Default::default()
        });
        let graph = |hover| Primitive::Graph {
            rect: Rect::new(0., 0., 400., 300.),
            geometry: geometry.clone(),
            camera: Camera {
                center: [0., 0.],
                zoom: 0.5,
            },
            style: GraphStyle::default(),
            hover,
            selected: None,
            focus: None,
        };
        let regions = interaction_damage(&graph(None), &graph(Some(0)), 1.).unwrap();
        // Node 0's ring (radius 4.5 at (200, 150)) and edge 0-2 to (205, 155); not edge 0-1.
        let area: f32 = regions.iter().map(|r| r.w * r.h).sum();
        assert!(area < 200., "{regions:?}");
        assert!(regions.iter().all(|r| r.x + r.w < 220.), "{regions:?}");
    }
    #[test]
    fn interaction_damage_matches_full_repaint() {
        use crate::tree::{Frame, Item, paint};
        let plain = GraphGeometry {
            positions: Arc::from([[-30., -10.], [20., 10.], [50., -20.], [-60., 30.]]),
            radii: Arc::from([3.; 4]),
            edges: Arc::from([[0, 1], [1, 2], [3, 0]]),
            ..Default::default()
        };
        // B0582: under a highlight a focused end also lifts its edges' dimming, at any zoom.
        let lit = GraphGeometry {
            highlight: Arc::from([false, false, false, true]),
            ..plain.clone()
        };
        for (geometry, scale) in [plain, lit]
            .map(Arc::new)
            .into_iter()
            .flat_map(|g| [1., 1.25, 1.5].map(|s| (g.clone(), s)))
        {
            for zoom in [0.5, 1.] {
                let (w, h) = (240, 160);
                let frame = |hover, selected| Frame {
                    native_resource_budget: None,
                    _assets: vec![],
                    scale,
                    key: 0,
                    layer_count: 0,
                    layers: vec![],
                    edges: Vec::new(),
                    _accounting: None,
                    items: vec![Item {
                        image: None,
                        id: "graph".into(),
                        clip: None,
                        raster: None,
                        primitive: Primitive::Graph {
                            rect: Rect::new(0., 0., 160., 100.),
                            geometry: geometry.clone(),
                            camera: Camera {
                                center: [0., 0.],
                                zoom,
                            },
                            style: GraphStyle::default(),
                            hover,
                            selected,
                            focus: selected,
                        },
                    }],
                };
                let old = frame(Some(0), None);
                let new = frame(Some(1), Some(2));
                let mut tracker = crate::damage::FrameDamage::default();
                tracker.update(&old, (0., 0.), 1., w, h).unwrap();
                let dirty = tracker.update(&new, (0., 0.), 1., w, h).unwrap();
                assert!(dirty.iter().map(|r| r.w * r.h).sum::<u32>() < w * h / 2);
                let mut partial = vec![0; (w * h * 4) as usize];
                let mut full = partial.clone();
                let draw = |frame: &Frame, bytes: &mut [u8], damage| {
                    paint(
                        frame,
                        (0., 0.),
                        ShmTarget {
                            bytes,
                            width: w,
                            height: h,
                            scale,
                            format: PixelFormat::Rgba,
                        },
                        damage,
                    )
                    .unwrap();
                };
                draw(&old, &mut partial, Damage::full(w, h));
                for region in dirty {
                    draw(&new, &mut partial, region);
                }
                draw(&new, &mut full, Damage::full(w, h));
                let lit = !geometry.highlight.is_empty();
                assert_eq!(partial, full, "scale={scale} zoom={zoom} lit={lit}");
            }
        }
    }
}
