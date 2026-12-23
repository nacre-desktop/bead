// SPDX-License-Identifier: MIT
//! Semantic surface damage plus independent repair history for reusable SHM buffers.
use super::{Buffer, SlotPool};
use bead_render::{Damage, damage::FrameDamage, tree::Frame};
use std::error::Error;
/// B0585: a frame and a buffer slot keep up to four damage rects, not their bounding box.
const RECTS: usize = 4;
/// The bounding box of rects and their summed pixels.
pub(super) fn bounds(rects: &[Damage]) -> (Damage, u64) {
    let px = rects.iter().map(|d| u64::from(d.w) * u64::from(d.h)).sum();
    let bounds = rects
        .iter()
        .copied()
        .fold(Damage::full(0, 0), Damage::union);
    (bounds, px)
}
#[derive(Default)]
pub(super) struct BufferDamage {
    history: FrameDamage,
    pub pending: Vec<Vec<Damage>>,
    pub surface: Vec<Damage>,
    last_committed_slot: Option<usize>,
    committed_update: Option<u64>,
    frame_presented: bool,
    identical_revision: Option<u64>,
}
impl BufferDamage {
    pub fn reset(&mut self, width: u32, height: u32, buffers: usize) {
        self.history = Default::default();
        self.last_committed_slot = None;
        self.committed_update = None;
        self.frame_presented = false;
        self.identical_revision = None;
        self.surface = vec![Damage::full(width, height)];
        self.pending = vec![self.surface.clone(); buffers];
    }
    pub fn update(
        &mut self,
        frame: Option<&Frame>,
        offset: (f32, f32),
        opacity: f32,
        width: u32,
        height: u32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let semantic = match frame {
            Some(frame) => self.history.update(frame, offset, opacity, width, height)?,
            None => vec![Damage::full(width, height)],
        };
        for damage in semantic {
            super::rendering::track_repair(&mut self.surface, damage, RECTS);
            for pending in &mut self.pending {
                super::rendering::track_repair(pending, damage, RECTS);
            }
        }
        Ok(())
    }
    /// Rebase a stale free slot only when copying the committed source will save
    /// more than a fifth of the frame's area in repairs. The caller repaints the rest.
    fn adoption_source(&self, target: usize, frame_pixels: u64) -> Option<usize> {
        let source = self.last_committed_slot?;
        if source == target {
            return None;
        }
        let px = |slot: usize| bounds(&self.pending[slot]).1;
        let saved = px(target).saturating_sub(px(source));
        (saved > frame_pixels / 5).then_some(source)
    }
    /// The copy completed; the target now owes the source's smaller repair.
    fn adopted(&mut self, target: usize, repairs: Vec<Damage>) {
        self.pending[target] = repairs;
    }
    /// Reuse the last committed pixels for a stale free target, then return the
    /// exact pending repair rects the caller must draw before committing.
    pub(super) fn repair(
        &mut self,
        pool: &mut SlotPool,
        buffers: &[Buffer],
        target: usize,
        width: u32,
        height: u32,
    ) -> Result<&[Damage], Box<dyn Error>> {
        let adoption = self.adoption_source(target, u64::from(width) * u64::from(height));
        if let Some(from) = adoption {
            let repairs = self.pending[from].clone();
            let (source, len) = {
                let committed = buffers[from].slot();
                let data = pool.raw_data_mut(&committed);
                (data.as_ptr(), data.len())
            };
            let target_canvas = buffers[target]
                .canvas(pool)
                .ok_or("compositor owns buffer")?;
            // SAFETY: adoption_source rejects target == from. The committed
            // source and free target are stable, non-overlapping slots in this pool.
            super::rendering::copy_outside_repairs(
                unsafe { std::slice::from_raw_parts(source, len) },
                target_canvas,
                width,
                height,
                &repairs,
                // Scale/viewport resets can leave rounded-size buffers with old
                // pixels, so never assume the target is zero-filled. These
                // surfaces already paint the full SHM frame on first use.
                false,
            );
            // The copied slot now needs only the committed source's pending repair.
            // Leave semantic surface damage untouched for the eventual commit.
            self.adopted(target, repairs);
        }
        Ok(&self.pending[target])
    }
    pub fn committed(&mut self, slot: usize, update: u64) {
        self.pending[slot].clear();
        self.surface.clear();
        self.last_committed_slot = Some(slot);
        self.committed_update = Some(update);
        self.frame_presented = false;
        self.identical_revision = None;
    }
    /// A pixel-identical generation inherits only a confirmed presentation of
    /// the latest committed frame. Otherwise wait for that frame's feedback.
    pub fn identical_generation(&mut self, revision: u64) -> Option<u64> {
        if self.frame_presented {
            Some(revision)
        } else {
            self.identical_revision = Some(revision);
            None
        }
    }
    pub fn presented(&mut self, update: u64) -> Option<u64> {
        if self.committed_update == Some(update) {
            self.frame_presented = true;
            self.identical_revision.take()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bead_render::{PixelFormat, Primitive, Rect, RenderTarget, Renderer, Scene, ShmTarget};

    /// B0585: two far-apart changes stay two rects in the surface damage and in each slot's
    /// buffer-age history, and painting each rect after the adoption copy gives the pixels of a
    /// full repaint, across 3 slots, at fractional scales and odd offsets.
    #[test]
    fn far_apart_changes_repair_two_rects_with_full_repaint_pixels() {
        let fill = |rect, fill| Primitive::Rounded {
            rect,
            radius: 2.5,
            fill,
            border: None,
            radial: None,
        };
        for scale in [1f32, 1.25, 1.5] {
            for odd in [1., 3., 7.] {
                let (w, h) = ((97. * scale).ceil() as u32, (71. * scale).ceil() as u32);
                let mut damage = BufferDamage::default();
                damage.reset(w, h, 3);
                let mut buffers = vec![vec![0; (w * h * 4) as usize]; 3];
                let mut renderer = bead_render::tree::TreeCpuRenderer::default();
                let slots = [0, 1, 2, 0, 1, 0, 1, 2, 2, 0, 2, 1];
                for (frame, slot) in slots.into_iter().enumerate() {
                    let step = frame as f32 * 0.35;
                    let (lit, blue) = ([frame as u8 * 13, 93, 25, 170], [29, 11, 217, 255]);
                    let mut scene = Scene::empty(97., 71.);
                    scene.primitives = vec![
                        fill(Rect::new(0., 0., 97., 71.), [17, 31, 71, 210]),
                        fill(Rect::new(odd + step, odd, 11., 7.), lit),
                        fill(Rect::new(73. - step, 60. - odd, 13., 7.), blue),
                    ];
                    renderer.prepare(&scene, scale).unwrap();
                    let p = renderer.prepared_frame();
                    damage.update(p.as_deref(), (0., 0.), 1., w, h).unwrap();
                    // BufferDamage::repair without the SHM pool: adopt, then paint each rect.
                    if let Some(from) = damage.adoption_source(slot, u64::from(w * h)) {
                        let (source, target) = if from < slot {
                            let (a, b) = buffers.split_at_mut(slot);
                            (&a[from], &mut b[0])
                        } else {
                            let (a, b) = buffers.split_at_mut(from);
                            (&b[0], &mut a[slot])
                        };
                        let owed = damage.pending[from].clone();
                        crate::rendering::copy_outside_repairs(source, target, w, h, &owed, false);
                        damage.adopted(slot, owed);
                    }
                    let repairs = damage.pending[slot].clone();
                    let surface = damage.surface.clone();
                    let draw = |renderer: &mut dyn Renderer, bytes: &mut [u8], rect| {
                        let target = RenderTarget::Shm(ShmTarget {
                            bytes,
                            width: w,
                            height: h,
                            scale,
                            format: PixelFormat::Bgra,
                        });
                        renderer.draw(&scene, target, rect).unwrap();
                    };
                    for &repair in &repairs {
                        draw(&mut renderer, &mut buffers[slot], repair);
                    }
                    damage.committed(slot, frame as u64);
                    let mut full = vec![0; buffers[slot].len()];
                    let mut reference = bead_render::tree::TreeCpuRenderer::default();
                    reference.prepare(&scene, scale).unwrap();
                    draw(&mut reference, &mut full, Damage::full(w, h));
                    let at = format!("scale {scale} odd {odd} frame {frame} slot {slot}");
                    assert!(buffers[slot] == full, "stale pixels at {at}");
                    if frame > 0 {
                        assert_eq!((surface.len(), repairs.len()), (2, 2), "{at}");
                        assert!(bounds(&repairs).1 < u64::from(w * h) / 10, "{at}");
                    }
                }
            }
        }
    }

    #[test]
    fn adoption_uses_only_the_last_committed_slot_and_keeps_surface_damage() {
        let mut damage = BufferDamage::default();
        damage.reset(100, 100, 3);
        let full = Damage::full(100, 100);
        assert_eq!(damage.adoption_source(1, 10_000), None);

        damage.committed(0, 7);
        let repair = Damage {
            x: 40,
            y: 30,
            w: 12,
            h: 9,
        };
        let surface = Damage {
            x: 35,
            y: 28,
            w: 24,
            h: 18,
        };
        damage.pending[0] = vec![repair];
        damage.pending[1] = vec![full];
        damage.pending[2] = vec![full];
        damage.surface = vec![surface];

        assert_eq!(
            damage.adoption_source(0, 10_000),
            None,
            "a slot cannot adopt itself"
        );
        assert_eq!(damage.adoption_source(1, 10_000), Some(0));
        assert_eq!(damage.adoption_source(2, 10_000), Some(0));
        damage.pending[1] = vec![repair];
        assert_eq!(
            damage.adoption_source(1, 10_000),
            None,
            "equal repair areas do not trigger a copy"
        );
        damage.pending[1] = vec![full];

        damage.adopted(1, vec![repair]);
        assert_eq!(damage.pending[1], [repair]);
        assert_eq!(damage.surface, [surface], "adoption is buffer-local");
        assert_eq!(
            damage.last_committed_slot,
            Some(0),
            "an uncommitted target never replaces the source"
        );
    }

    #[test]
    fn adoption_requires_more_than_a_fifth_of_frame_repair_savings() {
        let mut damage = BufferDamage::default();
        damage.reset(100, 100, 2);
        damage.committed(0, 1);
        damage.pending[1] = vec![Damage::full(100, 100)];

        damage.pending[0] = vec![Damage {
            x: 0,
            y: 0,
            w: 99,
            h: 100,
        }];
        assert_eq!(damage.adoption_source(1, 10_000), None, "tiny savings");

        damage.pending[0][0].w = 80;
        assert_eq!(
            damage.adoption_source(1, 10_000),
            None,
            "exactly 20% is not enough"
        );

        damage.pending[0][0].w = 79;
        assert_eq!(damage.adoption_source(1, 10_000), Some(0));
    }

    #[test]
    fn observed_expanded_window_repair_exceeds_adoption_threshold() {
        let mut damage = BufferDamage::default();
        damage.reset(1389, 1662, 2);
        damage.committed(0, 1);
        let source_repair = Damage {
            x: 420,
            y: 262,
            w: 948,
            h: 1379,
        };
        let target_repair = Damage {
            x: 57,
            y: 262,
            w: 1311,
            h: 1379,
        };
        damage.pending[0] = vec![source_repair];
        damage.pending[1] = vec![target_repair];

        assert_eq!(
            u64::from(target_repair.w) * u64::from(target_repair.h)
                - u64::from(source_repair.w) * u64::from(source_repair.h),
            500_577
        );
        assert_eq!(
            damage.adoption_source(1, 2_308_518),
            Some(0),
            "the measured 21.7% reduction avoids the oversized SHM repair"
        );
    }

    #[test]
    fn reset_clears_commit_source_and_failed_target_keeps_its_repair() {
        let mut damage = BufferDamage::default();
        damage.reset(100, 100, 3);
        assert_eq!(damage.last_committed_slot, None);

        damage.committed(0, 7);
        assert_eq!(damage.last_committed_slot, Some(0));
        let repair = Damage {
            x: 8,
            y: 9,
            w: 5,
            h: 6,
        };
        damage.pending[0] = vec![repair];
        let target_repair = damage.pending[1].clone();
        assert_eq!(damage.adoption_source(1, 10_000), Some(0));
        assert_eq!(
            damage.pending[1], target_repair,
            "selection does not mutate repair"
        );
        // A renderer error after a successful copy retains the copied repair
        // but cannot advance the last committed source.
        damage.adopted(1, vec![repair]);
        assert_eq!(damage.pending[1], [repair]);
        assert_eq!(damage.last_committed_slot, Some(0));
        assert_eq!(damage.adoption_source(2, 10_000), Some(0));
        damage.reset(200, 120, 3);

        assert_eq!(damage.last_committed_slot, None);
        assert_eq!(damage.pending, vec![vec![Damage::full(200, 120)]; 3]);
        assert_eq!(damage.adoption_source(1, 24_000), None);
    }

    #[test]
    fn identical_generation_waits_for_its_committed_pixels() {
        let mut damage = BufferDamage::default();
        damage.reset(100, 100, 3);
        damage.committed(0, 7);
        assert_eq!(damage.identical_generation(2), None);
        assert_eq!(
            damage.presented(6),
            None,
            "stale feedback cannot acknowledge new pixels"
        );
        assert_eq!(damage.presented(7), Some(2));
        assert_eq!(
            damage.presented(7),
            None,
            "deferred acknowledgement happens once"
        );
        assert_eq!(damage.identical_generation(3), Some(3));
        damage.committed(1, 9);
        assert_eq!(damage.identical_generation(4), None);
        assert_eq!(damage.presented(7), None);
        damage.reset(200, 100, 3);
        assert_eq!(damage.presented(9), None, "old geometry feedback is stale");
        assert_eq!(damage.identical_generation(5), None);
    }
}
