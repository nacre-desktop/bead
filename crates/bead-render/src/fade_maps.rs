// SPDX-License-Identifier: MIT
//! B0480: the per-pick maps the Line to light wallpaper fade reads (`gl::WallpaperBlend::LineToLight`).

/// Maps of one output's frame (the cropped raster the fader draws; build once per output, in that
/// output's uv): `w * h` cells, row 0 at the top, every channel in 0..1. B0483: the cubic B-spline
/// the pass read per pixel, sampled here `UPSAMPLE` times finer, so it reads one bilinear tap.
#[derive(Clone, Debug, PartialEq)]
pub struct FadeMaps {
    pub w: u32,
    pub h: u32,
    /// Focus F (1 = subject), background arrival Tb and the lines' zone max(F, lz), three per cell.
    pub m1: Vec<f32>,
    /// Local role tint (rgb, linear light) and colour-role order Tc, four per cell.
    pub m2: Vec<f32>,
    /// A clear subject was found: its line art is drawn at full strength, else at 40%.
    pub clear: bool,
}

/// Build the maps for a new wallpaper: `rgba` is `w * h` RGBA8 pixels (row 0 at the top) and
/// `roles` its primary, secondary and tertiary colours (sRGB). Off the main thread, once per pick.
///
/// The contract is the preview's `buildMaps3`, ported in `fade_maps_heuristic` (B0481): the picture
/// box-downscaled to 512 wide, maps of 256 x 144 cells for 16:9, sampled `UPSAMPLE` times finer.
pub fn build(rgba: &[u8], w: u32, h: u32, roles: [[u8; 3]; 3]) -> Result<FadeMaps, String> {
    let bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || bytes != Some(rgba.len()) {
        return Err(format!(
            "fade maps: {w}x{h} needs {bytes:?} bytes, got {}",
            rgba.len()
        ));
    }
    let (small, pw, ph) = crate::fade_maps_heuristic::downscale(rgba, w, h)?;
    let (m1, m2, lz, clear) = crate::fade_maps_heuristic::build_maps(&small, pw, ph, roles)?;
    Ok(finer(&m1, &m2, &lz, (pw / 2, ph / 2), clear, UPSAMPLE))
}

/// B0483: how much finer than the heuristic's cells the maps are sampled (the smallest factor
/// within the frame-matched limits against the per-pixel bicubic).
pub(crate) const UPSAMPLE: u32 = 2;
/// The heuristic's `w * h` maps (m1 F, Ts, Do, Tb; m2 tint, Tc; lz) as the pass reads them: F, Tb
/// and max(F, lz) per cell in m1 (B0486), both `k` times finer.
pub(crate) fn finer(
    m1: &[f32],
    m2: &[f32],
    lz: &[f32],
    (w, h): (u32, u32),
    clear: bool,
    k: u32,
) -> FadeMaps {
    let ftb: Vec<f32> = m1
        .chunks(4)
        .zip(lz)
        .flat_map(|(c, z)| [c[0], c[3], c[0].max(*z)])
        .collect();
    let size = (w as usize, h as usize);
    FadeMaps {
        w: w * k,
        h: h * k,
        m1: upsample(&ftb, 3, size, k as usize),
        m2: upsample(m2, 4, size, k as usize),
        clear,
    }
}
/// The cubic B-spline through a map's `n`-channel cells (edges clamped, as the pass's bicubic
/// read them) at the centres of a `k` times finer grid, one axis at a time.
fn upsample(map: &[f32], n: usize, (w, h): (usize, usize), k: usize) -> Vec<f32> {
    // Fine texel x's centre is (x + 0.5) / k - 0.5 cells: its 4 cells and their weights.
    let taps = |x: usize, len: usize| {
        let s = (x as f32 + 0.5) / k as f32 - 0.5;
        let (i, f) = (s.floor(), s - s.floor());
        let (f2, f3) = (f * f, f * f * f);
        let w0 = (1. - 3. * f + 3. * f2 - f3) / 6.;
        let (w1, w3) = ((4. - 6. * f2 + 3. * f3) / 6., f3 / 6.);
        let weights = [w0, w1, 1. - w0 - w1 - w3, w3];
        let cell = move |t: usize| (i as isize + t as isize - 1).clamp(0, len as isize - 1);
        (0..4).map(move |t| (cell(t) as usize, weights[t]))
    };
    let (fw, fh) = (w * k, h * k);
    let mut rows = vec![0f32; fw * h * n];
    for (at, out) in rows.chunks_mut(n).enumerate() {
        let (x, y) = (at % fw, at / fw);
        for (cx, weight) in taps(x, w) {
            let cell = &map[(y * w + cx) * n..][..n];
            out.iter_mut().zip(cell).for_each(|(o, v)| *o += weight * v);
        }
    }
    let mut out = vec![0f32; fw * fh * n];
    for (y, line) in out.chunks_mut(fw * n).enumerate() {
        for (cy, weight) in taps(y, h) {
            let row = &rows[cy * fw * n..][..fw * n];
            line.iter_mut().zip(row).for_each(|(o, v)| *o += weight * v);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{UPSAMPLE, build, finer};

    #[test]
    fn maps_are_256x144_cells_finer_in_range_and_bad_input_is_an_error() {
        let roles = [[200, 80, 60], [60, 100, 220], [240, 240, 240]];
        let maps = build(&[7; 16 * 9 * 4], 16, 9, roles).unwrap();
        let (w, h) = (256 * UPSAMPLE, 144 * UPSAMPLE);
        assert_eq!((maps.w, maps.h, maps.clear), (w, h, false));
        for (map, n) in [(&maps.m1, 3), (&maps.m2, 4)] {
            assert_eq!(map.len(), (w * h) as usize * n);
            assert!(map.iter().all(|v| (-1e-6..=1. + 1e-6).contains(v)));
        }
        for (len, w, h) in [(0, 0, 0), (16, 0, 4), (16, 4, 0), (15, 2, 2), (20, 2, 2)] {
            assert!(build(&vec![0; len], w, h, roles).is_err(), "{len} {w}x{h}");
        }
        assert!(
            build(&[0; 4], u32::MAX, u32::MAX, roles).is_err(),
            "overflow"
        );
    }

    /// B0483: the finer maps are the cubic B-spline of the cells: a constant stays itself, a
    /// linear ramp stays linear inside, and the channels stay apart. B0486: m1's third channel is
    /// max(F, lz) per cell, here F (lz below it).
    #[test]
    fn finer_maps_are_the_b_spline_of_the_cells() {
        let (w, h) = (6, 4);
        let m1: Vec<f32> = (0..w * h)
            .flat_map(|c| [(c % w) as f32 / 8., 0.3, 0.6, 0.5])
            .collect();
        let m2: Vec<f32> = (0..w * h).flat_map(|_| [0.1, 0.2, 0.3, 0.9]).collect();
        let lz = vec![-1.; w * h];
        let maps = finer(&m1, &m2, &lz, (w as u32, h as u32), true, 4);
        assert_eq!(
            (maps.w, maps.h, maps.m1.len(), maps.m2.len()),
            (24, 16, 1152, 1536)
        );
        assert!(maps.m2.chunks(4).all(|c| {
            c.iter()
                .zip([0.1, 0.2, 0.3, 0.9])
                .all(|(a, b)| (a - b).abs() < 1e-6)
        }));
        for x in 6..18 {
            // Fine texel x sits at (x + 0.5) / 4 - 0.5 cells; F = cell / 8, Tb = 0.5.
            let at = &maps.m1[(5 * 24 + x) * 3..][..3];
            let want = ((x as f32 + 0.5) / 4. - 0.5) / 8.;
            assert!(
                (at[0] - want).abs() < 1e-6 && (at[1] - 0.5).abs() < 1e-6 && at[2] == at[0],
                "{x}: {at:?}"
            );
        }
    }
}
