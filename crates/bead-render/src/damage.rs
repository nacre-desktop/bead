// SPDX-License-Identifier: MIT
//! Semantic surface damage, independent of back-buffer repaint history.
use crate::{
    Damage, Rect,
    tree::{Frame, hash_primitive, rect},
};
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
/// B0564: process-local keys hash with fixed-seed foldhash (deterministic), not SipHash; B0570:
/// the content, raster and layer keys too.
pub(crate) const KEYS: foldhash::quality::FixedState = foldhash::quality::FixedState::with_seed(0);
#[cfg(test)]
thread_local! {
    static GRAPH_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[derive(Clone)]
struct Record {
    key: u64,
    /// The item's id hash: pairs the same item across a hand-over where the item count changed.
    id: u64,
    /// A plain filled rounded rect's fill and radius (its size may change).
    solid: Option<([u8; 4], f32)>,
    bounds: Damage,
    geometry: Rect,
    clip: Option<Rect>,
    opacity: u32,
    graph: Option<Arc<crate::Primitive>>,
}
impl Record {
    fn same_pixels(&self, other: &Self) -> bool {
        self.key == other.key
            && self.bounds == other.bounds
            && self.geometry == other.geometry
            && self.clip == other.clip
            && self.opacity == other.opacity
    }
}
#[derive(Clone, Default)]
pub struct FrameDamage {
    previous: Vec<Record>,
    dimensions: Option<(u32, u32, u32)>,
    alignment: Vec<u16>,
    /// The last frozen-snapshot group painted (buffer pixels), while frames come from a snapshot.
    group: Option<Damage>,
}
fn intersect(a: Damage, b: Damage) -> Damage {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Damage {
        x,
        y,
        w: (a.x + a.w).min(b.x + b.w).saturating_sub(x),
        h: (a.y + a.h).min(b.y + b.h).saturating_sub(y),
    }
}
/// The pixels in exactly one of two rectangles when they differ along one axis only (else both rectangles).
fn clip_difference(a: Damage, b: Damage) -> Vec<Damage> {
    let strip = |from: u32, to: u32| (from.min(to), from.max(to));
    if a.x == b.x && a.w == b.w && (a.y == b.y || a.y + a.h == b.y + b.h) {
        let (from, to) = if a.y == b.y {
            strip(a.y + a.h, b.y + b.h)
        } else {
            strip(a.y, b.y)
        };
        return vec![Damage {
            x: a.x,
            y: from,
            w: a.w,
            h: to - from,
        }];
    }
    if a.y == b.y && a.h == b.h && (a.x == b.x || a.x + a.w == b.x + b.w) {
        let (from, to) = if a.x == b.x {
            strip(a.x + a.w, b.x + b.w)
        } else {
            strip(a.x, b.x)
        };
        return vec![Damage {
            x: from,
            y: a.y,
            w: to - from,
            h: a.h,
        }];
    }
    vec![a, b]
}
/// The rows (or columns) in which a rounded rect of `radius` differs after growing or shrinking at one
/// end only: from the old far corners to the new far edge. None when it moved, changed on both axes
/// or is short enough for its radius to clamp.
fn grown_band(old: Rect, new: Rect, radius: f32) -> Option<Rect> {
    let m = radius + 2.;
    let vertical = |o: Rect, n: Rect| {
        if o.x != n.x || o.w != n.w || o.h.min(n.h) <= 2. * m {
            return None;
        }
        let (o_end, n_end) = (o.y + o.h, n.y + n.h);
        let (from, to) = if o.y == n.y {
            (o_end.min(n_end) - m, o_end.max(n_end) + 2.)
        } else if o_end == n_end {
            (o.y.min(n.y) - 2., o.y.max(n.y) + m)
        } else {
            return None;
        };
        Some(Rect::new(o.x - 2., from, o.w + 4., to - from))
    };
    let swap = |r: Rect| Rect::new(r.y, r.x, r.h, r.w);
    vertical(old, new).or_else(|| vertical(swap(old), swap(new)).map(swap))
}
fn add(regions: &mut Vec<Damage>, mut next: Damage) {
    if next.w == 0 || next.h == 0 {
        return;
    }
    let mut i = 0;
    while i < regions.len() {
        let old = regions[i];
        if next.x <= old.x + old.w
            && old.x <= next.x + next.w
            && next.y <= old.y + old.h
            && old.y <= next.y + next.h
        {
            next = next.union(regions.swap_remove(i));
            i = 0;
        } else {
            i += 1;
        }
    }
    regions.push(next);
}
/// Pair one unmatched run: the same item (by id) first, so an item inserted or removed ahead of the
/// run (a reveal's edge piece at a hand-over) does not shift every later pair; the rest by position.
fn pair_run(
    old: &[Record],
    new: &[Record],
    o: std::ops::Range<usize>,
    n: std::ops::Range<usize>,
    pairs: &mut Vec<(Option<usize>, Option<usize>)>,
) {
    let mut ids = std::collections::HashMap::with_capacity_and_hasher(n.len(), KEYS);
    for j in n.clone() {
        ids.entry(new[j].id).or_insert(j);
    }
    let mut taken = vec![false; n.len()];
    let mut rest = Vec::new();
    for i in o {
        // An identical pair is left to the positional fallback: its order against others may have changed.
        match ids.get(&old[i].id) {
            Some(&j) if !taken[j - n.start] && !old[i].same_pixels(&new[j]) => {
                taken[j - n.start] = true;
                pairs.push((Some(i), Some(j)));
            }
            _ => rest.push(i),
        }
    }
    let mut free = n.clone().filter(|j| !taken[j - n.start]);
    for i in rest {
        pairs.push((Some(i), free.next()));
    }
    pairs.extend(free.map(|j| (None, Some(j))));
}
/// Pair the items that differ between two frames, in order. Identical records are matched by a
/// bounded longest-common-subsequence over the differing middle; each unmatched run between two
/// matches then pairs by position, with the surplus an insertion or a removal.
fn align(
    old: &[Record],
    new: &[Record],
    length: &mut Vec<u16>,
) -> Vec<(Option<usize>, Option<usize>)> {
    const CELLS: usize = 1 << 16;
    let common = old.len().min(new.len());
    let prefix = (0..common)
        .take_while(|&k| old[k].same_pixels(&new[k]))
        .count();
    let suffix = (0..common - prefix)
        .take_while(|&k| old[old.len() - 1 - k].same_pixels(&new[new.len() - 1 - k]))
        .count();
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    let (rows, columns) = (old_end - prefix, new_end - prefix);
    let mut anchors = Vec::new();
    if rows > 0 && columns > 0 && rows * columns <= CELLS {
        let width = columns + 1;
        length.resize((rows + 1) * width, 0);
        length.fill(0);
        for i in (0..rows).rev() {
            for j in (0..columns).rev() {
                length[i * width + j] = if old[prefix + i].same_pixels(&new[prefix + j]) {
                    length[(i + 1) * width + j + 1] + 1
                } else {
                    length[(i + 1) * width + j].max(length[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < rows && j < columns {
            if old[prefix + i].same_pixels(&new[prefix + j]) {
                anchors.push((prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if length[(i + 1) * width + j] >= length[i * width + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    anchors.push((old_end, new_end));
    let mut pairs = Vec::new();
    let (mut o, mut n) = (prefix, prefix);
    for (anchor_old, anchor_new) in anchors {
        pair_run(old, new, o..anchor_old, n..anchor_new, &mut pairs);
        (o, n) = (anchor_old + 1, anchor_new + 1);
    }
    pairs
}
impl FrameDamage {
    pub fn update(
        &mut self,
        frame: &Frame,
        offset: (f32, f32),
        opacity: f32,
        width: u32,
        height: u32,
    ) -> crate::Result<Vec<Damage>> {
        let mut current = Vec::with_capacity(frame.items.len());
        let mut dirty = Vec::new();
        // Pixels painted from a frozen group are not in `previous`: repaint once in full.
        let changed_size = self.group.take().is_some()
            || self.dimensions != Some((width, height, frame.scale.to_bits()));
        for (index, item) in frame.items.iter().enumerate() {
            let source = if let Some(raster) = &item.raster {
                let original = rect(&item.primitive);
                let (w, h) = raster.extent(original, frame.scale);
                Rect::new(
                    original.x + raster.origin.0 as f32 / frame.scale,
                    original.y + raster.origin.1 as f32 / frame.scale,
                    w as f32 / frame.scale,
                    h as f32 / frame.scale,
                )
            } else {
                rect(&item.primitive)
            };
            let geometry = source.translated(offset.0, offset.1);
            let pad = match item.primitive {
                crate::Primitive::Rounded { border, .. } => border.map_or(1., |(_, w)| w / 2. + 1.),
                crate::Primitive::Arc { .. } => 1.,
                _ => 0.,
            };
            let mut bounds = Rect::new(
                geometry.x - pad,
                geometry.y - pad,
                geometry.w + pad * 2.,
                geometry.h + pad * 2.,
            )
            .pixels(frame.scale, width, height);
            let clip = item.clip.map(|c| c.translated(offset.0, offset.1));
            if let Some(c) = clip {
                bounds = intersect(bounds, c.pixels(frame.scale, width, height));
            }
            let key = if let Some(raster) = &item.raster {
                raster.key
            } else if let Some(image) = &item.image {
                image.key
            } else {
                let mut h = KEYS.build_hasher();
                hash_primitive(&item.primitive, false, &mut h);
                h.finish()
            };
            // Raster and image keys leave out the draw-time opacity, which still changes the pixels.
            let key = if item.primitive.opacity() < 1. {
                KEYS.hash_one((key, item.primitive.opacity().to_bits()))
            } else {
                key
            };
            // B0564: an unchanged graph keeps last frame's copy; its key leaves out `style.groups`.
            let graph = matches!(item.primitive, crate::Primitive::Graph { .. }).then(|| {
                let style = |p: &crate::Primitive| match p {
                    crate::Primitive::Graph { style, .. } => Some(*style),
                    _ => None,
                };
                self.previous
                    .get(index)
                    .filter(|old| old.key == key)
                    .and_then(|old| old.graph.clone())
                    .filter(|old| style(old) == style(&item.primitive))
                    .unwrap_or_else(|| {
                        #[cfg(test)]
                        GRAPH_COPIES.set(GRAPH_COPIES.get() + 1);
                        Arc::new(item.primitive.clone())
                    })
            });
            let next = Record {
                key,
                id: KEYS.hash_one(&item.id),
                solid: match item.primitive {
                    crate::Primitive::Rounded {
                        radius,
                        fill,
                        border: None,
                        ..
                    } => Some((fill, radius)),
                    _ => None,
                },
                bounds,
                geometry,
                clip,
                opacity: opacity.to_bits(),
                graph,
            };
            current.push(next);
        }
        // Damage is a comparison of ordered pixels, not UI state IDs. Identical items stay clean even
        // when an insert or removal moved their paint slot (grid <-> list keeps the search bar).
        for (old, new) in align(&self.previous, &current, &mut self.alignment) {
            let (old, new) = (
                old.map(|i| &self.previous[i]),
                new.map(|i| (&frame.items[i], &current[i])),
            );
            match (old, new) {
                (None, None) => {}
                (None, Some((_, next))) => add(&mut dirty, next.bounds),
                (Some(old), None) => add(&mut dirty, old.bounds),
                (Some(old), Some((item, next))) => {
                    if old.same_pixels(next) {
                        continue;
                    }
                    if old.geometry == next.geometry
                        && old.clip == next.clip
                        && old.opacity == next.opacity
                        && let (Some(a), Some(b)) = (&old.graph, &next.graph)
                        && let Some(regions) = crate::graph::interaction_damage(a, b, frame.scale)
                    {
                        for region in regions {
                            add(
                                &mut dirty,
                                intersect(
                                    region.translated(offset.0, offset.1).pixels(
                                        frame.scale,
                                        width,
                                        height,
                                    ),
                                    next.bounds,
                                ),
                            );
                        }
                        continue;
                    }
                    // A stretched raster's `changed` is in its own texels, not the drawn ones.
                    if let Some(raster) = &item.raster
                        && raster.stretch.is_none()
                        && raster.base_key == Some(old.key)
                        && old.geometry.x == next.geometry.x
                        && old.geometry.y == next.geometry.y
                        && old.clip == next.clip
                        && old.opacity == next.opacity
                    {
                        let d = raster.changed;
                        let mut changed = Rect::new(
                            next.geometry.x + d.x as f32 / frame.scale,
                            next.geometry.y + d.y as f32 / frame.scale,
                            d.w as f32 / frame.scale,
                            d.h as f32 / frame.scale,
                        )
                        .pixels(frame.scale, width, height);
                        if let Some(c) = next.clip {
                            changed = intersect(changed, c.pixels(frame.scale, width, height));
                        }
                        add(&mut dirty, changed);
                    } else if old.key == next.key
                        && old.geometry == next.geometry
                        && old.opacity == next.opacity
                        && old.clip != next.clip
                    {
                        // Only the clip moved (a reveal window): the pixels between the two clip edges.
                        for part in clip_difference(old.bounds, next.bounds) {
                            add(&mut dirty, part);
                        }
                    } else if old.clip == next.clip
                        && old.opacity == next.opacity
                        && let (Some((fill, radius)), Some(other)) = (old.solid, next.solid)
                        && (fill, radius) == other
                        && let Some(band) = grown_band(old.geometry, next.geometry, radius)
                    {
                        // A plain rounded rect that only grew or shrank: its far corners and the added strip.
                        let band = band.pixels(frame.scale, width, height);
                        add(&mut dirty, intersect(band, old.bounds.union(next.bounds)));
                    } else {
                        add(&mut dirty, old.bounds);
                        add(&mut dirty, next.bounds);
                    }
                }
            }
        }
        self.previous = current;
        self.dimensions = Some((width, height, frame.scale.to_bits()));
        if changed_size {
            return Ok(vec![Damage::full(width, height)]);
        }
        // Greedy minimum extra area; retain at most four compositor rectangles.
        while dirty.len() > 4 {
            let mut best = (u64::MAX, 0, 1);
            for a in 0..dirty.len() {
                for b in a + 1..dirty.len() {
                    let union = dirty[a].union(dirty[b]);
                    let cost = u64::from(union.w) * u64::from(union.h)
                        - u64::from(dirty[a].w) * u64::from(dirty[a].h)
                        - u64::from(dirty[b].w) * u64::from(dirty[b].h);
                    if cost < best.0 {
                        best = (cost, a, b);
                    }
                }
            }
            let b = dirty.swap_remove(best.2);
            let a = dirty.swap_remove(best.1);
            add(&mut dirty, a.union(b));
        }
        Ok(dirty)
    }
    /// A frozen CPU snapshot paints one flattened group of the scene `bounds` at `offset` (and
    /// clears the rest of the damage): damage where the group was and where it is now.
    pub fn update_group(
        &mut self,
        bounds: Rect,
        offset: (f32, f32),
        scale: f32,
        width: u32,
        height: u32,
    ) -> Vec<Damage> {
        // The blit rounds the origin and covers the ceiled group size (TreeCpuRenderer::render).
        let (x, y) = (
            ((offset.0 + bounds.x) * scale).round(),
            ((offset.1 + bounds.y) * scale).round(),
        );
        let clamp = |v: f32, max: u32| v.clamp(0., max as f32) as u32;
        let (left, top) = (clamp(x, width), clamp(y, height));
        let painted = Damage {
            x: left,
            y: top,
            w: clamp(x + (bounds.w * scale).ceil(), width) - left,
            h: clamp(y + (bounds.h * scale).ceil(), height) - top,
        };
        let dimensions = Some((width, height, scale.to_bits()));
        let previous = self
            .group
            .replace(painted)
            .filter(|_| self.dimensions == dimensions);
        self.previous.clear();
        self.dimensions = dimensions;
        let damage = previous.map_or(Damage::full(width, height), |p| p.union(painted));
        if damage.w == 0 || damage.h == 0 {
            return Vec::new();
        }
        vec![damage]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn solid(id: &str, rect: Rect, clip: Option<Rect>) -> crate::tree::Item {
        crate::tree::Item {
            image: None,
            id: id.into(),
            primitive: crate::Primitive::Rounded {
                rect,
                radius: 8.,
                fill: [10, 20, 30, 255],
                border: None,
                radial: None,
            },
            clip,
            raster: None,
        }
    }
    fn frame(items: Vec<crate::tree::Item>) -> Frame {
        Frame {
            native_resource_budget: None,
            _assets: Vec::new(),
            items,
            scale: 1.,
            key: 0,
            layer_count: 0,
            layers: vec![],
            edges: Vec::new(),
            _accounting: None,
        }
    }
    #[test]
    fn a_rounded_rect_growing_or_shrinking_damages_its_far_corners_and_the_strip() {
        for (from, to) in [(100., 120.), (120., 100.)] {
            let mut damage = FrameDamage::default();
            let body = |h| frame(vec![solid("body", Rect::new(10., 0., 200., h), None)]);
            damage.update(&body(from), (0., 0.), 1., 300, 300).unwrap();
            let dirty = damage.update(&body(to), (0., 0.), 1., 300, 300).unwrap();
            assert_eq!(dirty.len(), 1);
            let d = dirty[0];
            assert!(d.y >= 80 && d.y <= 92, "{d:?}");
            assert!(d.y + d.h >= 120 && d.h <= 42, "{d:?}");
        }
        let (short, moved) = (Rect::new(0., 0., 50., 15.), Rect::new(0., 4., 50., 120.));
        assert_eq!(grown_band(short, Rect::new(0., 0., 50., 25.), 8.), None);
        assert_eq!(grown_band(Rect::new(0., 0., 50., 100.), moved, 8.), None);
    }
    #[test]
    fn an_item_inserted_ahead_of_a_clip_change_does_not_damage_the_whole_run() {
        // A reveal's hand-over: an edge piece is inserted at index 1 and every later item gets a clip.
        let rows = |clip| {
            (0..6)
                .map(|i| {
                    let rect = Rect::new(0., 40. * i as f32, 200., 30.);
                    solid(&format!("row{i}"), rect, clip)
                })
                .collect::<Vec<_>>()
        };
        let mut damage = FrameDamage::default();
        damage
            .update(&frame(rows(None)), (0., 0.), 1., 300, 300)
            .unwrap();
        let mut moving = rows(Some(Rect::new(0., 0., 200., 200.)));
        moving.insert(1, solid("edge", Rect::new(0., 200., 200., 10.), None));
        let dirty = damage
            .update(&frame(moving), (0., 0.), 1., 300, 300)
            .unwrap();
        let area: u32 = dirty.iter().map(|d| d.w * d.h).sum();
        // The edge piece and the rows the clip hides (row5 at y 200..230), not the 200x240 body.
        assert!(area < 200 * 80, "{dirty:?}");
        assert!(dirty.iter().any(|d| d.y + d.h >= 230), "{dirty:?}");
    }
    #[test]
    fn a_moving_clip_edge_damages_only_the_strip_between_the_edges() {
        let rect = |y, h| Damage { x: 10, y, w: 50, h };
        assert_eq!(
            clip_difference(rect(0, 100), rect(0, 130)),
            vec![rect(100, 30)]
        );
        assert_eq!(
            clip_difference(rect(30, 70), rect(0, 100)),
            vec![rect(0, 30)]
        );
        let moved = Damage {
            x: 12,
            ..rect(0, 100)
        };
        assert_eq!(clip_difference(rect(0, 100), moved).len(), 2);
    }
    #[test]
    fn ordered_pixel_damage_handles_ids_insertion_removal_and_overlap() {
        use crate::{
            PixelFormat, Primitive, ShmTarget,
            tree::{Item, paint},
        };
        let item = |id: &str, rect: Rect, fill| Item {
            image: None,
            id: id.into(),
            primitive: Primitive::Rounded {
                rect,
                radius: 2.,
                fill,
                border: None,
                radial: None,
            },
            clip: None,
            raster: None,
        };
        for scale in [1., 1.25, 1.5] {
            for offset in [(0., 0.), (0.3333, -0.5)] {
                let frame = |items| Frame {
                    native_resource_budget: None,
                    _assets: Vec::new(),
                    items,
                    scale,
                    key: 0,
                    layer_count: 0,
                    layers: vec![],
                    edges: Vec::new(),
                    _accounting: None,
                };
                let old = frame(vec![
                    item("root", Rect::new(0., 0., 96., 72.), [10, 20, 30, 255]),
                    item("old-row", Rect::new(4., 4., 88., 60.), [0; 4]),
                    item(
                        "old-selection",
                        Rect::new(8., 8., 80., 20.),
                        [50, 60, 70, 180],
                    ),
                    item(
                        "old-label",
                        Rect::new(14., 10., 12., 8.),
                        [180, 40, 30, 128],
                    ),
                ]);
                for case in 0..12 {
                    let mut next = frame(old.items.clone());
                    for (i, node) in next.items.iter_mut().enumerate().skip(1) {
                        node.id = format!("new-{i}");
                    }
                    match case {
                        0 => {} // All pixels identical, only action/state IDs change.
                        1 => {
                            if let Primitive::Rounded { fill, .. } = &mut next.items[3].primitive {
                                *fill = [30, 80, 190, 128];
                            }
                        }
                        2 => {
                            // An old ID survives elsewhere; it must not be consumed.
                            next.items[3].id = old.items[2].id.clone();
                            if let Primitive::Rounded { rect, .. } = &mut next.items[3].primitive {
                                rect.w = 3.;
                            }
                        }
                        3 => {
                            // Stable overlapping IDs reverse their paint order.
                            next = frame(old.items.clone());
                            next.items.swap(2, 3);
                        }
                        4 => {
                            next.items.pop();
                        } // Removed ink must still be erased.
                        5 => {
                            next.items.insert(
                                1,
                                item("inserted", Rect::new(2., 2., 50., 50.), [9, 70, 19, 90]),
                            );
                        }
                        6 => {
                            next.items.remove(0);
                        }
                        7 => {
                            next.items.remove(1);
                            next.items.push(item(
                                "appended",
                                Rect::new(20., 20., 20., 20.),
                                [90, 80, 12, 110],
                            ));
                        }
                        8 | 9 => {
                            // The body grows or shrinks at its far edge (a reveal's fill).
                            if let Primitive::Rounded { rect, .. } = &mut next.items[0].primitive {
                                rect.h = if case == 8 { 56. } else { 80. };
                            }
                        }
                        10 | 11 => {
                            // A reveal hand-over: an edge piece joins ahead of clipped items (ids kept).
                            next = frame(old.items.clone());
                            for node in &mut next.items {
                                node.clip = Some(Rect::new(0., 0., 60., 40.));
                            }
                            if case == 11 {
                                next.items.insert(
                                    1,
                                    item("edge", Rect::new(2., 40., 50., 8.), [9, 70, 19, 90]),
                                );
                            }
                        }
                        _ => unreachable!(),
                    }
                    let mut tracker = FrameDamage::default();
                    tracker.update(&old, offset, 1., 160, 120).unwrap();
                    let dirty = tracker.update(&next, offset, 1., 160, 120).unwrap();
                    if case == 0 {
                        assert!(dirty.is_empty());
                    }
                    if case == 1 {
                        assert!(
                            dirty.iter().all(|d| d.w < (40. * scale) as u32),
                            "unchanged row backgrounds widened a text-only repaint"
                        );
                    }
                    let damage = dirty.into_iter().fold(Damage::full(0, 0), Damage::union);
                    for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
                        let mut repaired = vec![0; 160 * 120 * 4];
                        let mut expected = repaired.clone();
                        paint(
                            &old,
                            offset,
                            ShmTarget {
                                bytes: &mut repaired,
                                width: 160,
                                height: 120,
                                scale,
                                format,
                            },
                            Damage::full(160, 120),
                        )
                        .unwrap();
                        paint(
                            &next,
                            offset,
                            ShmTarget {
                                bytes: &mut expected,
                                width: 160,
                                height: 120,
                                scale,
                                format,
                            },
                            Damage::full(160, 120),
                        )
                        .unwrap();
                        paint(
                            &next,
                            offset,
                            ShmTarget {
                                bytes: &mut repaired,
                                width: 160,
                                height: 120,
                                scale,
                                format,
                            },
                            damage,
                        )
                        .unwrap();
                        assert!(
                            repaired == expected,
                            "stale pixels: case{case}, scale{scale}, offset{offset:?}"
                        );
                    }
                }
            }
        }
    }
    #[test]
    fn an_insert_does_not_dirty_identical_items_that_only_changed_paint_slot() {
        let item = |id: &str, rect: Rect| crate::tree::Item {
            image: None,
            id: id.into(),
            primitive: crate::Primitive::Rounded {
                rect,
                radius: 2.,
                fill: [40, 40, 40, 255],
                border: None,
                radial: None,
            },
            clip: None,
            raster: None,
        };
        let frame = |items| Frame {
            native_resource_budget: None,
            _assets: Vec::new(),
            edges: Vec::new(),
            _accounting: None,
            items,
            scale: 1.,
            key: 0,
            layer_count: 0,
            layers: vec![],
        };
        let bar = item("bar", Rect::new(0., 90., 100., 20.));
        let tail = |width| item("tail", Rect::new(110., 90., width, 20.));
        let mut damage = FrameDamage::default();
        damage
            .update(
                &frame(vec![
                    item("a", Rect::new(0., 0., 50., 50.)),
                    bar.clone(),
                    tail(30.),
                ]),
                (0., 0.),
                1.,
                200,
                200,
            )
            .unwrap();
        let dirty = damage
            .update(
                &frame(vec![
                    item("a", Rect::new(0., 0., 50., 50.)),
                    item("b", Rect::new(60., 0., 30., 30.)),
                    bar,
                    tail(40.),
                ]),
                (0., 0.),
                1.,
                200,
                200,
            )
            .unwrap();
        // The inserted item and the changed last item, but not the shifted bar between them.
        assert!(
            dirty
                .iter()
                .all(|d| d.x >= 60 || d.y + d.h <= 50 || d.x >= 110),
            "the shifted bar stayed clean: {dirty:?}"
        );
        assert!(dirty.iter().all(|d| !(d.x < 100 && d.y >= 90)), "{dirty:?}");
    }
    #[test]
    fn a_pure_offset_move_damages_old_and_new_bounds_and_copies_no_graph() {
        let mut card = frame(vec![
            solid("body", Rect::new(10., 10., 100., 80.), None),
            solid("row", Rect::new(14., 14., 92., 20.), None),
            crate::tree::Item {
                image: None,
                id: "graph".into(),
                primitive: crate::Primitive::Graph {
                    rect: Rect::new(20., 40., 60., 40.),
                    geometry: Default::default(),
                    camera: Default::default(),
                    style: Default::default(),
                    hover: None,
                    selected: None,
                    focus: None,
                },
                clip: None,
                raster: None,
            },
        ]);
        let body = |dy: f32| Rect::new(9., 9. + dy, 102., 82.).pixels(1., 300, 300);
        let mut tracker = FrameDamage::default();
        tracker.update(&card, (0., 0.), 1., 300, 300).unwrap();
        let mut copies = 0;
        for step in 1..=8 {
            let (from, to) = ((step - 1) as f32 * 2.5, step as f32 * 2.5);
            let before = GRAPH_COPIES.get();
            let dirty = tracker.update(&card, (0., to), 1., 300, 300).unwrap();
            copies += GRAPH_COPIES.get() - before;
            // The same damage as one step from a fresh tracker: both bounds, merged.
            let mut fresh = FrameDamage::default();
            fresh.update(&card, (0., from), 1., 300, 300).unwrap();
            assert_eq!(dirty, fresh.update(&card, (0., to), 1., 300, 300).unwrap());
            assert_eq!(dirty, vec![body(from).union(body(to))]);
        }
        assert_eq!(copies, 0, "an unchanged graph was copied");
        // A style change its key leaves out still takes a fresh copy.
        if let crate::Primitive::Graph { style, .. } = &mut card.items[2].primitive {
            style.groups[0] = [1, 2, 3, 255];
        }
        let before = GRAPH_COPIES.get();
        tracker.update(&card, (0., 20.), 1., 300, 300).unwrap();
        assert_eq!(GRAPH_COPIES.get() - before, 1);
    }
    #[test]
    fn hover_is_local_and_removing_a_node_erases_its_old_bounds() {
        let primitive = crate::Primitive::Rounded {
            rect: Rect::new(20., 20., 10., 10.),
            radius: 2.,
            fill: [40, 40, 40, 255],
            border: None,
            radial: None,
        };
        let mut frame = Frame {
            native_resource_budget: None,
            _assets: Vec::new(),
            edges: Vec::new(),
            _accounting: None,
            items: vec![crate::tree::Item {
                image: None,
                id: "button".into(),
                primitive,
                clip: None,
                raster: None,
            }],
            scale: 1.5,
            key: 0,
            layer_count: 1,
            layers: vec![],
        };
        let mut damage = FrameDamage::default();
        assert_eq!(
            damage.update(&frame, (0., 0.), 1., 300, 200).unwrap(),
            vec![Damage::full(300, 200)]
        );
        assert!(
            damage
                .update(&frame, (0., 0.), 1., 300, 200)
                .unwrap()
                .is_empty()
        );
        if let crate::Primitive::Rounded { fill, .. } = &mut frame.items[0].primitive {
            *fill = [60, 60, 60, 255];
        }
        let hover = damage.update(&frame, (0., 0.), 1., 300, 200).unwrap();
        assert_eq!(hover.len(), 1);
        assert!(hover[0].w * hover[0].h < 1000);
        frame.items.clear();
        assert_eq!(
            damage.update(&frame, (0., 0.), 1., 300, 200).unwrap(),
            hover
        );
    }

    #[test]
    fn arc_progress_repairs_only_clipped_pixels_at_fractional_scale_and_honors_round_caps() {
        use crate::{
            PixelFormat, Primitive, ShmTarget,
            tree::{Item, paint},
        };
        let clip = Rect::new(40., 25., 10., 12.);
        let arc = |sweep_angle, round_caps| Item {
            image: None,
            id: "progress".into(),
            primitive: Primitive::Arc {
                rect: Rect::new(10., 10., 40., 40.),
                start_angle: 0.,
                sweep_angle,
                stroke_width: 8.,
                color: [255, 20, 10, 255],
                round_caps,
            },
            clip: Some(clip),
            raster: None,
        };
        let frame = |item| Frame {
            native_resource_budget: None,
            _assets: Vec::new(),
            items: vec![item],
            scale: 1.5,
            key: 0,
            layer_count: 0,
            layers: vec![],
            edges: Vec::new(),
            _accounting: None,
        };
        let before = frame(arc(20., true));
        let after = frame(arc(90., true));
        let (width, height) = (120, 120);
        let mut tracker = FrameDamage::default();
        tracker
            .update(&before, (0., 0.), 1., width, height)
            .unwrap();
        let dirty = tracker.update(&after, (0., 0.), 1., width, height).unwrap();
        assert!(!dirty.is_empty());
        let clip_px = clip.pixels(1.5, width, height);
        assert!(
            dirty.iter().all(|d| {
                d.x >= clip_px.x
                    && d.y >= clip_px.y
                    && d.x + d.w <= clip_px.x + clip_px.w
                    && d.y + d.h <= clip_px.y + clip_px.h
            }),
            "arc damage escaped clip: {dirty:?}"
        );

        let mut repaired = vec![0; (width * height * 4) as usize];
        paint(
            &before,
            (0., 0.),
            ShmTarget {
                bytes: &mut repaired,
                width,
                height,
                scale: 1.5,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        let mut expected = vec![0; repaired.len()];
        paint(
            &after,
            (0., 0.),
            ShmTarget {
                bytes: &mut expected,
                width,
                height,
                scale: 1.5,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        for d in dirty {
            paint(
                &after,
                (0., 0.),
                ShmTarget {
                    bytes: &mut repaired,
                    width,
                    height,
                    scale: 1.5,
                    format: PixelFormat::Rgba,
                },
                d,
            )
            .unwrap();
        }
        assert!(
            repaired == expected,
            "incremental arc repaint differs first at {:?}",
            repaired
                .iter()
                .zip(&expected)
                .position(|(a, b)| a != b)
                .map(|i| (
                    i / 4 % width as usize,
                    i / 4 / width as usize,
                    repaired[i],
                    expected[i]
                ))
        );

        let cap_frame = |round_caps| frame(arc(90., round_caps));
        let mut round = vec![0; repaired.len()];
        let mut butt = vec![0; repaired.len()];
        paint(
            &cap_frame(true),
            (0., 0.),
            ShmTarget {
                bytes: &mut round,
                width,
                height,
                scale: 1.5,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        paint(
            &cap_frame(false),
            (0., 0.),
            ShmTarget {
                bytes: &mut butt,
                width,
                height,
                scale: 1.5,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        let (sample_x, sample_y) = (69, 42);
        let sample = ((sample_y * width + sample_x) * 4) as usize;
        assert!(
            round[sample + 3] > 0,
            "round cap should extend along its tangent"
        );
        assert_eq!(
            butt[sample + 3],
            0,
            "butt cap should stop at the path endpoint"
        );
        let mut translucent = arc(90., true);
        if let Primitive::Arc { color, .. } = &mut translucent.primitive {
            color[3] = 128;
        }
        let mut layered = frame(translucent.clone());
        layered.items.push(translucent);
        let mut pixels = vec![0; repaired.len()];
        paint(
            &layered,
            (0., 0.),
            ShmTarget {
                bytes: &mut pixels,
                width,
                height,
                scale: 1.5,
                format: PixelFormat::Rgba,
            },
            Damage::full(width, height),
        )
        .unwrap();
        assert_eq!(
            pixels.as_chunks::<4>().0.iter().map(|p| p[3]).max(),
            Some(192),
            "each arc must clear temporary pixels before source-over compositing"
        );
    }
}
