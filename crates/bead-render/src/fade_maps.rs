// SPDX-License-Identifier: MIT
//! B0480: the per-pick maps the Line to light wallpaper fade reads (`gl::WallpaperBlend::LineToLight`).

/// Maps of one wallpaper, in image space (one pair serves every output). Each holds `w * h`
/// RGBA cells, row 0 at the image top, every channel in 0..1.
#[derive(Clone, Debug, PartialEq)]
pub struct FadeMaps {
    pub w: u32,
    pub h: u32,
    /// Focus F (1 = subject), subject order Ts (core 0, silhouette 1), distance from the subject
    /// Do, background arrival Tb.
    pub m1: Vec<f32>,
    /// Local role tint (rgb, linear light), colour-role order Tc.
    pub m2: Vec<f32>,
    /// A clear subject was found: its line art is drawn at full strength, else at 40%.
    pub clear: bool,
}

/// Build the maps for a new wallpaper: `rgba` is `w * h` RGBA8 pixels (row 0 at the top) and
/// `roles` its primary, secondary and tertiary colours (sRGB). Off the main thread, once per pick.
///
/// The contract is the colour transition preview's `buildMaps3`: the picture box-downscaled to
/// 512x288, cues per cell (sharpness, colour contrast, saturation, role match, distance from the
/// frame's colours, a mild centre bias) giving a soft focus mask with a clear-subject test, and
/// 256x144 maps out. Phase 2 ports that heuristic. Phase 1 (B0480) validates the input and returns
/// constant maps with no subject, under which Line to light is a soft cross-fade with no lines.
pub fn build(rgba: &[u8], w: u32, h: u32, _roles: [[u8; 3]; 3]) -> Result<FadeMaps, String> {
    let bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || bytes != Some(rgba.len()) {
        return Err(format!(
            "fade maps: {w}x{h} needs {bytes:?} bytes, got {}",
            rgba.len()
        ));
    }
    let (w, h) = (256, 144);
    let cells = (w * h) as usize;
    Ok(FadeMaps {
        w,
        h,
        m1: [0., 0.5, 0.5, 0.5].repeat(cells),
        m2: [0.18, 0.18, 0.18, 0.5].repeat(cells),
        clear: false,
    })
}

#[cfg(test)]
mod tests {
    use super::build;

    #[test]
    fn maps_are_256x144_in_range_and_bad_input_is_an_error() {
        let roles = [[200, 80, 60], [60, 100, 220], [240, 240, 240]];
        let maps = build(&[7; 4 * 6 * 4], 4, 6, roles).unwrap();
        assert_eq!((maps.w, maps.h, maps.clear), (256, 144, false));
        for map in [&maps.m1, &maps.m2] {
            assert_eq!(map.len(), 256 * 144 * 4);
            assert!(map.iter().all(|v| (0. ..=1.).contains(v)));
        }
        for (len, w, h) in [(0, 0, 0), (16, 0, 4), (16, 4, 0), (15, 2, 2), (20, 2, 2)] {
            assert!(build(&vec![0; len], w, h, roles).is_err(), "{len} {w}x{h}");
        }
        assert!(
            build(&[0; 4], u32::MAX, u32::MAX, roles).is_err(),
            "overflow"
        );
    }
}
