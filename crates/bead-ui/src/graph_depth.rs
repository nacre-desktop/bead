// SPDX-License-Identifier: MIT
//! The 3D view of a GraphCanvas (`depth = true`). It has its own layout, a ball with one cluster
//! per node group that needs no settling; the cloud turns around its middle and the perspective
//! projection becomes the canvas's ordinary 2D positions. Picking, labels, the keyboard walk and both
//! painters therefore work on what is on screen, without knowing about depth.
use bead_core::graph::Point;
use std::{
    f32::consts::{FRAC_PI_2, PI, TAU},
    sync::Arc,
    time::{Duration, Instant},
};

/// Radians per logical pixel of a drag.
const TURN: f32 = 0.006;
/// The opening turn, and a flight to a node.
const INTRO: Duration = Duration::from_millis(2600);
const FLIGHT: Duration = Duration::from_millis(800);
/// Resting angles: slightly off axis, so the depth shows without moving.
const REST: [f32; 2] = [0.45, -0.3];
/// Viewer distance in cloud radii.
const VIEWER: f32 = 3.;
/// Alpha of the farthest nodes.
const FAR_ALPHA: f32 = 0.3;

struct Flight {
    from: [f32; 2],
    to: [f32; 2],
    /// Camera centre and zoom at both ends; the opening turn leaves the camera alone.
    camera: Option<[([f32; 2], f32); 2]>,
    start: Instant,
    length: Duration,
}
pub(crate) struct Depth {
    /// The worker's flat layout, for the way back to 2D.
    pub flat: Arc<[Point]>,
    /// Node places around the origin, before turning.
    cloud: Vec<[f32; 3]>,
    /// Yaw and pitch.
    pub angle: [f32; 2],
    /// Per node perspective scale of the last projection; above 1 is nearer than the middle.
    pub scale: Vec<f32>,
    flight: Option<Flight>,
}

/// What the cloud needs of a node: a name that survives updates, and its group (0: none).
#[derive(Clone, Copy)]
pub(crate) struct Star<'a> {
    pub name: &'a str,
    pub group: u16,
}
/// World units per square root of the node count, as wide as the flat layout starts out.
const SPREAD: f32 = 30.;

/// A steady pseudo-random direction and length per name, so an added node moves few others.
fn noise(name: &str) -> [f32; 3] {
    let mut h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    std::array::from_fn(|_| {
        h = h.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u32 << 23) as f32 - 1.
    })
}
/// Places every node in a ball: each group is its own smaller ball, sized by its share, and
/// inside it linked nodes gather in the same direction.
fn cloud(stars: &[Star], edges: &[[u32; 2]]) -> Vec<[f32; 3]> {
    let n = stars.len();
    let seed: Vec<_> = stars.iter().map(|star| noise(star.name)).collect();
    let mut at = seed.clone();
    for _ in 0..16 {
        let mut sum = vec![([0f32; 3], 0f32); n];
        for &[a, b] in edges {
            let (a, b) = (a as usize, b as usize);
            if stars[a].group == stars[b].group {
                for (to, from) in [(a, b), (b, a)] {
                    (0..3).for_each(|k| sum[to].0[k] += at[from][k]);
                    sum[to].1 += 1.;
                }
            }
        }
        for i in (0..n).filter(|i| sum[*i].1 > 0.) {
            for k in 0..3 {
                let near = sum[i].0[k] / sum[i].1;
                at[i][k] = 0.25 * seed[i][k] + 0.75 * (0.4 * at[i][k] + 0.6 * near);
            }
        }
    }
    let mut groups = std::collections::BTreeMap::<u16, Vec<usize>>::new();
    for (i, star) in stars.iter().enumerate() {
        groups.entry(star.group).or_default().push(i);
    }
    let count = groups.len();
    for (g, mut members) in groups.into_values().enumerate() {
        let m = members.len() as f32;
        let middle: [f32; 3] =
            std::array::from_fn(|k| members.iter().map(|i| at[*i][k]).sum::<f32>() / m);
        for &i in &members {
            (0..3).for_each(|k| at[i][k] -= middle[k]);
        }
        // Even density: a node's rank by distance sets its new distance, its direction stays.
        let length = |p: [f32; 3]| p.iter().map(|v| v * v).sum::<f32>().sqrt();
        members.sort_by(|a, b| length(at[*a]).total_cmp(&length(at[*b])));
        let size = (m / n as f32).cbrt();
        // Group balls sit around the middle on a golden-angle sphere; the biggest stay central.
        let up = 1. - (2 * g + 1) as f32 / count as f32;
        let turn = g as f32 * 2.399_963;
        let out = if count > 1 { 1.1 - size } else { 0. };
        let side = (1. - up * up).sqrt() * out;
        let home = [turn.cos() * side, up * out, turn.sin() * side];
        for (rank, &i) in members.iter().enumerate() {
            let r = size * ((rank as f32 + 0.5) / m).cbrt() * if count > 1 { 0.85 } else { 1. };
            let long = length(at[i]).max(1e-6);
            at[i] = std::array::from_fn(|k| home[k] + at[i][k] / long * r);
        }
    }
    let radius = (n as f32).sqrt() * SPREAD;
    at.iter_mut().flatten().for_each(|v| *v *= radius);
    at
}

impl Depth {
    pub fn new(flat: Arc<[Point]>, stars: &[Star], edges: &[[u32; 2]], still: bool) -> Self {
        Self {
            cloud: cloud(stars, edges),
            flat,
            angle: REST,
            scale: Vec::new(),
            flight: (!still).then(|| Flight {
                from: [REST[0] - 1.3, REST[1] + 0.15],
                to: REST,
                camera: None,
                start: Instant::now(),
                length: INTRO,
            }),
        }
    }
    /// New topology: `flat` is per new node; the view keeps its angles.
    pub fn replace(&mut self, flat: Arc<[Point]>, stars: &[Star], edges: &[[u32; 2]]) {
        self.cloud = cloud(stars, edges);
        self.flat = flat;
    }
    fn radius(&self) -> f32 {
        (self.cloud.len() as f32).sqrt().max(1.) * SPREAD
    }
    /// Positions as seen at the current angles.
    pub fn project(&mut self) -> Arc<[Point]> {
        let ([sy, cy], [sp, cp]) = (
            [self.angle[0].sin(), self.angle[0].cos()],
            [self.angle[1].sin(), self.angle[1].cos()],
        );
        let viewer = VIEWER * self.radius();
        let mut scale = Vec::with_capacity(self.cloud.len());
        let positions = (self.cloud.iter())
            .map(|&[x, y, z]| {
                let (x, z) = (x * cy + z * sy, z * cy - x * sy);
                let (y, z) = (y * cp - z * sp, y * sp + z * cp);
                let s = viewer / (viewer - z).max(viewer * 0.3);
                scale.push(s);
                [x * s, y * s]
            })
            .collect();
        self.scale = scale;
        positions
    }
    /// How strongly node `i` shows: nearer nodes are opaque.
    pub fn alpha(&self, i: usize) -> f32 {
        let (far, near) = (VIEWER / (VIEWER + 1.), VIEWER / (VIEWER - 0.5));
        let t = ((self.scale[i] - far) / (near - far)).clamp(0., 1.);
        FAR_ALPHA + (1. - FAR_ALPHA) * t
    }
    pub fn drag(&mut self, from: [f32; 2], dx: f32, dy: f32) {
        self.flight = None;
        self.angle = [
            from[0] + dx * TURN,
            (from[1] - dy * TURN).clamp(-FRAC_PI_2, FRAC_PI_2),
        ];
    }
    /// Turn node `i` to the front and bring the camera from `camera` to it at `zoom`.
    pub fn fly(&mut self, i: usize, camera: ([f32; 2], f32), zoom: f32, still: bool) {
        let [x, y, z] = self.cloud[i];
        let turn = (-x).atan2(z) - self.angle[0];
        // The short way round.
        let yaw = self.angle[0] + (turn + PI).rem_euclid(TAU) - PI;
        self.flight = Some(Flight {
            from: self.angle,
            to: [yaw, y.atan2(x.hypot(z))],
            camera: Some([camera, ([0.; 2], zoom)]),
            start: Instant::now(),
            length: if still { Duration::ZERO } else { FLIGHT },
        });
    }
    pub fn stop(&mut self) {
        self.flight = None;
    }
    pub fn moving(&self) -> bool {
        self.flight.is_some()
    }
    /// Advance the turn. Returns the camera centre and zoom when the flight moves them.
    pub fn tick(&mut self, now: Instant) -> Option<([f32; 2], f32)> {
        let f = self.flight.as_ref()?;
        let t = now.saturating_duration_since(f.start).as_secs_f32() / f.length.as_secs_f32();
        let t = if t.is_finite() { t.min(1.) } else { 1. };
        let e = 1. - (1. - t).powi(3);
        let mix = |a: f32, b: f32| a + (b - a) * e;
        self.angle = [mix(f.from[0], f.to[0]), mix(f.from[1], f.to[1])];
        let camera = f.camera.map(|[(a, from), (b, to)]| {
            // Zoom multiplies, so its logarithm moves evenly.
            let zoom = from * (to / from).powf(e);
            ([mix(a[0], b[0]), mix(a[1], b[1])], zoom)
        });
        if t >= 1. {
            self.flight = None;
        }
        camera
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
    /// Two groups of 40 nodes, each linked to its own hub, and one link between them.
    fn depth(still: bool) -> Depth {
        let names: Vec<String> = (0..80).map(|i| NAMES[i % 8].repeat(i / 8 + 1)).collect();
        let stars: Vec<_> = (names.iter().enumerate())
            .map(|(i, name)| Star {
                name,
                group: i as u16 / 40 + 1,
            })
            .collect();
        let mut edges: Vec<_> = (0..80u32).map(|i| [i / 40 * 40, i]).collect();
        edges.push([3, 60]);
        Depth::new(Arc::from([[0.; 2]; 80]), &stars, &edges, still)
    }
    #[test]
    fn groups_form_their_own_balls_inside_the_cloud() {
        let d = depth(true);
        let middle = |r: std::ops::Range<usize>| -> [f32; 3] {
            std::array::from_fn(|k| d.cloud[r.clone()].iter().map(|p| p[k]).sum::<f32>() / 40.)
        };
        let far = |a: [f32; 3], b: [f32; 3]| {
            a.iter()
                .zip(b)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f32>()
                .sqrt()
        };
        let (a, b) = (middle(0..40), middle(40..80));
        assert!(far(a, b) > 0.5 * d.radius(), "the groups are apart");
        for (i, p) in d.cloud.iter().enumerate() {
            assert!(far(*p, [0.; 3]) < 1.6 * d.radius(), "node {i}");
            let own = if i < 40 { a } else { b };
            assert!(
                far(*p, own) < 0.75 * d.radius(),
                "node {i} is with its group"
            );
        }
        let again = depth(true);
        assert_eq!(d.cloud, again.cloud, "the same graph looks the same");
    }
    #[test]
    fn nearer_nodes_are_larger_and_more_opaque() {
        let mut d = depth(true);
        d.angle = [0., 0.];
        let positions = d.project();
        assert!(positions.iter().flatten().all(|v| v.is_finite()));
        let z = |i: &usize| d.cloud[*i][2];
        let front = (0..80).max_by(|a, b| z(a).total_cmp(&z(b))).unwrap();
        let back = (0..80).min_by(|a, b| z(a).total_cmp(&z(b))).unwrap();
        assert!(d.scale[front] > 1. && d.scale[back] < 1.);
        assert!(d.alpha(front) > d.alpha(back) && d.alpha(back) >= FAR_ALPHA);
    }
    #[test]
    fn a_flight_ends_with_the_node_in_front_and_centred() {
        let mut d = depth(true);
        for i in [0, 17, 63, 79] {
            d.fly(i, ([500., 500.], 0.5), 2., false);
            let start = d.flight.as_ref().unwrap().start;
            let half = d.tick(start + FLIGHT / 2).unwrap();
            assert!(half.1 > 0.5 && half.1 < 2. && d.moving());
            let (center, zoom) = d.tick(start + FLIGHT).unwrap();
            assert!(!d.moving() && (zoom - 2.).abs() < 1e-3);
            let p = d.project()[i];
            assert!((p[0] - center[0]).hypot(p[1] - center[1]) < 0.1, "node {i}");
            assert!(d.scale[i] >= 1., "node {i} faces the viewer");
            assert!(d.angle[0].abs() < 3. * PI, "yaw takes the short way");
        }
    }
    #[test]
    fn empty_and_single_node_clouds_project() {
        let none = Depth::new(Arc::from([]), &[], &[], true).project();
        assert!(none.is_empty());
        let star = Star { name: "", group: 0 };
        let one = Depth::new(Arc::from([[4., 5.]]), &[star], &[], true).project();
        assert!(one[0].iter().all(|v| v.is_finite()));
    }
    #[test]
    fn a_drag_turns_with_the_pointer_and_stops_at_the_poles() {
        let mut d = depth(false);
        assert!(d.moving(), "the opening turn");
        d.drag([0., 0.], 100., 0.);
        assert!(!d.moving() && d.angle[0] > 0. && d.angle[1] == 0.);
        d.drag([0., 0.], 0., -10_000.);
        assert_eq!(d.angle[1], FRAC_PI_2);
    }
}
