//! Brush engine: capsule dabs between consecutive points, an S-curve hardness profile, an
//! optional colour mask, and integer (Q10) blending.

use crate::colour::{hsb, hsb_difference};
use crate::detail::DetailTarget;
use crate::image::{Image16, Plane16};
use crate::tone::ToneTarget;

/// One recorded brush point in image coordinates.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
    /// The dab is the segment from the previous point to this one.
    pub segment: bool,
    pub radius: i32,
    /// -100 to 100; 100 paints white.
    pub brightness: i32,
    /// 100 minus the colour tolerance; 0 disables the colour mask.
    pub inv_tolerance: i32,
    /// 0 to 100.
    pub hardness: i32,
    /// Copy: frame's structure in result's tone, see `tone.rs`. Off when missing.
    #[serde(default)]
    pub keep_tone: bool,
    /// Keep tone: take frame's tone too where it's darker than the result. Off when missing.
    #[serde(default)]
    pub clear_glows: bool,
    /// Preview points do not update the depth map and do not become the previous point.
    pub preview: bool,
}

/// Radial opacity profile `f(d/R)`, tabulated at `d²/R² = i/63`.
#[derive(Clone, Debug)]
pub struct Profile {
    pub hardness: i32,
    pub table: [f32; 64],
}

impl Profile {
    pub fn new(hardness: i32) -> Self {
        let h = hardness as f64;
        let scale = ((h * 0.9) / 30.0 + 0.1).min(1.0);
        let x0 = ((hardness - 30) as f64 / 70.0).max(0.0);
        let mut table = [0f32; 64];
        for (i, t) in table.iter_mut().enumerate() {
            *t = s_curve(i as f64 / 63.0, scale, x0, 1.5) as f32;
        }
        Self { hardness, table }
    }

    /// Q10 opacity for a squared distance `d2 < r2`.
    #[inline]
    fn lookup(&self, d2: f32, r2: f32) -> i32 {
        let t = d2 / r2 * 63.0;
        let i = t as i32;
        let frac = t - (t as i32) as f32;
        let v = if frac == 0.0 { self.table[i as usize] } else { (1.0 - frac).mul_add(self.table[i as usize], frac * self.table[i as usize + 1]) };
        (v * 1024.0) as i32
    }
}

/// S-shaped falloff of `r = sqrt(t)`: `scale` up to `x0`, `scale / (1 + ((1 - s)/s)^power)` beyond.
fn s_curve(t: f64, scale: f64, x0: f64, power: f64) -> f64 {
    let r = t.sqrt();
    if r <= x0 {
        return scale;
    }
    if r >= 1.0 {
        return 0.0;
    }
    let s = 1.0 - (r - x0) / (1.0 - x0);
    if s < 0.0 {
        return 0.0;
    }
    if s > 1.0 {
        return scale;
    }
    if s == 1.0 || s == 0.0 {
        return s * scale;
    }
    let e = (-((s / (1.0 - s)).ln() * power + 0.0)).exp();
    let d1 = 1.0 / (e + 1.0) / s;
    s * (scale * d1)
}

/// The capsule from the previous point to the current one.
#[derive(Clone, Copy, Debug)]
pub struct Dab {
    cur: (f32, f32),
    prev: (f32, f32),
    len: f32,
    dir: (f32, f32),
    single: bool,
    segment: bool,
    radius: i32,
    /// `x0, y0, x1, y1` (exclusive), clipped to the image.
    pub bbox: (i32, i32, i32, i32),
}

impl Dab {
    pub fn new(p: &Point, prev: &Point, w: usize, h: usize) -> Self {
        let (px, py) = if p.segment { (prev.x, prev.y) } else { (p.x, p.y) };
        let r = p.radius;
        let mut bbox = (p.x.min(px) - r, p.y.min(py) - r, p.x.max(px) + r, p.y.max(py) + r);
        if w > 0 && h > 0 {
            bbox.0 = bbox.0.max(0);
            bbox.1 = bbox.1.max(0);
            bbox.2 = bbox.2.min(w as i32);
            bbox.3 = bbox.3.min(h as i32);
            bbox.0 = bbox.0.min(bbox.2);
            bbox.1 = bbox.1.min(bbox.3);
        }
        let cur = (p.x as f32, p.y as f32);
        let prev = (px as f32, py as f32);
        let s0 = prev.0 - cur.0;
        let s1 = prev.1 - cur.1;
        let len = s0.mul_add(s0, s1 * s1).sqrt();
        let (dir, single) = if len > 1.0e-6 { ((-s1 / len, s0 / len), false) } else { ((0.0, 1.0), true) };
        Self { cur, prev, len, dir, single, segment: p.segment, radius: r, bbox }
    }

    /// Position relative to the capsule: `u` along it (positive beyond the far end), `v` across.
    #[inline]
    fn local(&self, x: i32, y: i32) -> (f32, f32) {
        let dx = x as f32 - self.cur.0;
        let dy = y as f32 - self.cur.1;
        if self.single {
            return (dx, dy);
        }
        let (c6, c2) = self.dir;
        (dx.mul_add(c2, -(c6 * dy)), dx.mul_add(c6, dy * c2))
    }

    /// Q10 coverage of this dab alone at `(x, y)`.
    fn coverage(&self, prof: &Profile, x: i32, y: i32) -> i32 {
        let rr = self.radius as f32 + -0.5;
        let r2 = rr * rr;
        let (mut u, v) = self.local(x, y);
        if v >= rr {
            return 0;
        }
        let v2 = v * v;
        if u > 0.0 {
            u = self.len - u;
        }
        let mut d2 = u.mul_add(u, v2);
        if rr < -u {
            d2 = f32::MAX;
        }
        if u >= 0.0 {
            d2 = v2;
        }
        if d2 >= r2 { 0 } else { prof.lookup(d2, r2) }
    }

    /// Q10 opacity at `(x, y)` minus what the previous dab (the circle around the previous point)
    /// already covered, so coverage along a stroke is the maximum of its dabs.
    pub fn opacity(&self, prof: &Profile, x: i32, y: i32) -> i32 {
        let a = self.coverage(prof, x, y);
        if a == 0 {
            return 0;
        }
        let rr = self.radius as f32 + -0.5;
        let r2 = rr * rr;
        let a0 = if self.segment {
            let ex = x as f32 - self.prev.0;
            let ey = y as f32 - self.prev.1;
            let e2 = ex * ex + ey * ey;
            if e2 < r2 { prof.lookup(e2, r2) } else { 0 }
        } else {
            0
        };
        if a0 >= a {
            return 0;
        }
        if a0 >= 1 { ((a - a0) << 10) / (1024 - a0) } else { a }
    }

    /// Inside the capsule of radius `rad` (used for sampling the main colour).
    fn contains(&self, x: i32, y: i32, rad: f32) -> bool {
        let (mut u, v) = self.local(x, y);
        if v >= rad {
            return false;
        }
        if u > 0.0 {
            u = self.len - u;
        }
        let mut d2 = v * v;
        if u < 0.0 {
            if rad < -u {
                return false;
            }
            d2 = u.mul_add(u, d2);
        }
        d2 != f32::MAX && d2.sqrt() < rad
    }

    /// Columns of row `y` to visit: the circle of radius `rad` for a single dot, the whole box
    /// for a segment.
    fn row_span(&self, y: i32, rad: f32) -> (i32, i32) {
        let (x0, _, x1, _) = self.bbox;
        if !self.single {
            return (x0, x1 - 1);
        }
        let r2 = rad * rad;
        let dy = y as f32 - self.cur.1;
        let dy2 = dy * dy;
        let half = if dy2 < r2 { (r2 - dy2).sqrt() } else { 0.0 };
        let (lo, hi) = (x0 as f32, (x1 - 1) as f32);
        let a = self.cur.0 - half;
        let b = half + self.cur.0;
        ((if a < lo { lo } else { a }) as i32, (if b > hi { hi } else { b }) as i32)
    }
}

/// Colour selection of one dab: Q10 weights over the dab's box.
pub struct ColourMask {
    x0: i32,
    y0: i32,
    w: usize,
    data: Vec<u16>,
}

impl ColourMask {
    #[inline]
    fn get(&self, x: i32, y: i32) -> i32 {
        self.data[(y - self.y0) as usize * self.w + (x - self.x0) as usize] as i32
    }
}

/// Pixels of `reference` whose colour is close to the mean colour around the dab centre.
pub fn colour_mask(reference: &Image16, dab: &Dab, p: &Point) -> ColourMask {
    let (x0, y0, x1, y1) = dab.bbox;
    let w = (x1 - x0).max(0) as usize;
    let mut data = vec![0u16; w * (y1 - y0).max(0) as usize];
    let rgb = |x: i32, y: i32| {
        let i = (y as usize * reference.w + x as usize) * 3;
        [reference.data[i] as i64, reference.data[i + 1] as i64, reference.data[i + 2] as i64]
    };

    let rad = (dab.radius as f32 / 20.0).max(1.0);
    let area = ((rad * rad * f32::from_bits(0x4049_0fdb) * 0.25 / 1000.0) as i32) as f32;
    let step = (area.sqrt() as i32).max(1);
    let (mut sum, mut n) = ([0i64; 3], 0i64);
    for y in (y0..y1).step_by(step as usize) {
        let (xs, xe) = dab.row_span(y, rad);
        for x in (xs..=xe).step_by(step as usize) {
            if dab.contains(x, y, rad) {
                let c = rgb(x, y);
                (0..3).for_each(|k| sum[k] += c[k]);
                n += 1;
            }
        }
    }
    let main = if n > 0 { hsb((sum[0] / n) as i32, (sum[1] / n) as i32, (sum[2] / n) as i32) } else { hsb(0, 0, 0) };

    let t = (100 - p.inv_tolerance) as f32 as f64 / 100.0;
    let thr = (t * t * 65535.0) as i32;
    let soft = (p.hardness + 10).wrapping_mul(thr) / 200;
    let range = thr - soft;
    for y in y0..y1 {
        let (xs, xe) = dab.row_span(y, dab.radius as f32);
        for x in xs..=xe {
            let c = rgb(x, y);
            let d = (hsb_difference(hsb(c[0] as i32, c[1] as i32, c[2] as i32), main) >> 10).min(0xffff);
            if d > thr {
                continue;
            }
            let e = d - soft;
            let m = if e > 0 { 1024 - (e << 10) / range } else { 1024 };
            data[(y - y0) as usize * w + (x - x0) as usize] = m as u16;
        }
    }
    ColourMask { x0, y0, w, data }
}

/// Replays the dabs of a stroke: keeps the previous point and the hardness profile.
#[derive(Default)]
pub struct Stroker {
    prev: Option<Point>,
    profile: Option<Profile>,
}

impl Stroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The box the next dab at `p` covers in a `w` by `h` image.
    pub fn bbox(&self, p: &Point, w: usize, h: usize) -> (i32, i32, i32, i32) {
        Dab::new(p, self.prev.as_ref().unwrap_or(p), w, h).bbox
    }

    /// Call `f(x, y, a)` for every pixel of the next dab with Q10 opacity `a > 0`; returns the
    /// dab's box. With a colour tolerance the mask is computed on `reference`, and dabs then add
    /// up instead of taking the stroke maximum.
    pub fn dab(&mut self, p: &Point, w: usize, h: usize, reference: Option<&Image16>, mut f: impl FnMut(i32, i32, i32)) -> (i32, i32, i32, i32) {
        if self.profile.as_ref().map(|q| q.hardness) != Some(p.hardness) {
            self.profile = Some(Profile::new(p.hardness));
        }
        let prof = self.profile.as_ref().unwrap();
        let dab = Dab::new(p, self.prev.as_ref().unwrap_or(p), w, h);
        let mask = reference.filter(|_| p.inv_tolerance != 0).map(|r| colour_mask(r, &dab, p));
        let (x0, y0, x1, y1) = dab.bbox;
        for y in y0..y1 {
            for x in x0..x1 {
                let a = match &mask {
                    Some(m) => (dab.coverage(prof, x, y) * m.get(x, y)) >> 10,
                    None => dab.opacity(prof, x, y),
                };
                if a > 0 {
                    f(x, y, a);
                }
            }
        }
        if !p.preview {
            self.prev = Some(*p);
        }
        dab.bbox
    }
}

/// Keep-tone values at or above this much lighter than the frame (16-bit, mean of the channels)
/// take a frame's tone in full with clear glows. Below they blend, so no edge forms.
const GLOW_RAMP: i32 = 96;

/// Move keep-tone target `t` to the frame's tone where the result's tone is lighter than the
/// frame's: `t - s` is the result's tone minus the frame's, see [`ToneTarget`].
#[inline]
fn clear_glow(t: &mut [i32], s: &[u16]) {
    let excess = t.iter().zip(s).map(|(&t, &s)| t - s as i32).sum::<i32>() / t.len() as i32;
    let w = (excess * 1024 / GLOW_RAMP).clamp(0, 1024);
    if w > 0 {
        t.iter_mut().zip(s).for_each(|(t, &s)| *t -= ((*t - s as i32) * w) >> 10);
    }
}

#[inline]
fn blend(d: u16, s: i32, a: i32) -> u16 {
    let (wd, ws) = ((1024 - a).max(0), a.min(1024));
    ((d as i32 * wd + s * ws) >> 10) as u16
}

#[inline]
fn blend_depth(d: u16, s: u16, a: i32) -> u16 {
    (((1024 - a) as u32 * d as u32 + a as u32 * s as u32) >> 10) as u16
}

/// Q10 gain of the brightness setting: `1 + 10 * (b/100)²` for `b ≥ 0`, `(100 + b)/100` below.
pub fn brightness_gain_q10(b: i32) -> i32 {
    let g = if b >= 0 {
        let t = (b as f64).abs() / 100.0;
        (t * t).mul_add(10.0, 1.0)
    } else {
        (b + 100) as f64 / 100.0
    };
    (g * 1024.0) as i32
}

/// One copy-from-source dab: `src` is the aligned source frame; the depth map, if given, is
/// blended toward the frame's depth code. Black source pixels (outside the frame) are never copied.
/// `tone` is target of a keep-tone point, prepared for this dab's box. `reference` is an
/// RGB image for the colour tolerance.
pub fn copy_from_source_dab(
    stroker: &mut Stroker,
    dst: &mut Image16,
    mut depth: Option<(&mut Plane16, u16)>,
    src: &Image16,
    tone: Option<&ToneTarget>,
    reference: Option<&Image16>,
    p: &Point,
) -> (i32, i32, i32, i32) {
    assert_eq!((dst.w, dst.h, dst.c), (src.w, src.h, src.c));
    let grid = p.keep_tone.then(|| tone.and_then(|t| t.grid(p.radius)).expect("keep-tone target prepared for the dab"));
    let gain = brightness_gain_q10(p.brightness);
    let (w, c) = (dst.w, dst.c);
    let mut s = vec![0i32; c];
    stroker.dab(p, dst.w, dst.h, reference, |x, y, a| {
        let i = (y as usize * w + x as usize) * c;
        if src.data[i..i + c].iter().all(|&v| v == 0) {
            return;
        }
        match grid {
            Some(g) => {
                s.iter_mut().zip(g.at(x as usize, y as usize, w)).for_each(|(o, &v)| *o = v as i32);
                if p.clear_glows {
                    clear_glow(&mut s, &src.data[i..i + c]);
                }
            }
            None => {
                s.iter_mut().zip(&src.data[i..i + c]).for_each(|(o, &v)| *o = v as i32);
                if gain != 1024 {
                    s.iter_mut().for_each(|v| *v = ((*v * gain) >> 10).min(65535));
                }
                if s.iter().all(|&v| v <= 0) {
                    return;
                }
                if p.brightness == 100 {
                    s.fill(65535);
                }
            }
        }
        for (d, &v) in dst.data[i..i + c].iter_mut().zip(&s) {
            *d = blend(*d, v, a);
        }
        if let Some((dm, code)) = depth.as_mut().filter(|_| !p.preview) {
            let j = y as usize * dm.w + x as usize;
            dm.data[j] = blend_depth(dm.data[j], *code, a);
        }
    })
}

/// One detail dab: paint toward `target`, prepared for this dab's box, which holds the source
/// frame's fine detail on the image as it was when the stroke began. The depth map moves toward the
/// frame's code as far as its detail was taken. Black source pixels (outside the frame) are skipped.
pub fn copy_detail_dab(
    stroker: &mut Stroker,
    dst: &mut Image16,
    mut depth: Option<(&mut Plane16, u16)>,
    src: &Image16,
    target: &DetailTarget,
    reference: Option<&Image16>,
    p: &Point,
) -> (i32, i32, i32, i32) {
    let (w, c) = (dst.w, dst.c);
    stroker.dab(p, dst.w, dst.h, reference, |x, y, a| {
        let i = (y as usize * w + x as usize) * c;
        if src.data[i..i + c].iter().all(|&v| v == 0) {
            return;
        }
        let (t, share) = target.at(x as usize, y as usize, w);
        for (d, &v) in dst.data[i..i + c].iter_mut().zip(t) {
            *d = blend(*d, v as i32, a);
        }
        if let Some((dm, code)) = depth.as_mut().filter(|_| !p.preview) {
            let j = y as usize * dm.w + x as usize;
            dm.data[j] = blend_depth(dm.data[j], *code, (a as f32 * share) as i32);
        }
    })
}

/// One erase dab: blend back toward the unretouched image and depth map.
pub fn erase_dab(
    stroker: &mut Stroker,
    dst: &mut Image16,
    mut depth: Option<(&mut Plane16, &Plane16)>,
    original: &Image16,
    reference: Option<&Image16>,
    p: &Point,
) -> (i32, i32, i32, i32) {
    let (w, c) = (dst.w, dst.c);
    stroker.dab(p, dst.w, dst.h, reference, |x, y, a| {
        let i = (y as usize * w + x as usize) * c;
        for ch in i..i + c {
            dst.data[ch] = blend(dst.data[ch], original.data[ch] as i32, a);
        }
        if let Some((dm, orig)) = depth.as_mut().filter(|_| !p.preview) {
            let j = y as usize * dm.w + x as usize;
            dm.data[j] = blend_depth(dm.data[j], orig.data[j], a);
        }
    })
}

/// One clone dab: paint `src` shifted by `offset`; source positions outside the image are skipped
/// and the depth map is left alone.
pub fn clone_dab(
    stroker: &mut Stroker,
    dst: &mut Image16,
    src: &Image16,
    offset: (i32, i32),
    reference: Option<&Image16>,
    p: &Point,
) -> (i32, i32, i32, i32) {
    let (w, h, c) = (dst.w, dst.h, dst.c);
    stroker.dab(p, w, h, reference, |x, y, a| {
        let (sx, sy) = (x + offset.0, y + offset.1);
        if sx < 0 || sy < 0 || sx >= src.w as i32 || sy >= src.h as i32 {
            return;
        }
        let i = (y as usize * w + x as usize) * c;
        let j = (sy as usize * src.w + sx as usize) * c;
        for ch in 0..c {
            dst.data[i + ch] = blend(dst.data[i + ch], src.data[j + ch] as i32, a);
        }
    })
}

/// Replay copy-from-source points onto `dst`. A color tolerance and keep tone work on `dst` as it
/// was before the first point.
pub fn copy_from_source(dst: &mut Image16, mut depth: Option<(&mut Plane16, u16)>, src: &Image16, points: &[Point]) {
    let before = points.iter().any(|p| p.inv_tolerance != 0 || p.keep_tone).then(|| dst.clone());
    let reference = before.as_ref().filter(|_| points.iter().any(|p| p.inv_tolerance != 0));
    let mut tone = ToneTarget::new();
    let mut stroker = Stroker::new();
    for p in points {
        if let Some(b) = before.as_ref().filter(|_| p.keep_tone) {
            tone.prepare(b, src, p.radius, stroker.bbox(p, dst.w, dst.h));
        }
        let d = depth.as_mut().map(|(m, c)| (&mut **m, *c));
        copy_from_source_dab(&mut stroker, dst, d, src, Some(&tone), reference, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: i32, segment: bool, hardness: i32) -> Point {
        Point { x, y: 50, segment, radius: 10, brightness: 0, inv_tolerance: 0, hardness, keep_tone: false, clear_glows: false, preview: false }
    }

    #[test]
    fn profile_shape() {
        assert_eq!(Profile::new(50).table[0], 1.0);
        assert!((Profile::new(0).table[0] - 0.1).abs() < 1e-6);
        assert!(Profile::new(100).table[62] > 0.99);
        let p = Profile::new(50);
        assert!(p.table.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn single_dab_is_a_disc() {
        let p = point(50, false, 100);
        let d = Dab::new(&p, &p, 100, 100);
        let prof = Profile::new(100);
        assert_eq!(d.opacity(&prof, 50, 50), 1024);
        assert_eq!(d.opacity(&prof, 59, 50), d.opacity(&prof, 50, 59));
        assert!(d.opacity(&prof, 59, 50) > 0);
        assert_eq!(d.opacity(&prof, 60, 50), 0);
    }

    #[test]
    fn segment_does_not_build_up_over_the_previous_dab() {
        let (p0, p1) = (point(50, false, 50), point(54, true, 50));
        let prof = Profile::new(50);
        let (d0, d1) = (Dab::new(&p0, &p0, 100, 100), Dab::new(&p1, &p0, 100, 100));
        assert_eq!(d1.opacity(&prof, 50, 50), 0);
        let (a0, a1) = (d0.opacity(&prof, 58, 50), d1.opacity(&prof, 58, 50));
        let raw = Dab::new(&point(54, false, 50), &p0, 100, 100).opacity(&prof, 58, 50);
        let total = a0 + a1 - a0 * a1 / 1024;
        assert!((total - raw).abs() <= 2, "{a0} {a1} {raw}");
    }

    #[test]
    fn brightness_gain() {
        assert_eq!(brightness_gain_q10(0), 1024);
        assert_eq!(brightness_gain_q10(10), 1126);
        assert_eq!(brightness_gain_q10(-50), 512);
    }

    #[test]
    fn colour_tolerance_protects_other_colours() {
        let (w, h) = (100, 60);
        let mut reference = Image16::new(w, h, 3);
        for y in 0..h {
            for x in 0..w {
                let c = if x < 50 { [40000, 30000, 10000] } else { [8000, 12000, 40000] };
                reference.data[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&c);
            }
        }
        let p = Point {
            x: 40,
            y: 30,
            segment: false,
            radius: 20,
            brightness: 0,
            inv_tolerance: 70,
            hardness: 50,
            keep_tone: false,
            clear_glows: false,
            preview: false,
        };
        let d = Dab::new(&p, &p, w, h);
        let m = colour_mask(&reference, &d, &p);
        assert_eq!(m.get(40, 30), 1024);
        assert_eq!(m.get(45, 30), 1024);
        assert_eq!(m.get(55, 30), 0);
    }

    #[test]
    fn clear_glows_takes_only_a_darker_frame_tone() {
        let (w, h) = (80, 100);
        let flat = |v: u16| {
            let mut i = Image16::new(w, h, 3);
            i.data.fill(v);
            i
        };
        let paint = |src: &Image16, clear_glows: bool| {
            let mut dst = flat(30000);
            let pts: Vec<Point> = (20..60)
                .step_by(4)
                .enumerate()
                .map(|(k, x)| Point { x, segment: k > 0, radius: 12, hardness: 100, keep_tone: true, clear_glows, ..point(x, false, 100) })
                .collect();
            copy_from_source(&mut dst, None, src, &pts);
            dst.data[(50 * w + 40) * 3] as i32
        };
        let (dark, light) = (flat(20000), flat(40000));
        assert!((paint(&dark, false) - 30000).abs() < 100, "keep tone keeps the result's tone");
        assert!((paint(&dark, true) - 20000).abs() < 100, "the darker frame's tone is taken");
        assert_eq!(paint(&light, true), paint(&light, false), "a lighter frame changes nothing more");
    }

    #[test]
    fn clone_copies_shifted_pixels() {
        let (w, h) = (64, 64);
        let mut src = Image16::new(w, h, 3);
        for (i, v) in src.data.iter_mut().enumerate() {
            *v = (i % 60000) as u16;
        }
        let mut dst = Image16::new(w, h, 3);
        let p = Point {
            x: 20,
            y: 20,
            segment: false,
            radius: 6,
            brightness: 100,
            inv_tolerance: 0,
            hardness: 100,
            keep_tone: false,
            clear_glows: false,
            preview: false,
        };
        clone_dab(&mut Stroker::new(), &mut dst, &src, (10, 5), None, &p);
        let at = |img: &Image16, x: usize, y: usize| img.data[(y * w + x) * 3];
        assert_eq!(at(&dst, 20, 20), at(&src, 30, 25));
        assert_eq!(at(&dst, 0, 0), 0);
    }
}
