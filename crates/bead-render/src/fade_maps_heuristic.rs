// SPDX-License-Identifier: MIT
//! The Line to light map builder: a port of the preview's `buildMaps3` (B0481). Pure CPU, deterministic.
//! JS names are kept so a reference change re-ports as a diff. Like JS, plain numbers are f64 and every
//! Float32Array store is an `as f32` (`Vec<f32>` here), so the two sides round in the same places.

const TAU: f64 = 0.11;

fn clamp(x: f64, a: f64, b: f64) -> f64 {
    b.min(a.max(x))
}

fn lin(c: f64) -> f64 {
    let c = c / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn oklab(r: f64, g: f64, b: f64) -> [f64; 3] {
    let (r, g, b) = (lin(r), lin(g), lin(b));
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// Lightness at half weight: the distance used for colour matching.
fn d2(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0.5 * (a[0] - b[0])).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

fn dt(seed: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut d: Vec<f32> = seed
        .iter()
        .map(|&s| if s != 0 { 0.0 } else { 1e9 })
        .collect();
    let nb: [(isize, isize, f64); 4] =
        [(-1, 0, 1.0), (0, -1, 1.0), (-1, -1, 1.414), (1, -1, 1.414)];
    for fw in [1isize, -1] {
        let (ys, xs): (Vec<usize>, Vec<usize>) = if fw == 1 {
            ((0..h).collect(), (0..w).collect())
        } else {
            ((0..h).rev().collect(), (0..w).rev().collect())
        };
        for &y in &ys {
            for &x in &xs {
                let c = y * w + x;
                for &(ox, oy, wt) in &nb {
                    let (nx, ny) = (x as isize + fw * ox, y as isize + fw * oy);
                    if nx < 0 || ny < 0 || nx >= w as isize || ny >= h as isize {
                        continue;
                    }
                    d[c] = (d[c] as f64).min(d[ny as usize * w + nx as usize] as f64 + wt) as f32;
                }
            }
        }
    }
    d
}

fn box3(a: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r < 1 {
        return a.to_vec();
    }
    let (ri, k) = (r as isize, 1.0 / (2 * r + 1) as f64);
    let mut s = a.to_vec();
    for _ in 0..3 {
        let (mut t, mut u) = (vec![0f32; a.len()], vec![0f32; a.len()]);
        for y in 0..h {
            let o = y * w;
            let mut acc = 0f64;
            for i in -ri..=ri {
                acc += s[o + i.clamp(0, w as isize - 1) as usize] as f64;
            }
            for x in 0..w {
                t[o + x] = (acc * k) as f32;
                acc += s[o + (w - 1).min(x + r + 1)] as f64 - s[o + x.saturating_sub(r)] as f64;
            }
        }
        for x in 0..w {
            let mut acc = 0f64;
            for i in -ri..=ri {
                acc += t[i.clamp(0, h as isize - 1) as usize * w + x] as f64;
            }
            for y in 0..h {
                u[y * w + x] = (acc * k) as f32;
                acc += t[(h - 1).min(y + r + 1) * w + x] as f64
                    - t[y.saturating_sub(r) * w + x] as f64;
            }
        }
        s = u;
    }
    s
}

/// 4-connected components, labels 1.. in order of first cell; returns (label per cell, size per label).
fn blobs(mask: &[u8], w: usize) -> (Vec<u32>, Vec<usize>) {
    let n = mask.len();
    let (mut lab, mut sizes, mut stack) = (vec![0u32; n], vec![0usize], Vec::new());
    for c0 in 0..n {
        if mask[c0] == 0 || lab[c0] != 0 {
            continue;
        }
        let (id, mut sz) = (sizes.len() as u32, 0);
        lab[c0] = id;
        stack.push(c0);
        while let Some(c) = stack.pop() {
            sz += 1;
            let x = c % w;
            let mut push = |q: usize| {
                if mask[q] != 0 && lab[q] == 0 {
                    lab[q] = id;
                    stack.push(q);
                }
            };
            if x > 0 {
                push(c - 1);
            }
            if x < w - 1 {
                push(c + 1);
            }
            if c >= w {
                push(c - w);
            }
            if c + w < n {
                push(c + w);
            }
        }
        sizes.push(sz);
    }
    (lab, sizes)
}

/// The element at `min(len-1, floor(p*len))` of the sorted values (0 for no values, where JS gives NaN).
fn pct(a: &[f32], p: f64) -> f32 {
    if a.is_empty() {
        return 0.0;
    }
    let mut s = a.to_vec();
    let i = (s.len() - 1).min((p * s.len() as f64) as usize);
    *s.select_nth_unstable_by(i, f32::total_cmp).1
}

fn norm(a: &mut [f32], p: f64) {
    let m = (pct(a, p) as f64).max(1e-6);
    for v in a.iter_mut() {
        *v = (*v as f64 / m).min(1.0) as f32;
    }
}

/// Pull values toward their rank among the selected cells (lower bound, equal values share a rank).
fn equalise(a: &mut [f32], sel: &[u8], mix: f64) {
    let mut s: Vec<f32> = a
        .iter()
        .zip(sel)
        .filter(|(_, s)| **s != 0)
        .map(|(v, _)| *v)
        .collect();
    if s.len() < 2 {
        return;
    }
    s.sort_by(f32::total_cmp);
    for (v, _) in a.iter_mut().zip(sel).filter(|(_, s)| **s != 0) {
        let lo = s.partition_point(|x| *x < *v);
        *v = (mix * lo as f64 / (s.len() - 1) as f64 + (1.0 - mix) * *v as f64) as f32;
    }
}

fn f32s(a: &[u8]) -> Vec<f32> {
    a.iter().map(|&v| v as f32).collect()
}

/// Maps for a `pw` x `ph` RGBA image (even sizes): `(m1, m2, clear)`, `(pw/2)*(ph/2)*4` f32 each, row 0 on top.
/// m1 = F, Ts, Do, Tb; m2 = linear tint r, g, b, Tc; `clear` is false when no subject was found.
pub(crate) fn build_maps(
    px: &[u8],
    pw: u32,
    ph: u32,
    roles: [[u8; 3]; 3],
) -> Result<(Vec<f32>, Vec<f32>, bool), String> {
    let (pw, ph) = (pw as usize, ph as usize);
    if pw == 0 || ph == 0 || pw % 2 != 0 || ph % 2 != 0 || px.len() != pw * ph * 4 {
        return Err(format!(
            "build_maps: bad size {pw}x{ph} for {} bytes",
            px.len()
        ));
    }
    let (w, h) = (pw >> 1, ph >> 1);
    let n = w * h;
    let lum: Vec<f32> = (0..pw * ph)
        .map(|i| {
            ((0.2126 * px[i * 4] as f64
                + 0.7152 * px[i * 4 + 1] as f64
                + 0.0722 * px[i * 4 + 2] as f64)
                / 255.0) as f32
        })
        .collect();
    let (mut l0, mut l1, mut l2, mut e, mut ch) = (
        vec![0f32; n],
        vec![0f32; n],
        vec![0f32; n],
        vec![0f32; n],
        vec![0f32; n],
    );
    let mut mean = [0f64; 3];
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b, mut en) = (0f64, 0f64, 0f64, 0f64);
            for j in 0..2 {
                for i in 0..2 {
                    let (fx, fy) = (x * 2 + i, y * 2 + j);
                    let o = (fy * pw + fx) * 4;
                    r += px[o] as f64;
                    g += px[o + 1] as f64;
                    b += px[o + 2] as f64;
                    en += (lum[fy * pw + (pw - 1).min(fx + 1)] as f64
                        - lum[fy * pw + fx.saturating_sub(1)] as f64)
                        .abs()
                        + (lum[(ph - 1).min(fy + 1) * pw + fx] as f64
                            - lum[fy.saturating_sub(1) * pw + fx] as f64)
                            .abs();
                }
            }
            let (l, c) = (oklab(r / 4.0, g / 4.0, b / 4.0), y * w + x);
            (l0[c], l1[c], l2[c], e[c], ch[c]) = (
                l[0] as f32,
                l[1] as f32,
                l[2] as f32,
                (en / 4.0) as f32,
                l[1].hypot(l[2]) as f32,
            );
            for q in 0..3 {
                mean[q] += l[q] / n as f64;
            }
        }
    }
    let cell = |c: usize| [l0[c] as f64, l1[c] as f64, l2[c] as f64];
    let rl: Vec<[f64; 3]> = roles
        .iter()
        .map(|c| oklab(c[0] as f64, c[1] as f64, c[2] as f64))
        .collect();
    let rlin: Vec<[f64; 3]> = roles
        .iter()
        .map(|c| [lin(c[0] as f64), lin(c[1] as f64), lin(c[2] as f64)])
        .collect();
    let rc: Vec<f64> = rl.iter().map(|l| l[1].hypot(l[2])).collect();

    // ----- colour roles: soft membership, tint, order -----
    let mut wk: Vec<Vec<f32>> = vec![vec![0f32; n]; 4];
    let mut tint: Vec<Vec<f32>> = vec![vec![0f32; n]; 3];
    let (mut dk, mut cls, mut rmatch) = (vec![0f32; n], vec![0u8; n], vec![0f32; n]);
    for c in 0..n {
        let (mut best, mut bd, mut m, mut ts, mut tw) = (0usize, 9f64, [0f64; 3], 0f64, [0f64; 3]);
        for k in 0..3 {
            let d = d2(cell(c), rl[k]).sqrt();
            if d < bd {
                bd = d;
                best = k;
            }
            m[k] = (-(d / 0.07).powi(2)).exp()
                * if (ch[c] as f64) < 0.03 && rc[k] >= 0.03 {
                    0.1
                } else {
                    1.0
                };
            tw[k] = (-(d / 0.16).powi(2)).exp() + 1e-4;
            ts += tw[k];
        }
        let rest = (-(TAU / 0.07).powi(2)).exp();
        let sum = m[0] + m[1] + m[2] + rest;
        for k in 0..3 {
            wk[k][c] = (m[k] / sum) as f32;
            for q in 0..3 {
                tint[q][c] = (tint[q][c] as f64 + tw[k] / ts * rlin[k][q]) as f32;
            }
        }
        wk[3][c] = (rest / sum) as f32;
        dk[c] = bd as f32;
        rmatch[c] = m[0].max(m[1]).max(m[2]) as f32;
        cls[c] = if bd < TAU && (ch[c] as f64 >= 0.03 || rc[best] < 0.03) {
            best as u8
        } else {
            3
        };
    }
    let mut cnt = [0usize; 4];
    for &c in &cls {
        cnt[c as usize] += 1;
    }
    let mut min_pair = 9f64;
    for i in 0..3 {
        for j in i + 1..3 {
            min_pair = min_pair.min(
                d2(
                    [rl[i][0] * 2.0, rl[i][1], rl[i][2]],
                    [rl[j][0] * 2.0, rl[j][1], rl[j][2]],
                )
                .sqrt(),
            );
        }
    }
    let nonrest = n - cnt[3];
    let fallback = min_pair < 0.06
        || (nonrest > 0 && cnt[0].max(cnt[1]).max(cnt[2]) as f64 > 0.85 * nonrest as f64)
        || (nonrest as f64) < 0.1 * n as f64;
    let all = vec![1u8; n];
    let mut tc = vec![0f32; n];
    if !fallback {
        const START: [f64; 4] = [0.0, 0.2, 0.4, 0.58];
        const SPAN: f64 = 0.42; // role windows overlap by about half: one continuous sweep, never a stop
        let bw: Vec<Vec<f32>> = wk.iter().map(|a| box3(a, w, h, 2)).collect();
        for k in 0..4 {
            let src: Vec<f32> = if k < 3 {
                wk[k].clone()
            } else {
                wk[3].iter().map(|v| (1.0 - *v as f64) as f32).collect()
            };
            let dens = box3(&src, w, h, 10);
            let mx = dens.iter().fold(1e-6f64, |m, v| m.max(*v as f64));
            for c in 0..n {
                let o = if k < 3 {
                    0.4 * clamp(dk[c] as f64 / TAU, 0.0, 1.0) + 0.6 * (1.0 - dens[c] as f64 / mx)
                } else {
                    1.0 - dens[c] as f64 / mx
                };
                tc[c] = (tc[c] as f64 + bw[k][c] as f64 * (START[k] + SPAN * o)) as f32;
            }
        }
        for c in 0..n {
            let s = bw[0][c] as f64 + bw[1][c] as f64 + bw[2][c] as f64 + bw[3][c] as f64;
            tc[c] = (tc[c] as f64 / if s != 0.0 { s } else { 1.0 }) as f32;
        }
    } else {
        for c in 0..n {
            tc[c] = (1.0 - l0[c] as f64) as f32;
        }
    }
    tc = box3(&tc, w, h, if fallback { 3 } else { 2 });
    let lo = tc.iter().fold(1e9f64, |m, v| m.min(*v as f64));
    let hi = tc.iter().fold(-1e9f64, |m, v| m.max(*v as f64));
    for v in tc.iter_mut() {
        *v = ((*v as f64 - lo) / (hi - lo).max(1e-6)) as f32;
    }
    equalise(&mut tc, &all, 0.25);
    tc = box3(&tc, w, h, 2);
    let bt: Vec<Vec<f32>> = tint.iter().map(|a| box3(a, w, h, 2)).collect();

    // ----- focus: cheap cues, no model -----
    let mut s = box3(&e, w, h, 3);
    norm(&mut s, 0.97);
    let (s0, s1, s2) = (
        box3(&l0, w, h, w >> 3),
        box3(&l1, w, h, w >> 3),
        box3(&l2, w, h, w >> 3),
    );
    let mut cc = vec![0f32; n];
    for c in 0..n {
        let v = [
            0.5 * (l0[c] as f64 - s0[c] as f64),
            l1[c] as f64 - s1[c] as f64,
            l2[c] as f64 - s2[c] as f64,
        ];
        let u = [
            0.5 * (l0[c] as f64 - mean[0]),
            l1[c] as f64 - mean[1],
            l2[c] as f64 - mean[2],
        ];
        let hyp = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        cc[c] = (hyp(v) + 0.5 * hyp(u)) as f32;
    }
    norm(&mut cc, 0.97);
    let mut chn = ch.clone();
    norm(&mut chn, 0.97);
    // boundary prior: colours that also fill the top/left/right frame are background (the bottom is left out: subjects stand on it)
    let bc: Vec<usize> = (0..n)
        .filter(|c| {
            (c / w) < 6 || ((c % w < 6 || c % w >= w - 6) && ((c / w) as f64) < 0.7 * h as f64)
        })
        .collect();
    const K: usize = 5;
    let mut cen: Vec<[f64; 4]> = (0..K)
        .map(|k| {
            let c = bc[((k as f64 + 0.5) * bc.len() as f64 / K as f64) as usize];
            let l = cell(c);
            [l[0], l[1], l[2], 0.0]
        })
        .collect();
    let bd2 = |c: usize, ce: &[f64; 4]| d2(cell(c), [ce[0], ce[1], ce[2]]);
    for _ in 0..6 {
        let mut acc = [[0f64; 4]; K];
        for &c in &bc {
            let mut b = 0;
            for k in 1..K {
                if bd2(c, &cen[k]) < bd2(c, &cen[b]) {
                    b = k;
                }
            }
            let l = cell(c);
            acc[b][0] += l[0];
            acc[b][1] += l[1];
            acc[b][2] += l[2];
            acc[b][3] += 1.0;
        }
        for k in 0..K {
            if acc[k][3] != 0.0 {
                cen[k] = [
                    acc[k][0] / acc[k][3],
                    acc[k][1] / acc[k][3],
                    acc[k][2] / acc[k][3],
                    acc[k][3],
                ];
            }
        }
    }
    let mut b = vec![0f32; n];
    for (c, bv) in b.iter_mut().enumerate() {
        let mut m = 9f64;
        for ce in &cen {
            if ce[3] >= 0.08 * bc.len() as f64 {
                m = m.min(bd2(c, ce));
            }
        }
        *bv = if m > 8.0 { 0.0 } else { m.sqrt() as f32 };
    }
    norm(&mut b, 0.97);
    let mut sal = vec![0f32; n];
    for y in 0..h {
        for x in 0..w {
            let (c, u, v) = (
                y * w + x,
                x as f64 / w as f64 - 0.5,
                y as f64 / h as f64 - 0.5,
            );
            let cb = (-(u * u / (2.0 * 0.3 * 0.3) + v * v / (2.0 * 0.36 * 0.36))).exp();
            sal[c] = ((0.24 * s[c] as f64
                + 0.22 * cc[c] as f64
                + 0.10 * chn[c] as f64
                + 0.10 * rmatch[c] as f64
                + 0.34 * b[c] as f64)
                * (0.5 + 0.5 * cb)) as f32;
        }
    }
    // glare: a very bright area with no detail (sun haze, blown-out sky, fog) is light, not a subject
    for c in 0..n {
        let (bright, flat) = (
            clamp((l0[c] as f64 - 0.8) / 0.15, 0.0, 1.0),
            1.0 - clamp((s[c] as f64 - 0.1) / 0.3, 0.0, 1.0),
        );
        sal[c] = (sal[c] as f64 * (1.0 - 0.7 * bright * flat)) as f32;
    }
    sal = box3(&sal, w, h, 4);
    // pull toward the saliency centroid so one subject wins over scattered detail
    let (mut sx, mut sy, mut sw) = (0f64, 0f64, 0f64);
    for y in 0..h {
        for x in 0..w {
            let wt = (sal[y * w + x] as f64).powi(3);
            sx += wt * x as f64;
            sy += wt * y as f64;
            sw += wt;
        }
    }
    let (cx, cy) = (sx / sw, sy / sw);
    let mut sp = 0f64;
    for y in 0..h {
        for x in 0..w {
            sp += (sal[y * w + x] as f64).powi(3)
                * ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2));
        }
    }
    let sig = (1.5 * (sp / sw).sqrt()).max(0.18 * w as f64);
    for y in 0..h {
        for x in 0..w {
            let v = &mut sal[y * w + x];
            *v = (*v as f64
                * (0.45
                    + 0.55
                        * (-((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2))
                            / (2.0 * sig * sig))
                            .exp())) as f32;
        }
    }
    norm(&mut sal, 0.995);
    // Otsu threshold on a 64-bin histogram
    let mut hist = [0f64; 64];
    for v in &sal {
        hist[63.min((*v as f64 * 64.0) as usize)] += 1.0;
    }
    let (mut tot, nf) = (0f64, n as f64);
    for (i, hv) in hist.iter().enumerate() {
        tot += i as f64 * hv;
    }
    let (mut wb, mut sb, mut best_v, mut th) = (0f64, 0f64, -1f64, 32f64);
    for (i, hv) in hist.iter().enumerate() {
        wb += hv;
        sb += i as f64 * hv;
        if wb == 0.0 || wb == nf {
            continue;
        }
        let (mb, mf) = (sb / wb, (tot - sb) / (nf - wb));
        let v = wb * (nf - wb) * (mb - mf).powi(2);
        if v > best_v {
            best_v = v;
            th = (i + 1) as f64;
        }
    }
    let mut mask: Vec<u8> = sal.iter().map(|v| (*v as f64 * 64.0 >= th) as u8).collect();
    // keep the largest connected blob and any blob at least 30% of it
    let (lab, sizes) = blobs(&mask, w);
    let big = *sizes.iter().max().unwrap_or(&0) as f64;
    let mut area = 0f64;
    for c in 0..n {
        mask[c] = (mask[c] != 0 && sizes[lab[c] as usize] as f64 >= 0.3 * big) as u8;
        area += mask[c] as f64;
    }
    area /= nf;
    let (mut in_s, mut out_s) = (0f64, 0f64);
    for c in 0..n {
        if mask[c] != 0 {
            in_s += sal[c] as f64
        } else {
            out_s += sal[c] as f64
        }
    }
    let ratio = (in_s / (area * nf).max(1.0)) / (out_s / ((1.0 - area) * nf).max(1.0)).max(1e-6);
    let mut clear = area > 0.03 && area < 0.5 && ratio > 1.6;
    // ----- figure in front of a backdrop: a compact figure-sized blob that pops out of its surround, lying on the salient blob -----
    let (f0, f1, f2) = (
        box3(&l0, w, h, 20),
        box3(&l1, w, h, 20),
        box3(&l2, w, h, 20),
    );
    let pop: Vec<f32> = (0..n)
        .map(|c| {
            ((l0[c] as f64 - f0[c] as f64).powi(2)
                + (l1[c] as f64 - f1[c] as f64).powi(2)
                + (l2[c] as f64 - f2[c] as f64).powi(2))
            .sqrt() as f32
        })
        .collect();
    let pthr = 0.12f64.max(0.6 * pct(&pop, 0.995) as f64);
    let fm = box3(
        &pop.iter()
            .map(|v| (*v as f64 > pthr) as u8 as f32)
            .collect::<Vec<_>>(),
        w,
        h,
        2,
    );
    let fig: Vec<u8> = fm.iter().map(|v| (*v > 0.5) as u8).collect();
    let near = box3(&f32s(&mask), w, h, 6);
    let (flab, fsizes) = blobs(&fig, w);
    #[derive(Clone)]
    struct St {
        n: f64,
        x0: usize,
        x1: usize,
        y0: usize,
        y1: usize,
        d: f64,
        on: f64,
        sx: f64,
        sy: f64,
    }
    let mut st = vec![
        St {
            n: 0.0,
            x0: w,
            x1: 0,
            y0: h,
            y1: 0,
            d: 0.0,
            on: 0.0,
            sx: 0.0,
            sy: 0.0
        };
        fsizes.len()
    ];
    for y in 0..h {
        for x in 0..w {
            let c = y * w + x;
            if flab[c] == 0 {
                continue;
            }
            let q = &mut st[flab[c] as usize];
            q.n += 1.0;
            (q.x0, q.x1, q.y0, q.y1) = (q.x0.min(x), q.x1.max(x), q.y0.min(y), q.y1.max(y));
            q.d += pop[c] as f64;
            q.on += (near[c] as f64 > 0.1) as u8 as f64;
            q.sx += x as f64;
            q.sy += y as f64;
        }
    }
    let (mut lp, mut sp_, mut pn) = (0f64, 0f64, 0f64); // mean lightness and sharpness of the salient blob
    for c in 0..n {
        if mask[c] != 0 {
            lp += l0[c] as f64;
            sp_ += s[c] as f64;
            pn += 1.0;
        }
    }
    (lp, sp_) = (lp / pn.max(1.0), sp_ / pn.max(1.0));
    let mut best: Option<(usize, f64, f64, f64)> = None; // id, score, v, aspect
    for (id, q) in st.iter().enumerate().skip(1) {
        let (bw_, bh_) = ((q.x1 - q.x0 + 1) as f64, (q.y1 - q.y0 + 1) as f64);
        let (u, v) = (q.sx / q.n / w as f64 - 0.5, q.sy / q.n / h as f64 - 0.5);
        if !(q.n >= 0.004 * nf
            && q.n <= (0.12 * nf).min(0.35 * area * nf)
            && bh_ >= 0.12 * h as f64
            && q.n / (bw_ * bh_) >= 0.3
            && q.on / q.n >= 0.5
            && q.y0 > 0
            && q.x0 > 0
            && q.x1 < w - 1)
        {
            continue;
        }
        let score = q.d / q.n
            * (q.n / nf).sqrt()
            * (-(u * u / (2.0 * 0.3 * 0.3) + v * v / (2.0 * 0.4 * 0.4))).exp();
        if best.is_none_or(|b| score > b.1) {
            best = Some((id, score, v, bh_ / bw_));
        }
    }
    if let Some((id, _, _, asp)) = best.filter(|b| b.2.abs() <= 0.3) {
        let (mut l, mut sh, mut k) = (0f64, 0f64, 0f64);
        for c in 0..n {
            if flab[c] as usize == id {
                l += l0[c] as f64;
                sh += s[c] as f64;
                k += 1.0;
            }
        }
        // a figure on a glow is clearly more detailed than the glow, or it is a tall dark shape on a bright one
        if sh / k - sp_ >= 0.15 || (lp - l / k >= 0.3 && asp >= 1.5) {
            let g = box3(
                &flab
                    .iter()
                    .map(|v| (*v as usize == id) as u8 as f32)
                    .collect::<Vec<_>>(),
                w,
                h,
                4,
            );
            // the figure joins the salient blob; it stands alone only when that blob is no subject
            let ga = g.iter().filter(|v| **v as f64 > 0.12).count() as f64;
            if clear || ga >= 0.03 * nf {
                for c in 0..n {
                    mask[c] = ((clear && mask[c] != 0) || g[c] as f64 > 0.12) as u8;
                }
                clear = true;
            }
        }
    }
    if !clear {
        // no clear subject: a soft ellipse at the point of interest, so the picture still opens from somewhere sensible
        for y in 0..h {
            for x in 0..w {
                mask[y * w + x] = (((x as f64 - cx) / (0.2 * w as f64)).powi(2)
                    + ((y as f64 - cy) / (0.26 * h as f64)).powi(2)
                    < 1.0) as u8;
            }
        }
    }
    let mut f = box3(&f32s(&mask), w, h, 2);
    let closed: Vec<f32> = f.iter().map(|v| (*v as f64 > 0.4) as u8 as f32).collect(); // fills small holes
    f = box3(&closed, w, h, if clear { 2 } else { 8 });
    if clear {
        // snap the soft mask to colour edges: two cross-bilateral passes guided by the picture
        for _ in 0..2 {
            let mut g = vec![0f32; n];
            for y in 0..h {
                for x in 0..w {
                    let c = y * w + x;
                    let (mut a, mut wt) = (0f64, 0f64);
                    for j in [-4isize, -2, 0, 2, 4] {
                        for i in [-4isize, -2, 0, 2, 4] {
                            let q = (y as isize + j).clamp(0, h as isize - 1) as usize * w
                                + (x as isize + i).clamp(0, w as isize - 1) as usize;
                            let k = (-d2(cell(c), cell(q)) / (2.0 * 0.04 * 0.04)).exp();
                            a += k * f[q] as f64;
                            wt += k;
                        }
                    }
                    g[c] = (a / wt) as f32;
                }
            }
            f = g;
        }
        f = box3(&f, w, h, 1);
    }
    let inside: Vec<u8> = f.iter().map(|v| (*v > 0.5) as u8).collect();
    let outside: Vec<u8> = inside.iter().map(|v| 1 - v).collect();
    let (mut ts, mut dd) = (dt(&outside, w, h), dt(&inside, w, h));
    let (mut mi, mut mo) = (1e-6f64, 1e-6f64);
    for c in 0..n {
        if ts[c] < 1e8 {
            mi = mi.max(ts[c] as f64);
        }
        if dd[c] < 1e8 {
            mo = mo.max(dd[c] as f64);
        }
    }
    for c in 0..n {
        ts[c] = (1.0 - (ts[c] as f64 / mi).min(1.0)) as f32;
        dd[c] = (dd[c] as f64 / mo).min(1.0) as f32;
    }
    ts = box3(&ts, w, h, 2);
    dd = box3(&dd, w, h, 3);
    equalise(&mut dd, &outside, 0.5);
    // Tb: background arrival for the subject-first styles (half colour order, half distance from the subject), stretched to use the whole time
    let mut tb: Vec<f32> = (0..n)
        .map(|c| (0.5 * tc[c] as f64 + 0.5 * dd[c] as f64) as f32)
        .collect();
    let tv: Vec<f32> = (0..n).filter(|&c| outside[c] != 0).map(|c| tb[c]).collect();
    let (p2, p98) = (pct(&tv, 0.02) as f64, pct(&tv, 0.98) as f64);
    for v in tb.iter_mut() {
        *v = clamp((*v as f64 - p2) / (p98 - p2).max(1e-6), 0.0, 1.0) as f32;
    }
    equalise(&mut tb, &outside, 0.25);
    tb = box3(&tb, w, h, 2);
    let (mut m1, mut m2) = (vec![0f32; n * 4], vec![0f32; n * 4]);
    for c in 0..n {
        m1[c * 4..c * 4 + 4].copy_from_slice(&[f[c], ts[c], dd[c], tb[c]]);
        m2[c * 4..c * 4 + 4].copy_from_slice(&[bt[0][c], bt[1][c], bt[2][c], tc[c]]);
    }
    Ok((m1, m2, clear))
}

/// Area-average (box) downscale of a `w` x `h` RGBA image to 512 wide and `2*round(256*h/w)` tall.
/// Not part of the parity check: the JS reference feeds Lanczos (node) or the browser's filter (page).
pub(crate) fn downscale(rgba: &[u8], w: u32, h: u32) -> Result<(Vec<u8>, u32, u32), String> {
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        return Err(format!(
            "downscale: bad size {w}x{h} for {} bytes",
            rgba.len()
        ));
    }
    let (dw, dh) = (
        512usize,
        2 * (256.0 * h as f64 / w as f64).round().max(1.0) as usize,
    );
    let (sw, sh) = (w as usize, h as usize);
    let span = |i: usize, d: usize, s: usize| {
        (
            i * s / d,
            ((i + 1) * s).div_ceil(d).max(i * s / d + 1).min(s),
        )
    };
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let (y0, y1) = span(y, dh, sh);
        for x in 0..dw {
            let (x0, x1) = span(x, dw, sw);
            let mut acc = [0u32; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    for (q, a) in acc.iter_mut().enumerate() {
                        *a += rgba[(sy * sw + sx) * 4 + q] as u32;
                    }
                }
            }
            let cnt = ((y1 - y0) * (x1 - x0)) as u32;
            for q in 0..4 {
                out[(y * dw + x) * 4 + q] = ((acc[q] + cnt / 2) / cnt) as u8;
            }
        }
    }
    Ok((out, dw as u32, dh as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf, time::Instant};

    const ROLES: [[u8; 3]; 3] = [[0xff, 0x31, 0x59], [0x4b, 0xac, 0xad], [0xf0, 0xc0, 0x50]];
    const DISC: (f64, f64, f64) = (256.0, 150.0, 70.0);

    /// A saturated disc on a dark, low-detail gradient (512 x 288).
    fn synth() -> Vec<u8> {
        let mut px = Vec::with_capacity(512 * 288 * 4);
        for y in 0..288 {
            for x in 0..512 {
                let inside = (x as f64 - DISC.0).hypot(y as f64 - DISC.1) < DISC.2;
                let g = (20 + y / 8 + x / 32) as u8;
                px.extend_from_slice(&if inside {
                    [255, 40, 90, 255]
                } else {
                    [g, g, g + 10, 255]
                });
            }
        }
        px
    }

    fn mean_f(m1: &[f32], inside: bool) -> f64 {
        let (mut s, mut k) = (0f64, 0f64);
        for c in 0..256 * 144 {
            let (x, y) = ((c % 256) as f64 * 2.0 + 1.0, (c / 256) as f64 * 2.0 + 1.0);
            // 10 px margin keeps the soft edge out of both means
            let d = (x - DISC.0).hypot(y - DISC.1) - DISC.2;
            if (inside && d < -10.0) || (!inside && d > 10.0) {
                s += m1[c * 4] as f64;
                k += 1.0;
            }
        }
        s / k
    }

    #[test]
    fn figure_on_a_background_is_the_subject() {
        let (m1, _, clear) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        assert!(clear);
        let (i, o) = (mean_f(&m1, true), mean_f(&m1, false));
        assert!(i > 0.7 && o < 0.2, "inside {i} outside {o}");
    }

    #[test]
    fn channels_stay_in_range_and_runs_are_identical() {
        let (a1, a2, _) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        let (b1, b2, _) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        assert!(
            a1.iter()
                .chain(&a2)
                .all(|v| (-1e-4..=1.0 + 1e-4).contains(v))
        );
        assert!(
            a1.iter()
                .chain(&a2)
                .zip(b1.iter().chain(&b2))
                .all(|(x, y)| x.to_bits() == y.to_bits())
        );
    }

    #[test]
    fn bad_sizes_are_errors() {
        let px = vec![0u8; 512 * 288 * 4];
        assert!(build_maps(&px, 511, 288, ROLES).is_err());
        assert!(build_maps(&px, 512, 287, ROLES).is_err());
        assert!(build_maps(&px, 0, 0, ROLES).is_err());
        assert!(build_maps(&px[4..], 512, 288, ROLES).is_err());
        assert!(downscale(&px, 0, 10).is_err());
        assert!(downscale(&px, 512, 100).is_err());
    }

    #[test]
    fn a_flat_image_has_no_subject() {
        let px = [90u8, 120, 200, 255].repeat(512 * 288);
        let (m1, m2, clear) = build_maps(&px, 512, 288, ROLES).unwrap();
        assert!(!clear && m1.len() == 256 * 144 * 4 && m2.len() == m1.len());
    }

    #[test]
    fn downscale_averages_to_512_wide() {
        let px = [10u8, 20, 30, 255].repeat(2880 * 1800);
        let (out, w, h) = downscale(&px, 2880, 1800).unwrap();
        assert_eq!((w, h, out.len()), (512, 320, 512 * 320 * 4));
        assert!(out.chunks(4).all(|p| p == [10, 20, 30, 255]));
        let (out, w, h) = downscale(&[10u8, 20, 30, 255].repeat(3440 * 1440), 3440, 1440).unwrap();
        assert_eq!((w, h, out.len()), (512, 214, 512 * 214 * 4));
    }

    fn dir() -> PathBuf {
        let d = std::env::var("FADE_MAPS_PARITY_DIR").map(PathBuf::from);
        d.unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../parity-vectors"))
    }

    fn files(ext: &str) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == ext))
            .collect();
        v.sort();
        v
    }

    fn f32s(p: PathBuf) -> Vec<f32> {
        fs::read(p)
            .unwrap()
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    }

    /// Against the JS reference: `<id>.<h>.rgba` (512 wide), `<id>.m1.f32`, `<id>.m2.f32` and `<id>.txt` ("clear=1 rrggbb rrggbb rrggbb").
    #[test]
    #[ignore]
    fn fade_maps_parity() {
        let mut pass = 0;
        let rgba = files("rgba");
        assert!(!rgba.is_empty(), "no vectors in {:?}", dir());
        for p in &rgba {
            let name = p.file_name().unwrap().to_str().unwrap();
            let (id, h) = name.trim_end_matches(".rgba").rsplit_once('.').unwrap();
            let meta = fs::read_to_string(p.with_file_name(format!("{id}.txt"))).unwrap();
            let mut it = meta.split_whitespace();
            let js_clear = it.next().unwrap() == "clear=1";
            let hex: Vec<u8> = it
                .flat_map(|c| {
                    (0..3).map(move |i| u8::from_str_radix(&c[i * 2..i * 2 + 2], 16).unwrap())
                })
                .collect();
            let roles = [
                [hex[0], hex[1], hex[2]],
                [hex[3], hex[4], hex[5]],
                [hex[6], hex[7], hex[8]],
            ];
            let (m1, m2, clear) =
                build_maps(&fs::read(p).unwrap(), 512, h.parse().unwrap(), roles).unwrap();
            let (r1, r2) = (
                f32s(p.with_file_name(format!("{id}.m1.f32"))),
                f32s(p.with_file_name(format!("{id}.m2.f32"))),
            );
            let mut diff = [0f32; 8];
            let mut wc = (0f32, 0usize, 0f32, 0f32);
            for (i, (a, b)) in m1.iter().zip(&r1).chain(m2.iter().zip(&r2)).enumerate() {
                let q = (i / (m1.len())) * 4 + i % 4;
                diff[q] = diff[q].max((a - b).abs());
                if (a - b).abs() > wc.0 {
                    wc = ((a - b).abs(), i, *a, *b);
                }
            }
            let mx = diff.iter().cloned().fold(0f32, f32::max);
            println!(
                "PARITY {id:12} clear {clear}/{js_clear} max {mx:.2e} channels {:?} worst cell {} rust {} js {}",
                diff.map(|d| format!("{d:.0e}")),
                wc.1,
                wc.2,
                wc.3
            );
            if clear == js_clear && mx <= 1e-3 {
                pass += 1;
            }
        }
        println!("PARITY pass {pass}/{}", rgba.len());
        assert_eq!(pass, rgba.len());
    }

    /// Release timing: `downscale` at the native size of every `.jpg`/`.png` in the vector dir, `build_maps` on the 512-wide inputs.
    #[test]
    #[ignore]
    fn fade_maps_timing() {
        let med = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[v.len() - 1])
        };
        let (mut down, mut build) = (Vec::new(), Vec::new());
        for p in files("jpg").into_iter().chain(files("png")) {
            let im = image::open(&p).unwrap().to_rgba8();
            let t = Instant::now();
            let (small, w, h) = downscale(im.as_raw(), im.width(), im.height()).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let t = Instant::now();
            build_maps(&small, w, h, ROLES).unwrap();
            let bms = t.elapsed().as_secs_f64() * 1e3;
            println!(
                "TIMING {:14} {}x{} downscale {ms:.1} ms build {bms:.1} ms",
                p.file_name().unwrap().to_str().unwrap(),
                im.width(),
                im.height()
            );
            down.push(ms);
            build.push(bms);
        }
        let (d, b) = (med(down), med(build));
        println!(
            "TIMING downscale median {:.1} max {:.1} ms; build median {:.1} max {:.1} ms",
            d.0, d.1, b.0, b.1
        );
    }
}
