// SPDX-License-Identifier: MIT
//! Palette-templated SVG images (B0056). A file named `*.themed.svg` carries `@role@` tokens (a palette
//! role) or `@role+@` (the role lifted to readable contrast on the surface); the live palette fills them
//! when a scene is materialized, so an icon follows the wallpaper palette like any palette fill.
//! `@a|b|t@` mixes two colours, and `@fold|a|b|t|light|shade@` paints one face of a folded sheet (see `fold`).
use bead_render::Palette;
use std::path::{Path, PathBuf};

// SVG colour stops may mix two palette roles or literal RGB colours. Artwork
// declares the colours and amount; the framework has no product palette constants.
fn token_color(token: &str, palette: &Palette) -> Result<[u8; 4], String> {
    let color = |name: &str| -> Result<[u8; 4], String> {
        if let Some(hex) = name.strip_prefix('#').filter(|hex| hex.len() == 6) {
            let rgb = u32::from_str_radix(hex, 16).map_err(|_| "invalid SVG RGB colour")?;
            Ok([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8, 255])
        } else {
            palette.get(name).map_err(|e| e.to_string())
        }
    };
    let parts: Vec<_> = token.split('|').collect();
    match parts.as_slice() {
        [name] => color(name),
        [base, over, amount] => {
            let amount = amount
                .parse::<f64>()
                .ok()
                .filter(|v| (0. ..=1.).contains(v))
                .ok_or("SVG mix needs an amount in 0..1")?;
            let (a, b) = (color(base)?, color(over)?);
            Ok(std::array::from_fn(|i| {
                (f64::from(a[i]) * (1. - amount) + f64::from(b[i]) * amount).round() as u8
            }))
        }
        ["fold", a, b, t, light, shade] | ["fold", a, b, t, light, shade, "open"] => {
            let number = |text: &str, range: std::ops::RangeInclusive<f64>| {
                text.parse::<f64>()
                    .ok()
                    .filter(|v| range.contains(v))
                    .ok_or("SVG fold needs t in 0..1 and light in -1..1")
            };
            Ok(fold(
                mix(color(a)?, color(b)?, number(t, 0. ..=1.)?),
                number(light, -1. ..=1.)?,
                mix(color(shade)?, [12, 10, 16, 255], 0.72),
                luminance(palette.get("surface").map_err(|e| e.to_string())?) > 0.5,
                parts.len() == 7,
            ))
        }
        _ => Err("SVG mix needs base|overlay|amount".into()),
    }
}

fn mix(a: [u8; 4], b: [u8; 4], t: f64) -> [u8; 4] {
    std::array::from_fn(|i| {
        (f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * t).round() as u8
    })
}
/// Darker in its own hue, never grey.
fn deepen(color: [u8; 4], amount: f64) -> [u8; 4] {
    std::array::from_fn(|i| {
        if i == 3 {
            return color[3];
        }
        (255. * (f64::from(color[i]) / 255.).powf(1. + 2.1 * amount)).round() as u8
    })
}
/// One face of a folded sheet. `light` above 0 turns it toward white (half as far on a light surface), below 0
/// deepens it and pulls it toward `shade`. A luminance ceiling then keeps lit and shaded faces apart on any
/// palette; `open` leaves it off, for a highlight.
fn fold(face: [u8; 4], light: f64, shade: [u8; 4], on_light: bool, open: bool) -> [u8; 4] {
    let color = if light < 0. {
        mix(deepen(face, -light), shade, -light * 0.62)
    } else {
        mix(face, [255; 4], if on_light { light / 2. } else { light })
    };
    let ceiling = match (light < 0., on_light) {
        (true, true) => 0.11,
        (true, false) => 0.21,
        (false, true) => 0.38,
        (false, false) => 1.,
    };
    if open || luminance(color) <= ceiling {
        return color;
    }
    let deep = deepen(color, 1.);
    let (mut low, mut high) = (0., 1.);
    for _ in 0..12 {
        let middle = (low + high) / 2.;
        if luminance(mix(color, deep, middle)) <= ceiling {
            high = middle;
        } else {
            low = middle;
        }
    }
    mix(color, deep, high)
}

fn luminance([r, g, b, _]: [u8; 4]) -> f64 {
    let lin = |v: u8| {
        let v = f64::from(v) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    lin(r) * 0.2126 + lin(g) * 0.7152 + lin(b) * 0.0722
}
pub(crate) fn contrast(a: [u8; 4], b: [u8; 4]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}
/// Blend toward readable ink in 20 steps until the colour reaches `minimum` contrast on `bg`.
fn lift(value: [u8; 4], bg: [u8; 4], fg: [u8; 4], minimum: f64) -> [u8; 4] {
    if contrast(value, bg) >= minimum {
        return value;
    }
    let target = if contrast(fg, bg) >= minimum {
        fg
    } else if contrast([255; 4], bg) >= contrast([0, 0, 0, 255], bg) {
        [255; 4]
    } else {
        [0, 0, 0, 255]
    };
    for step in 1..=20 {
        let mix = |i: usize| {
            (f64::from(value[i])
                + (f64::from(target[i]) - f64::from(value[i])) * f64::from(step) / 20.)
                .round() as u8
        };
        let mixed = [mix(0), mix(1), mix(2), 255];
        if contrast(mixed, bg) >= minimum {
            return mixed;
        }
    }
    target
}
/// The last result per template (B0563): a palette equal to the one it was built for re-themes nothing.
pub(crate) type Memo =
    std::collections::BTreeMap<PathBuf, (Palette, PathBuf, std::sync::Arc<[u8]>)>;
#[cfg(test)]
thread_local!(static FILLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
/// `themed_asset`, remembering the last result per template; same names and bytes.
pub(crate) fn themed_asset_memo(
    path: &Path,
    palette: &Palette,
    assets: &mut std::collections::BTreeMap<PathBuf, std::sync::Arc<[u8]>>,
    memo: &mut Memo,
) -> Result<PathBuf, String> {
    if let Some((was, name, bytes)) = memo.get(path)
        && (std::sync::Arc::ptr_eq(&was.0, &palette.0) || was.0 == palette.0)
    {
        assets.entry(name.clone()).or_insert_with(|| bytes.clone());
        return Ok(name.clone());
    }
    let name = themed_asset(path, palette, assets)?;
    memo.insert(
        path.to_owned(),
        (palette.clone(), name.clone(), assets[&name].clone()),
    );
    Ok(name)
}
/// Fill a themed SVG template from the live palette and register it as an in-memory asset.
pub(crate) fn themed_asset(
    path: &Path,
    palette: &Palette,
    assets: &mut std::collections::BTreeMap<PathBuf, std::sync::Arc<[u8]>>,
) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    #[cfg(test)]
    FILLS.set(FILLS.get() + 1);
    let bg = palette.get("surface").map_err(|e| e.to_string())?;
    let fg = palette.get("onSurface").unwrap_or(bg);
    let bytes = assets
        .get(path)
        .ok_or_else(|| format!("themed image {} is not in the snapshot", path.display()))?;
    let text = std::str::from_utf8(bytes)
        .map_err(|e| format!("themed image {}: {e}", path.display()))?
        .to_owned();
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find('@') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let end = tail.find('@').ok_or("themed image: unterminated @token@")?;
        let (name, lifted) = tail[..end]
            .strip_suffix('+')
            .map_or((&tail[..end], false), |n| (n, true));
        let color = token_color(name, palette)?;
        let color = if lifted {
            lift(color, bg, fg, 3.4)
        } else {
            color
        };
        out.push_str(&format!(
            "#{:02x}{:02x}{:02x}",
            color[0], color[1], color[2]
        ));
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    out.hash(&mut hash);
    let name = PathBuf::from(format!("@themed-{:x}.svg", hash.finish()));
    assets
        .entry(name.clone())
        .or_insert_with(|| std::sync::Arc::from(out.into_bytes()));
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn palette(roles: &[(&str, [u8; 4])]) -> Palette {
        Palette(std::sync::Arc::new(
            roles.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        ))
    }
    fn fill(svg: &str, palette: &Palette) -> String {
        let path = PathBuf::from("a.themed.svg");
        let mut assets = std::collections::BTreeMap::from([(
            path.clone(),
            std::sync::Arc::from(svg.as_bytes()),
        )]);
        let name = themed_asset(&path, palette, &mut assets).unwrap();
        String::from_utf8(assets[&name].to_vec()).unwrap()
    }
    #[test]
    fn tokens_take_palette_colours_and_lift_only_when_marked() {
        let dark = palette(&[
            ("surface", [9, 19, 18, 255]),
            ("onSurface", [224, 239, 236, 255]),
            ("primary", [20, 60, 55, 255]),
        ]);
        assert_eq!(fill("<a fill='@primary@'/>", &dark), "<a fill='#143c37'/>");
        let lifted = fill("<a fill='@primary+@'/>", &dark);
        assert_ne!(lifted, "<a fill='#143c37'/>");
        // The lift reaches the contrast it promises.
        let hex = u32::from_str_radix(&lifted[10..16], 16).unwrap();
        let color = [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255];
        assert!(contrast(color, [9, 19, 18, 255]) >= 3.4);
        assert_eq!(fill("<a fill='@primary+@'/>", &dark), lifted);
    }
    #[test]
    fn a_memoised_palette_re_themes_nothing_and_a_change_re_themes_once() {
        let svg = "<a fill='@primary@'/>";
        let path = PathBuf::from("a.themed.svg");
        let base = std::collections::BTreeMap::from([(
            path.clone(),
            std::sync::Arc::from(svg.as_bytes()),
        )]);
        let a = palette(&[("surface", [0, 0, 0, 255]), ("primary", [20, 60, 55, 255])]);
        let b = palette(&[("surface", [0, 0, 0, 255]), ("primary", [200, 60, 55, 255])]);
        let (mut memo, mut assets) = (Memo::new(), base.clone());
        FILLS.set(0);
        let first = themed_asset_memo(&path, &a, &mut assets, &mut memo).unwrap();
        // A fresh scene's assets and an equal but separately built palette hit the memo.
        let mut fresh = base.clone();
        let equal = palette(&[("surface", [0, 0, 0, 255]), ("primary", [20, 60, 55, 255])]);
        assert_eq!(
            themed_asset_memo(&path, &equal, &mut fresh, &mut memo).unwrap(),
            first
        );
        assert_eq!(FILLS.get(), 1);
        assert_eq!(fresh[&first], assets[&first]);
        let second = themed_asset_memo(&path, &b, &mut fresh, &mut memo).unwrap();
        assert_eq!(FILLS.get(), 2);
        assert_eq!(&*fresh[&second], fill(svg, &b).as_bytes());
        assert_eq!(&*fresh[&first], fill(svg, &a).as_bytes());
        // One entry per template, however many palettes pass through.
        assert_eq!(memo.len(), 1);
    }
    #[test]
    fn an_unknown_role_or_open_token_is_an_error() {
        let p = palette(&[("surface", [0, 0, 0, 255])]);
        let path = PathBuf::from("a.themed.svg");
        for svg in ["@nope@", "@primary"] {
            let mut assets = std::collections::BTreeMap::from([(
                path.clone(),
                std::sync::Arc::from(svg.as_bytes()),
            )]);
            assert!(themed_asset(&path, &p, &mut assets).is_err());
        }
    }

    #[test]
    fn svg_mix_tokens_follow_palette_and_validate_amounts() {
        let p = palette(&[("surface", [0, 0, 0, 255]), ("primary", [0, 100, 200, 255])]);
        assert_eq!(
            fill("<a fill='@primary|#ffffff|0.4@'/>", &p),
            "<a fill='#66a2de'/>"
        );
        assert!(token_color("primary|#ffffff|NaN", &p).is_err());
        assert!(token_color("primary|#ffffff|1.1", &p).is_err());
    }

    #[test]
    fn fold_faces_stay_apart_on_dark_light_pale_and_grey_palettes() {
        for surface in [[20, 18, 21, 255], [248, 245, 246, 255]] {
            for hue in [
                [236, 102, 49, 255],
                [172, 228, 190, 255],
                [255, 187, 242, 255],
                [134, 136, 137, 255],
                [0, 100, 195, 255],
            ] {
                let p = palette(&[("surface", surface), ("primary", hue)]);
                let face = |light: &str| {
                    luminance(
                        token_color(&format!("fold|primary|primary|0.5|{light}|primary"), &p)
                            .unwrap(),
                    )
                };
                let (lit, shaded) = (face("0.42"), face("-0.22"));
                assert!(
                    (lit + 0.05) / (shaded + 0.05) > 1.5,
                    "{surface:?} {hue:?}: {lit} {shaded}"
                );
            }
        }
    }
    #[test]
    fn fold_lights_shades_and_validates() {
        let p = palette(&[
            ("surface", [20, 18, 21, 255]),
            ("primary", [255, 158, 123, 255]),
            ("vivid", [236, 102, 49, 255]),
        ]);
        let paint = |token: &str| token_color(token, &p);
        assert_eq!(
            paint("fold|primary|vivid|0|0|vivid").unwrap(),
            [255, 158, 123, 255]
        );
        assert_eq!(
            paint("fold|primary|vivid|0.5|0.42|vivid").unwrap(),
            [250, 183, 157, 255]
        );
        assert_eq!(
            paint("fold|primary|vivid|0.5|-0.22|vivid").unwrap(),
            [216, 83, 46, 255]
        );
        // `open` keeps a highlight on a light surface from being held down.
        let light = palette(&[("surface", [255; 4]), ("primary", [190, 200, 210, 255])]);
        let held = token_color("fold|primary|primary|0|0.8|primary", &light).unwrap();
        let open = token_color("fold|primary|primary|0|0.8|primary|open", &light).unwrap();
        assert!(luminance(held) < 0.385 && luminance(open) > 0.6);
        for bad in [
            "fold|primary|vivid|2|0|vivid",
            "fold|primary|vivid|0|-2|vivid",
            "fold|primary|vivid|0|0|nope",
            "fold|primary|vivid|0|0|vivid|shut",
        ] {
            assert!(paint(bad).is_err(), "{bad}");
        }
    }
}
