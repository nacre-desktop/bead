// SPDX-License-Identifier: MIT
//! The Line to light map builder: a port of the preview's `buildMaps3` (B0481). Pure CPU, deterministic.
//! JS names are kept so a reference change re-ports as a diff. Like JS, plain numbers are f64 and every
//! Float32Array store is an `as f32` (`Vec<f32>` here), so the two sides round in the same places.

const TAU: f64 = 0.11;

fn clamp(x: f64, a: f64, b: f64) -> f64 {
    b.min(a.max(x))
}

/// f32 storage widened back to a JS number.
fn up(v: f32) -> f64 {
    v as f64
}

/// A Float32Array filled from `f(cell)`.
fn vf(n: usize, f: impl Fn(usize) -> f64) -> Vec<f32> {
    (0..n).map(|c| f(c) as f32).collect()
}

/// A 0/1 Float32Array.
fn on(it: impl Iterator<Item = bool>) -> Vec<f32> {
    it.map(|b| b as u8 as f32).collect()
}

fn apply(a: &mut [f32], f: impl Fn(f64) -> f64) {
    for v in a {
        *v = f(up(*v)) as f32;
    }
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

/// Two-pass chamfer distance (1 / 1.414) from the `seed` cells, travelling only through `ok` cells.
fn dt(seed: &[u8], ok: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut d: Vec<f32> = seed.iter().map(|&s| 1e9 * (s == 0) as u8 as f32).collect();
    let (wi, hi) = (w as isize, h as isize);
    for fw in [1isize, -1] {
        for i in 0..w * h {
            let c = if fw > 0 { i } else { w * h - 1 - i };
            let (x, y) = ((c % w) as isize, (c / w) as isize);
            for (ox, oy, wt) in [(-1, 0, 1.0), (0, -1, 1.0), (-1, -1, 1.414), (1, -1, 1.414)] {
                let (nx, ny) = (x + fw * ox, y + fw * oy);
                let in_grid = nx >= 0 && ny >= 0 && nx < wi && ny < hi;
                if ok[c] != 0 && in_grid && ok[(ny * wi + nx) as usize] != 0 {
                    d[c] = up(d[c]).min(up(d[(ny * wi + nx) as usize]) + wt) as f32;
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
    let k = 1.0 / (2 * r + 1) as f64;
    // One running-sum pass along `lines` lines of `len` cells (cell stride `st`, line stride `ls`), edges clamped.
    let pass = |s: &[f32], len: usize, st: usize, lines: usize, ls: usize| {
        let mut t = vec![0f32; s.len()];
        for o in (0..lines).map(|l| l * ls) {
            let at = |i: usize| up(s[o + i * st]);
            let mut acc = (-(r as isize)..=r as isize)
                .fold(0f64, |a, i| a + at(i.clamp(0, len as isize - 1) as usize));
            for x in 0..len {
                t[o + x * st] = (acc * k) as f32;
                acc += at((len - 1).min(x + r + 1)) - at(x.saturating_sub(r));
            }
        }
        t
    };
    let mut s = a.to_vec();
    for _ in 0..3 {
        s = pass(&pass(&s, w, 1, h, w), h, w, w, 1);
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
            let nb = [
                (x > 0).then(|| c - 1),
                (x < w - 1).then(|| c + 1),
                (c >= w).then(|| c - w),
                (c + w < n).then(|| c + w),
            ];
            for q in nb.into_iter().flatten() {
                if mask[q] != 0 && lab[q] == 0 {
                    lab[q] = id;
                    stack.push(q);
                }
            }
        }
        sizes.push(sz);
    }
    (lab, sizes)
}

/// The element at `min(len-1, floor(p*len))` of the sorted values (0 for no values, where JS gives NaN).
fn pct(a: &[f32], p: f64) -> f64 {
    if a.is_empty() {
        return 0.0;
    }
    let mut s = a.to_vec();
    let i = (s.len() - 1).min((p * s.len() as f64) as usize);
    up(*s.select_nth_unstable_by(i, f32::total_cmp).1)
}

fn norm(a: &mut [f32], p: f64) {
    let m = pct(a, p).max(1e-6);
    apply(a, |v| (v / m).min(1.0));
}

/// Pull values toward their rank among the selected cells (lower bound, equal values share a rank).
fn equalise(a: &mut [f32], sel: &[u8], mix: f64) {
    let mut s: Vec<f32> = a
        .iter()
        .zip(sel)
        .filter(|p| *p.1 != 0)
        .map(|p| *p.0)
        .collect();
    if s.len() < 2 {
        return;
    }
    s.sort_by(f32::total_cmp);
    for v in a.iter_mut().zip(sel).filter(|p| *p.1 != 0).map(|p| p.0) {
        let lo = s.partition_point(|x| *x < *v);
        *v = (mix * lo as f64 / (s.len() - 1) as f64 + (1.0 - mix) * up(*v)) as f32;
    }
}

type Maps = (Vec<f32>, Vec<f32>, Vec<f32>, bool);
/// Maps for a `pw` x `ph` RGBA image (even sizes): `(m1, m2, lz, clear)`, `(pw/2)*(ph/2)*4` f32 each
/// (lz one per cell), row 0 on top. m1 = F, Ts, Do, Tb; m2 = linear tint r, g, b, Tc; lz = the
/// lines-only zone; `clear` is false when no subject was found.
pub(crate) fn build_maps(px: &[u8], pw: u32, ph: u32, roles: [[u8; 3]; 3]) -> Result<Maps, String> {
    let (pw, ph) = (pw as usize, ph as usize);
    if pw == 0 || ph == 0 || pw % 2 != 0 || ph % 2 != 0 || px.len() != pw * ph * 4 {
        let len = px.len();
        return Err(format!("build_maps: bad size {pw}x{ph} for {len} bytes"));
    }
    let (w, h) = (pw >> 1, ph >> 1);
    let n = w * h;
    let p = |i: usize| px[i] as f64;
    let lum = vf(pw * ph, |i| {
        (0.2126 * p(i * 4) + 0.7152 * p(i * 4 + 1) + 0.0722 * p(i * 4 + 2)) / 255.0
    });
    let dx = |a: usize, b: usize| (up(lum[a]) - up(lum[b])).abs();
    let xy = |c: usize| ((c % w) as f64, (c / w) as f64);
    let [mut l0, mut l1, mut l2, mut e, mut ch] = std::array::from_fn(|_| vec![0f32; n]);
    let mut mean = [0f64; 3];
    for c in 0..n {
        let (x, y) = (c % w, c / w);
        let (mut r, mut g, mut b, mut en) = (0f64, 0f64, 0f64, 0f64);
        for j in 0..2 {
            for i in 0..2 {
                let (fx, fy) = (x * 2 + i, y * 2 + j);
                let o = (fy * pw + fx) * 4;
                (r, g, b) = (r + p(o), g + p(o + 1), b + p(o + 2));
                en += dx(
                    fy * pw + (pw - 1).min(fx + 1),
                    fy * pw + fx.saturating_sub(1),
                ) + dx(
                    (ph - 1).min(fy + 1) * pw + fx,
                    fy.saturating_sub(1) * pw + fx,
                );
            }
        }
        let l = oklab(r / 4.0, g / 4.0, b / 4.0);
        (l0[c], l1[c], l2[c]) = (l[0] as f32, l[1] as f32, l[2] as f32);
        (e[c], ch[c]) = ((en / 4.0) as f32, l[1].hypot(l[2]) as f32);
        for q in 0..3 {
            mean[q] += l[q] / n as f64;
        }
    }
    let cell = |c: usize| [up(l0[c]), up(l1[c]), up(l2[c])];
    let rf = roles.map(|c| c.map(f64::from));
    let rl = rf.map(|c| oklab(c[0], c[1], c[2]));
    let rlin = rf.map(|c| c.map(lin));
    let rc = rl.map(|l| l[1].hypot(l[2]));

    // ----- colour roles: soft membership, tint, order -----
    let mut wk: Vec<Vec<f32>> = vec![vec![0f32; n]; 4];
    let mut tint: Vec<Vec<f32>> = vec![vec![0f32; n]; 3];
    let (mut dk, mut rmatch, mut cnt) = (vec![0f32; n], vec![0f32; n], [0usize; 4]);
    for c in 0..n {
        let (mut best, mut bd, mut m, mut ts, mut tw) = (0usize, 9f64, [0f64; 3], 0f64, [0f64; 3]);
        let dull = up(ch[c]) < 0.03;
        for k in 0..3 {
            let d = d2(cell(c), rl[k]).sqrt();
            if d < bd {
                (bd, best) = (d, k);
            }
            m[k] = (-(d / 0.07).powi(2)).exp() * if dull && rc[k] >= 0.03 { 0.1 } else { 1.0 };
            tw[k] = (-(d / 0.16).powi(2)).exp() + 1e-4;
            ts += tw[k];
        }
        let rest = (-(TAU / 0.07).powi(2)).exp();
        let sum = m[0] + m[1] + m[2] + rest;
        for k in 0..3 {
            wk[k][c] = (m[k] / sum) as f32;
            for q in 0..3 {
                tint[q][c] = (up(tint[q][c]) + tw[k] / ts * rlin[k][q]) as f32;
            }
        }
        wk[3][c] = (rest / sum) as f32;
        dk[c] = bd as f32;
        rmatch[c] = m[0].max(m[1]).max(m[2]) as f32;
        let ok = bd < TAU && (!dull || rc[best] < 0.03);
        cnt[if ok { best } else { 3 }] += 1;
    }
    let dbl = |l: [f64; 3]| [l[0] * 2.0, l[1], l[2]];
    let min_pair = [(0, 1), (0, 2), (1, 2)]
        .iter()
        .fold(9f64, |m, &(i, j)| m.min(d2(dbl(rl[i]), dbl(rl[j])).sqrt()));
    let nonrest = n - cnt[3];
    let fallback = min_pair < 0.06
        || (nonrest > 0 && cnt[0].max(cnt[1]).max(cnt[2]) as f64 > 0.85 * nonrest as f64)
        || (nonrest as f64) < 0.1 * n as f64;
    let mut tc = if fallback {
        vf(n, |c| 1.0 - up(l0[c]))
    } else {
        const START: [f64; 4] = [0.0, 0.2, 0.4, 0.58];
        const SPAN: f64 = 0.42; // role windows overlap by about half: one continuous sweep, never a stop
        let bw: Vec<Vec<f32>> = wk.iter().map(|a| box3(a, w, h, 2)).collect();
        let mut tc = vec![0f32; n];
        for k in 0..4 {
            let src = vf(n, |c| {
                if k < 3 {
                    up(wk[k][c])
                } else {
                    1.0 - up(wk[3][c])
                }
            });
            let dens = box3(&src, w, h, 10);
            let mx = dens.iter().fold(1e-6f64, |m, v| m.max(up(*v)));
            for c in 0..n {
                let (a, b) = if k < 3 { (0.4, 0.6) } else { (0.0, 1.0) };
                let o = a * clamp(up(dk[c]) / TAU, 0.0, 1.0) + b * (1.0 - up(dens[c]) / mx);
                tc[c] = (up(tc[c]) + up(bw[k][c]) * (START[k] + SPAN * o)) as f32;
            }
        }
        for c in 0..n {
            let s = up(bw[0][c]) + up(bw[1][c]) + up(bw[2][c]) + up(bw[3][c]);
            tc[c] = (up(tc[c]) / if s != 0.0 { s } else { 1.0 }) as f32;
        }
        tc
    };
    tc = box3(&tc, w, h, if fallback { 3 } else { 2 });
    let lo = tc.iter().fold(1e9f64, |m, v| m.min(up(*v)));
    let hi = tc.iter().fold(-1e9f64, |m, v| m.max(up(*v)));
    apply(&mut tc, |v| (v - lo) / (hi - lo).max(1e-6));
    equalise(&mut tc, &vec![1u8; n], 0.25);
    tc = box3(&tc, w, h, 2);
    let bt: Vec<Vec<f32>> = tint.iter().map(|a| box3(a, w, h, 2)).collect();

    // ----- focus: cheap cues, no model -----
    let mut s = box3(&e, w, h, 3);
    norm(&mut s, 0.97);
    let [s0, s1, s2] = [&l0, &l1, &l2].map(|l| box3(l, w, h, w >> 3));
    let hyp = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let mut cc = vf(n, |c| {
        let l = cell(c);
        let v = [0.5 * (l[0] - up(s0[c])), l[1] - up(s1[c]), l[2] - up(s2[c])];
        let u = [0.5 * (l[0] - mean[0]), l[1] - mean[1], l[2] - mean[2]];
        hyp(v) + 0.5 * hyp(u)
    });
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
            let l = cell(bc[((k as f64 + 0.5) * bc.len() as f64 / K as f64) as usize]);
            [l[0], l[1], l[2], 0.0]
        })
        .collect();
    let bd2 = |c: usize, ce: &[f64; 4]| d2(cell(c), [ce[0], ce[1], ce[2]]);
    for _ in 0..6 {
        let mut acc = [[0f64; 4]; K];
        for &c in &bc {
            let b = (0..K)
                .min_by(|&a, &b| bd2(c, &cen[a]).total_cmp(&bd2(c, &cen[b])))
                .unwrap();
            let l = cell(c);
            for (a, v) in acc[b].iter_mut().zip([l[0], l[1], l[2], 1.0]) {
                *a += v;
            }
        }
        for (ce, a) in cen.iter_mut().zip(acc).filter(|(_, a)| a[3] != 0.0) {
            *ce = [a[0] / a[3], a[1] / a[3], a[2] / a[3], a[3]];
        }
    }
    let mut b = vf(n, |c| {
        let m = cen
            .iter()
            .filter(|ce| ce[3] >= 0.08 * bc.len() as f64)
            .fold(9f64, |m, ce| m.min(bd2(c, ce)));
        if m > 8.0 { 0.0 } else { m.sqrt() }
    });
    norm(&mut b, 0.97);
    let mut sal = vf(n, |c| {
        let (x, y) = xy(c);
        let (u, v) = (x / w as f64 - 0.5, y / h as f64 - 0.5);
        let cb = (-(u * u / (2.0 * 0.3 * 0.3) + v * v / (2.0 * 0.36 * 0.36))).exp();
        let cues = [s[c], cc[c], chn[c], rmatch[c], b[c]];
        let k = [0.24, 0.22, 0.10, 0.10, 0.34];
        (0..5).fold(0.0, |a, i| a + k[i] * up(cues[i])) * (0.5 + 0.5 * cb)
    });
    // glare: a very bright area with no detail (sun haze, blown-out sky, fog) is light, not a subject
    sal = vf(n, |c| {
        let bright = clamp((up(l0[c]) - 0.8) / 0.15, 0.0, 1.0);
        let flat = 1.0 - clamp((up(s[c]) - 0.1) / 0.3, 0.0, 1.0);
        up(sal[c]) * (1.0 - 0.7 * bright * flat)
    });
    sal = box3(&sal, w, h, 4);
    // pull toward the saliency centroid so one subject wins over scattered detail
    let (mut sx, mut sy, mut sw) = (0f64, 0f64, 0f64);
    for (c, v) in sal.iter().enumerate() {
        let (x, y) = xy(c);
        let wt = up(*v).powi(3);
        (sx, sy, sw) = (sx + wt * x, sy + wt * y, sw + wt);
    }
    let (cx, cy) = (sx / sw, sy / sw);
    let r2 = |c: usize| (xy(c).0 - cx).powi(2) + (xy(c).1 - cy).powi(2);
    let mut sp = 0f64;
    for (c, v) in sal.iter().enumerate() {
        sp += up(*v).powi(3) * r2(c);
    }
    let sig = (1.5 * (sp / sw).sqrt()).max(0.18 * w as f64);
    let sg = 2.0 * sig * sig;
    sal = vf(n, |c| up(sal[c]) * (0.45 + 0.55 * (-r2(c) / sg).exp()));
    norm(&mut sal, 0.995);
    // Otsu threshold on a 64-bin histogram
    let (mut hist, mut tot) = ([0f64; 64], 0f64);
    for v in &sal {
        let bin = 63.min((up(*v) * 64.0) as usize);
        hist[bin] += 1.0;
        tot += bin as f64; // integers, so the sum is exact in any order
    }
    let nf = n as f64;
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
            (best_v, th) = (v, (i + 1) as f64);
        }
    }
    let mut mask: Vec<u8> = sal.iter().map(|v| (up(*v) * 64.0 >= th) as u8).collect();
    // keep the largest connected blob and any blob at least 30% of it
    let (lab, sizes) = blobs(&mask, w);
    let big = *sizes.iter().max().unwrap_or(&0) as f64;
    for c in 0..n {
        mask[c] = (mask[c] != 0 && sizes[lab[c] as usize] as f64 >= 0.3 * big) as u8;
    }
    let area = mask.iter().filter(|m| **m != 0).count() as f64 / nf;
    let sum = |on: bool| {
        (0..n)
            .filter(|&c| (mask[c] != 0) == on)
            .fold(0f64, |t, c| t + up(sal[c]))
    };
    let ratio =
        (sum(true) / (area * nf).max(1.0)) / (sum(false) / ((1.0 - area) * nf).max(1.0)).max(1e-6);
    let mut clear = area > 0.03 && area < 0.5 && ratio > 1.6;
    // ----- figure in front of a backdrop: a compact figure-sized blob that pops out of its surround, lying on the salient blob -----
    let [f0, f1, f2] = [&l0, &l1, &l2].map(|l| box3(l, w, h, 20));
    let sq = |a: &[f32], b: &[f32], c: usize| (up(a[c]) - up(b[c])).powi(2);
    let pop = vf(n, |c| {
        (sq(&l0, &f0, c) + sq(&l1, &f1, c) + sq(&l2, &f2, c)).sqrt()
    });
    let pthr = 0.12f64.max(0.6 * pct(&pop, 0.995));
    let fm = box3(&on(pop.iter().map(|v| up(*v) > pthr)), w, h, 2);
    let fig: Vec<u8> = fm.iter().map(|v| (*v > 0.5) as u8).collect();
    let near = box3(&on(mask.iter().map(|m| *m != 0)), w, h, 6);
    let (flab, fsizes) = blobs(&fig, w);
    // per blob: n, x0, x1, y0, y1, sum of pop, cells near the salient mask, sum x, sum y
    let mut st = vec![[0.0, w as f64, 0.0, h as f64, 0.0, 0.0, 0.0, 0.0, 0.0]; fsizes.len()];
    for c in (0..n).filter(|&c| flab[c] != 0) {
        let (x, y) = xy(c);
        let q = &mut st[flab[c] as usize];
        q[0] += 1.0;
        (q[1], q[2], q[3], q[4]) = (q[1].min(x), q[2].max(x), q[3].min(y), q[4].max(y));
        q[5] += up(pop[c]);
        q[6] += (up(near[c]) > 0.1) as u8 as f64;
        (q[7], q[8]) = (q[7] + x, q[8] + y);
    }
    // mean of `a` over the cells `sel` picks
    let avg = |a: &[f32], sel: &dyn Fn(usize) -> bool| {
        let (t, k) = (0..n)
            .filter(|&c| sel(c))
            .fold((0f64, 0f64), |(t, k), c| (t + up(a[c]), k + 1.0));
        t / k.max(1.0)
    };
    let in_mask = |c: usize| mask[c] != 0;
    let (lp, sp_) = (avg(&l0, &in_mask), avg(&s, &in_mask)); // lightness and sharpness of the salient blob
    let mut best: Option<(usize, f64, f64, f64)> = None; // id, score, v, aspect
    for (id, &[cn, x0, x1, y0, y1, dsum, nr, sx, sy]) in st.iter().enumerate().skip(1) {
        let (bw_, bh_) = (x1 - x0 + 1.0, y1 - y0 + 1.0);
        let (u, v) = (sx / cn / w as f64 - 0.5, sy / cn / h as f64 - 0.5);
        if !(cn >= 0.004 * nf
            && cn <= (0.12 * nf).min(0.35 * area * nf)
            && bh_ >= 0.12 * h as f64
            && cn / (bw_ * bh_) >= 0.3
            && nr / cn >= 0.5
            && y0 > 0.0
            && x0 > 0.0
            && x1 < (w - 1) as f64)
        {
            continue;
        }
        let score = dsum / cn
            * (cn / nf).sqrt()
            * (-(u * u / (2.0 * 0.3 * 0.3) + v * v / (2.0 * 0.4 * 0.4))).exp();
        if best.is_none_or(|b| score > b.1) {
            best = Some((id, score, v, bh_ / bw_));
        }
    }
    if let Some((id, _, _, asp)) = best.filter(|b| b.2.abs() <= 0.3) {
        let in_fig = |c: usize| flab[c] as usize == id;
        // a figure on a glow is clearly more detailed than the glow, or it is a tall dark shape on a bright one
        if avg(&s, &in_fig) - sp_ >= 0.15 || (lp - avg(&l0, &in_fig) >= 0.3 && asp >= 1.5) {
            let g = box3(&on((0..n).map(in_fig)), w, h, 4);
            // the figure joins the salient blob; it stands alone only when that blob is no subject
            let ga = g.iter().filter(|v| up(**v) > 0.12).count() as f64;
            if clear || ga >= 0.03 * nf {
                for c in 0..n {
                    mask[c] = ((clear && mask[c] != 0) || up(g[c]) > 0.12) as u8;
                }
                clear = true;
            }
        }
    }
    if !clear {
        // no clear subject: a soft ellipse at the point of interest, so the picture still opens from somewhere sensible
        let (ex, ey) = (0.2 * w as f64, 0.26 * h as f64);
        for (c, m) in mask.iter_mut().enumerate() {
            let (x, y) = xy(c);
            *m = (((x - cx) / ex).powi(2) + ((y - cy) / ey).powi(2) < 1.0) as u8;
        }
    }
    let mut f = box3(&on(mask.iter().map(|m| *m != 0)), w, h, 2);
    let closed = on(f.iter().map(|v| up(*v) > 0.4)); // fills small holes
    f = box3(&closed, w, h, if clear { 2 } else { 8 });
    if clear {
        // snap the soft mask to colour edges: two cross-bilateral passes guided by the picture
        let off = [-4isize, -2, 0, 2, 4];
        for _ in 0..2 {
            f = vf(n, |c| {
                let (x, y) = ((c % w) as isize, (c / w) as isize);
                let (mut a, mut wt) = (0f64, 0f64);
                for j in off {
                    for i in off {
                        let q = (y + j).clamp(0, h as isize - 1) as usize * w
                            + (x + i).clamp(0, w as isize - 1) as usize;
                        let k = (-d2(cell(c), cell(q)) / (2.0 * 0.04 * 0.04)).exp();
                        (a, wt) = (a + k * up(f[q]), wt + k);
                    }
                }
                a / wt
            });
        }
        f = box3(&f, w, h, 1);
    }
    let inside: Vec<u8> = f.iter().map(|v| (*v > 0.5) as u8).collect();
    let outside: Vec<u8> = inside.iter().map(|v| 1 - v).collect();
    let all = vec![1; n];
    let (mut ts, mut dd) = (dt(&outside, &all, w, h), dt(&inside, &all, w, h));
    let reach = |a: &[f32]| {
        a.iter()
            .filter(|v| **v < 1e8)
            .fold(1e-6f64, |m, v| m.max(up(*v)))
    };
    let (mi, mo) = (reach(&ts), reach(&dd));
    apply(&mut ts, |v| 1.0 - (v / mi).min(1.0));
    apply(&mut dd, |v| (v / mo).min(1.0));
    ts = box3(&ts, w, h, 2);
    dd = box3(&dd, w, h, 3);
    equalise(&mut dd, &outside, 0.5);
    // Tb: background arrival for the subject-first styles (half colour order, half distance from the subject), stretched to use the whole time
    let mut tb = vf(n, |c| 0.5 * up(tc[c]) + 0.5 * up(dd[c]));
    let tv: Vec<f32> = (0..n).filter(|&c| outside[c] != 0).map(|c| tb[c]).collect();
    let (p2, p98) = (pct(&tv, 0.02), pct(&tv, 0.98));
    let span = (p98 - p2).max(1e-6);
    apply(&mut tb, |v| clamp((v - p2) / span, 0.0, 1.0));
    equalise(&mut tb, &outside, 0.25);
    tb = box3(&tb, w, h, 2);
    let m1 = (0..n).flat_map(|c| [f[c], ts[c], dd[c], tb[c]]).collect();
    let m2 = (0..n)
        .flat_map(|c| [bt[0][c], bt[1][c], bt[2][c], tc[c]])
        .collect();
    // C9 (B0486): the lines also reach limbs, hair and frame-touching bodies: cells at least 75% as salient as the
    // Otsu threshold, connected to the subject through such cells, at most 24 cells out. No subject, no growth.
    let mut lz = vec![0f32; n];
    if clear {
        let ok: Vec<u8> = (0..n)
            .map(|c| (mask[c] != 0 || up(sal[c]) * 64.0 >= 0.75 * th) as u8)
            .collect();
        let d = dt(&mask, &ok, w, h);
        lz = box3(&on((0..n).map(|c| d[c] <= 24.0 && mask[c] == 0)), w, h, 2);
    }
    Ok((m1, m2, lz, clear))
}

/// Area-average (box) downscale of a `w` x `h` RGBA image to 512 wide and `2*round(256*h/w)` tall.
/// Not part of the parity check: the JS reference feeds Lanczos (node) or the browser's filter (page).
pub(crate) fn downscale(rgba: &[u8], w: u32, h: u32) -> Result<(Vec<u8>, u32, u32), String> {
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        let len = rgba.len();
        return Err(format!("downscale: bad size {w}x{h} for {len} bytes"));
    }
    let dw = 512usize;
    let dh = 2 * (256.0 * h as f64 / w as f64).round().max(1.0) as usize;
    let (sw, sh) = (w as usize, h as usize);
    let span = |i: usize, d: usize, s: usize| {
        let a = i * s / d;
        (a, ((i + 1) * s).div_ceil(d).max(a + 1).min(s))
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
        let (m1, _, _, clear) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        assert!(clear);
        let (i, o) = (mean_f(&m1, true), mean_f(&m1, false));
        assert!(i > 0.7 && o < 0.2, "inside {i} outside {o}");
    }

    #[test]
    fn channels_stay_in_range_and_runs_are_identical() {
        let (a1, a2, al, _) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        let (b1, b2, bl, _) = build_maps(&synth(), 512, 288, ROLES).unwrap();
        assert!(
            a1.iter()
                .chain(&a2)
                .chain(&al)
                .all(|v| (-1e-4..=1.0 + 1e-4).contains(v))
        );
        assert!(
            a1.iter()
                .chain(&a2)
                .chain(&al)
                .zip(b1.iter().chain(&b2).chain(&bl))
                .all(|(x, y)| x.to_bits() == y.to_bits())
        );
    }

    /// B0486: the distance stops at a cell that is not allowed.
    #[test]
    fn distance_travels_only_through_allowed_cells() {
        let d = dt(&[1, 0, 0, 0, 0], &[1, 1, 0, 1, 1], 5, 1);
        assert_eq!(d, [0.0, 1.0, 1e9, 1e9, 1e9]);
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
        let (m1, m2, lz, clear) = build_maps(&px, 512, 288, ROLES).unwrap();
        assert!(!clear && m1.len() == 256 * 144 * 4 && m2.len() == m1.len());
        assert!(
            lz.len() == 256 * 144 && lz.iter().all(|v| *v == 0.0),
            "no subject, no growth"
        );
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

    /// Against the JS reference: `<id>.<h>.rgba` (512 wide), `<id>.m1.f32`, `<id>.m2.f32`, `<id>.lz.f32` and `<id>.txt` ("clear=1 rrggbb rrggbb rrggbb").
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
            let (m1, m2, lz, clear) =
                build_maps(&fs::read(p).unwrap(), 512, h.parse().unwrap(), roles).unwrap();
            let (r1, r2, rl) = (
                f32s(p.with_file_name(format!("{id}.m1.f32"))),
                f32s(p.with_file_name(format!("{id}.m2.f32"))),
                f32s(p.with_file_name(format!("{id}.lz.f32"))),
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
            // B0486: the lines-only zone, one per cell
            let dl = lz
                .iter()
                .zip(&rl)
                .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
            let mx = diff.iter().cloned().fold(dl, f32::max);
            println!(
                "PARITY {id:12} clear {clear}/{js_clear} max {mx:.2e} channels {:?} lz {dl:.0e} worst cell {} rust {} js {}",
                diff.map(|d| format!("{d:.0e}")),
                wc.1,
                wc.2,
                wc.3
            );
            if clear == js_clear && mx <= 1e-3 && lz.len() == rl.len() {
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
