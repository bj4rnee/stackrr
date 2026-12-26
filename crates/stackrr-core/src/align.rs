//! Frame alignment and warping.
//!
//! Every frame's reduced gray image is matched against its predecessor with a coarse-to-fine
//! grid search over shift, scale and rotation on a 2x2 box pyramid. The cost of a candidate is
//! the standard deviation of `cur - ref∘T` over a sparse sample grid, so a constant brightness
//! offset does not matter; a brightness ratio is measured separately. The arithmetic is plain
//! `f32` with fixed fused multiply-adds and integer sampling, so the search is deterministic.

use crate::image::{Image, Plane16};
use crate::pyramid::{estimate_levels, fast_down_by2};
use crate::resample::Kernel;
use rayon::prelude::*;

/// Maps canvas (reference) coordinates to frame coordinates:
/// `p_frame = R(-rotation) * diag(mag) * (p_canvas - src) + dst`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Transform {
    pub src: [f32; 2],
    pub dst: [f32; 2],
    /// Degrees.
    pub rotation: f32,
    pub mag: [f32; 2],
    /// Multiplier that brings the frame to the reference brightness.
    pub brightness: f32,
}

const NEG_PI: f32 = f32::from_bits(0xc049_0fdb);
const BIG: f32 = 1_000_000.0;

impl Transform {
    pub fn identity_at(cx: f32, cy: f32) -> Self {
        Self { src: [cx, cy], dst: [cx, cy], rotation: 0.0, mag: [1.0, 1.0], brightness: 1.0 }
    }

    pub fn zero() -> Self {
        Self::identity_at(0.0, 0.0)
    }

    pub fn is_identity(&self) -> bool {
        self.rotation == 0.0 && self.mag == [1.0, 1.0] && self.src == self.dst
    }

    /// Whether warping by it can work: finite numbers and a positive scale. Alignment only makes such
    /// transforms, a project or transforms file from elsewhere may hold any.
    pub fn is_usable(&self) -> bool {
        let numbers = [self.src[0], self.src[1], self.dst[0], self.dst[1], self.rotation, self.mag[0], self.mag[1], self.brightness];
        numbers.iter().all(|v| v.is_finite()) && self.mag[0] > 0.0 && self.mag[1] > 0.0
    }

    fn angle(&self) -> f32 {
        self.rotation * NEG_PI / 180.0
    }

    /// `self <- o ∘ self`: first apply `self`, then `o`.
    pub fn compose(&mut self, o: &Transform, with_brightness: bool) {
        let dx = self.dst[0] - o.src[0];
        let dy = self.dst[1] - o.src[1];
        let (sn, cs) = o.angle().sin_cos();
        let x = (o.mag[0] * -sn) * dy;
        let x = (o.mag[0] * cs).mul_add(dx, x);
        let y = (o.mag[1] * cs) * dy;
        let y = (o.mag[1] * sn).mul_add(dx, y);
        self.mag[1] *= o.mag[1];
        self.dst = [o.dst[0] + x, o.dst[1] + y];
        self.rotation += o.rotation;
        self.mag[0] *= o.mag[0];
        if with_brightness {
            self.brightness *= o.brightness;
        }
    }

    /// The same transform for images resized by `f`.
    pub fn scaled(&self, f: f32) -> Self {
        let mut p = *self;
        p.src = [self.src[0] * f, self.src[1] * f];
        p.dst = [self.dst[0] * f, self.dst[1] * f];
        p
    }

    pub fn mapping(&self) -> Mapping {
        Mapping::new(self)
    }
}

/// Precomputed coefficients of a [`Transform`].
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    fsn_x: f32,
    fsn_y: f32,
    fsn_bx: f32,
    fsn_by: f32,
    fcs_x: f32,
    fcs_y: f32,
    fcs_bx: f32,
    fcs_by: f32,
    fcx: f32,
    fcy: f32,
    dest_cx: f32,
    dest_cy: f32,
}

impl Mapping {
    pub fn new(p: &Transform) -> Self {
        let (sn, cs) = p.angle().sin_cos();
        let (bx_s, bx_c) = if p.mag[0] == 0.0 { (BIG, BIG) } else { (sn / p.mag[0], cs / p.mag[0]) };
        let (by_s, by_c) = if p.mag[1] == 0.0 { (BIG, BIG) } else { (sn / p.mag[1], cs / p.mag[1]) };
        Self {
            fsn_x: p.mag[0] * sn,
            fsn_y: p.mag[1] * sn,
            fsn_bx: bx_s,
            fsn_by: by_s,
            fcs_x: p.mag[0] * cs,
            fcs_y: p.mag[1] * cs,
            fcs_bx: bx_c,
            fcs_by: by_c,
            fcx: p.src[0],
            fcy: p.src[1],
            dest_cx: p.dst[0],
            dest_cy: p.dst[1],
        }
    }

    /// Canvas to frame.
    #[inline]
    pub fn forward(&self, x: f32, y: f32) -> (f32, f32) {
        let cx = x - self.fcx;
        let cy = y - self.fcy;
        let tx = -(self.fsn_x * cy);
        let tx = cx.mul_add(self.fcs_x, tx);
        let ty = cy * self.fcs_y;
        let ty = cx.mul_add(self.fsn_y, ty);
        (self.dest_cx + tx, self.dest_cy + ty)
    }

    /// Frame to canvas.
    #[inline]
    pub fn inverse(&self, x: f32, y: f32) -> (f32, f32) {
        let dx = x - self.dest_cx;
        let dy = y - self.dest_cy;
        let sy = (-dx).mul_add(self.fsn_bx, dy * self.fcs_by) + self.fcy;
        let sx = dx.mul_add(self.fcs_bx, dy * self.fsn_by) + self.fcx;
        (sx, sy)
    }
}

/// Search limits between consecutive frames.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Limits {
    /// Horizontal shift, % of the larger image side.
    pub horizontal: f64,
    /// Vertical shift, % of the larger image side.
    pub vertical: f64,
    /// Degrees.
    pub rotation: f64,
    /// Magnification, %.
    pub scale: f64,
    pub brightness: bool,
}

impl Limits {
    pub fn gui_default() -> Self {
        Self { horizontal: 3.0, vertical: 3.0, rotation: 0.0, scale: 5.0, brightness: true }
    }

    pub fn cli_default() -> Self {
        Self { horizontal: 5.0, vertical: 5.0, rotation: 0.0, scale: 3.0, brightness: true }
    }

    pub fn none() -> Self {
        Self { horizontal: 0.0, vertical: 0.0, rotation: 0.0, scale: 0.0, brightness: false }
    }

    pub fn is_none(&self) -> bool {
        self.horizontal == 0.0 && self.vertical == 0.0 && self.rotation == 0.0 && self.scale == 0.0 && !self.brightness
    }
}

/// limits: reference app's plus rotation up to 1°. Handheld brackets turn and frames that stay rotated against their neighbors give doubled
/// hairs and halos. Scale up to 10 %: lenses focused by their ring change magnification by more
/// than the 8 % the reference app's 5 % reach.
impl Default for Limits {
    fn default() -> Self {
        Self { rotation: 1.0, scale: 10.0, ..Self::gui_default() }
    }
}

/// Integer rectangle, `x1,y1` inclusive, `x2,y2` exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

impl Rect {
    pub fn full(w: usize, h: usize) -> Self {
        Self { x1: 0, y1: 0, x2: w as i32, y2: h as i32 }
    }

    pub fn is_valid(&self) -> bool {
        self.x2 > self.x1 && self.y2 > self.y1
    }

    pub fn width(&self) -> i32 {
        self.x2 - self.x1
    }

    pub fn height(&self) -> i32 {
        self.y2 - self.y1
    }

    pub fn scaled(&self, f: f64) -> Rect {
        Rect { x1: (self.x1 as f64 * f) as i32, y1: (self.y1 as f64 * f) as i32, x2: (self.x2 as f64 * f) as i32, y2: (self.y2 as f64 * f) as i32 }
    }

    /// The part inside a `w x h` image as `(x1, y1, x2, y2)`, `None` if empty.
    pub fn clip(&self, w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
        let (x1, y1) = (self.x1.max(0) as usize, self.y1.max(0) as usize);
        let (x2, y2) = ((self.x2.max(0) as usize).min(w), (self.y2.max(0) as usize).min(h));
        (x2 > x1 && y2 > y1).then_some((x1, y1, x2, y2))
    }

    fn clamp_to(&mut self, w: usize, h: usize) {
        let (w, h) = (w as i32, h as i32);
        if w >= 1 && h >= 1 {
            self.x1 = self.x1.max(0);
            self.y1 = self.y1.max(0);
            self.x2 = self.x2.min(w);
            self.y2 = self.y2.min(h);
            self.x1 = self.x1.min(self.x2);
            self.y1 = self.y1.min(self.y2);
        }
    }
}

#[derive(Clone, Debug)]
pub struct AlignConfig {
    pub limits: Limits,
    /// Detection rectangle as fractions of the frame.
    pub rect: [f64; 4],
    /// Grid half-size per dimension (up to `2n + 1` samples).
    pub n: i32,
    /// Sample points per candidate.
    pub max_points: i32,
    /// Align every frame to the first one instead of to its predecessor.
    pub align_to_first: bool,
    /// At full detection resolution, refine the transform continuously instead of searching the
    /// grid. The grid search stays the fallback.
    pub refine: bool,
}

impl AlignConfig {
    pub fn new(limits: Limits) -> Self {
        Self { limits, rect: [0.1, 0.1, 0.9, 0.9], n: 3, max_points: 10000, align_to_first: false, refine: false }
    }
}

/// Work done by the search, for comparisons independent of the machine's speed.
#[derive(Clone, Copy, Debug, Default)]
pub struct SearchWork {
    /// Candidate transforms times sample points of the grid search.
    pub grid: u64,
    /// Sample points times iterations of the refinement.
    pub refine: u64,
}

/// Picture part of a frame, in pixels of the frame or a scaled copy (detection gray, pyramid
/// level). Samples outside count as outside the frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

impl Bounds {
    /// The whole `w x h` frame.
    pub fn full(w: usize, h: usize) -> Self {
        Self { x1: 0.0, y1: 0.0, x2: w as f32, y2: h as f32 }
    }

    /// `area` of the full frame on a copy scaled by `f`, whole `w x h` copy without one.
    pub fn of(area: Option<Rect>, f: f32, w: usize, h: usize) -> Self {
        match area {
            Some(r) => Self { x1: r.x1 as f32 * f, y1: r.y1 as f32 * f, x2: r.x2 as f32 * f, y2: r.y2 as f32 * f },
            None => Self::full(w, h),
        }
    }
}

pub struct Aligner {
    cfg: AlignConfig,
    ref_pyr: Vec<Plane16>,
    acc: Transform,
    b_first: f32,
    b_prev: f32,
    /// Accumulated transform per frame at detection scale.
    pub results: Vec<Transform>,
    /// Frame-to-reference transform per frame.
    pub relative: Vec<Transform>,
    /// Largest brightness deviation, reported only from 0.15 on.
    pub max_brightness_deviation: f32,
    mag_hist: [f32; 2],
    /// First frame whose magnification breaks the trend of its neighbors.
    pub abnormal_magnification: Option<usize>,
    /// Area covered by all frames so far, canvas coordinates at detection scale.
    pub valid: Rect,
    /// Picture area of every frame at detection scale, `None` for the whole frame.
    pub area: Option<Bounds>,
    pub work: SearchWork,
}

impl Aligner {
    pub fn new(cfg: AlignConfig) -> Self {
        Self {
            cfg,
            ref_pyr: Vec::new(),
            acc: Transform::zero(),
            b_first: 0.0,
            b_prev: 0.0,
            results: Vec::new(),
            relative: Vec::new(),
            max_brightness_deviation: 0.0,
            mag_hist: [0.0, 0.0],
            abnormal_magnification: None,
            valid: Rect { x1: 0, y1: 0, x2: 0, y2: 0 },
            area: None,
            work: SearchWork::default(),
        }
    }

    /// Detect the next frame's transform from its reduced gray image. Returns the accumulated
    /// transform at detection scale.
    pub fn add_frame(&mut self, gray: &Plane16) -> Transform {
        if self.cfg.limits.is_none() {
            let p = Transform::zero();
            self.results.push(p);
            self.relative.push(p);
            return p;
        }
        let (w, h) = (gray.w, gray.h);
        if self.ref_pyr.is_empty() {
            self.ref_pyr = vec![gray.clone()];
            self.acc = Transform::identity_at(w as f32 * 0.5, h as f32 * 0.5);
            self.check_magnification(self.acc.mag[0]);
            self.update_valid(w, h);
            self.results.push(self.acc);
            self.relative.push(self.acc);
            return self.acc;
        }
        if self.ref_pyr.len() == 1 {
            let n = estimate_levels(self.ref_pyr[0].w, self.ref_pyr[0].h, 2.0, 32, 0);
            extend_pyramid(&mut self.ref_pyr, n);
        }
        let mut cur_pyr = vec![gray.clone()];
        extend_pyramid(&mut cur_pyr, self.ref_pyr.len());

        let rf = &self.cfg.rect;
        let (wd, hd) = (w as f64, h as f64);
        let r0 = [(rf[0] * wd) as i32, (rf[1] * hd) as i32, (rf[2] * wd).ceil() as i32, (rf[3] * hd).ceil() as i32];
        let rect = transform_rect(&self.acc.mapping(), r0);

        let rel = self.detect_pyramid(&cur_pyr, rect);
        if self.cfg.align_to_first {
            self.acc = rel;
        } else {
            self.acc.compose(&rel, false);
        }
        self.acc.brightness = rel.brightness;

        let dev = (self.acc.brightness - 1.0).abs();
        let m = if dev < self.max_brightness_deviation { self.max_brightness_deviation } else { dev };
        self.max_brightness_deviation = if (m as f64) < 0.15 { 0.0 } else { m };
        self.check_magnification(self.acc.mag[0]);

        if !self.cfg.align_to_first {
            self.ref_pyr = cur_pyr;
        }
        self.update_valid(w, h);
        self.results.push(self.acc);
        self.relative.push(rel);
        self.acc
    }

    /// Use a known accumulated transform for the next frame, with the same bookkeeping as
    /// [`Aligner::add_frame`].
    pub fn add_known(&mut self, acc: Transform, w: usize, h: usize) -> Transform {
        self.acc = acc;
        self.update_valid(w, h);
        self.results.push(acc);
        self.relative.push(acc);
        acc
    }

    /// Shrink valid area to the canvas part the current frame's picture covers. Rotated frames add
    /// the inner box of their corners.
    fn update_valid(&mut self, w: usize, h: usize) {
        let d = self.acc.mapping();
        let b = self.area.unwrap_or(Bounds::full(w, h));
        let (tl, tr, bl, br) = (d.inverse(b.x1, b.y1), d.inverse(b.x2, b.y1), d.inverse(b.x1, b.y2), d.inverse(b.x2, b.y2));
        let (x1, y1) = (tl.0.max(bl.0), tl.1.max(tr.1));
        let (x2, y2) = (tr.0.min(br.0), bl.1.min(br.1));
        let (cx1, cy1, fx2, fy2) = (x1.ceil() as i32, y1.ceil() as i32, x2.floor() as i32, y2.floor() as i32);
        let v = &mut self.valid;
        if !v.is_valid() {
            *v = Rect::full(w, h);
        }
        if fx2 > cx1 && fy2 > cy1 {
            v.x1 = v.x1.max(cx1);
            v.y1 = v.y1.max(cy1);
            v.x2 = v.x2.min(fx2);
            v.y2 = v.y2.min(fy2);
            v.x1 = v.x1.min(v.x2);
            v.y1 = v.y1.min(v.y2);
        }
    }

    /// Area covered by all frames at full resolution (`1/s` times the detection-scale area).
    pub fn valid_rect_full(&self, s: f32) -> Option<Rect> {
        self.valid.is_valid().then(|| self.valid.scaled((1.0f32 / s) as f64))
    }

    fn check_magnification(&mut self, m: f32) {
        let [m2, m1] = self.mag_hist;
        if m2 != 0.0 && m1 != 0.0 {
            let hi = if m2 < m { m } else { m2 } as f64;
            let lo = if m < m2 { m } else { m2 } as f64;
            let mid = m1 as f64;
            let d = (mid - lo).min(hi - mid);
            if d < 0.0 && ((hi + lo) * 0.5 - mid).abs() > 0.005 && self.abnormal_magnification.is_none() {
                self.abnormal_magnification = self.results.len().checked_sub(1);
            }
        }
        self.mag_hist = [m1, m];
    }

    fn detect_pyramid(&mut self, cur: &[Plane16], mut rect: Rect) -> Transform {
        let r0 = &self.ref_pyr[0];
        rect.clamp_to(r0.w, r0.h);
        let lim = &self.cfg.limits;
        let (b_prev, b_cur) = if lim.brightness {
            let b_cur = total_brightness(&cur[0], Some(rect));
            if self.b_first == 0.0 {
                let b = total_brightness(r0, Some(rect));
                self.b_first = b;
                self.b_prev = b;
            }
            (self.b_prev, b_cur)
        } else {
            self.b_first = 1.0;
            self.b_prev = 1.0;
            (1.0, 1.0)
        };
        let limits = [lim.horizontal as f32 / 100.0, lim.vertical as f32 / 100.0, lim.scale as f32 / 100.0, lim.rotation as f32];
        let mut out = align_pyramid(cur, &self.ref_pyr, limits, b_prev / b_cur, &self.cfg, rect, &mut self.work);
        if lim.brightness {
            out.brightness = if b_cur > f32::EPSILON { self.b_first / b_cur } else { 1.0 };
            if !self.cfg.align_to_first {
                self.b_prev = b_cur;
            }
        } else {
            out.brightness = 1.0;
        }
        out
    }
}

fn extend_pyramid(p: &mut Vec<Plane16>, levels: usize) {
    while p.len() < levels {
        let next = fast_down_by2(p.last().unwrap());
        p.push(next);
    }
}

/// Transformed rectangle, rounded inwards. Rotated rectangles use the inner bounding box of
/// the transformed corners.
fn transform_rect(d: &Mapping, r: [i32; 4]) -> Rect {
    let (x1, y1) = d.forward(r[0] as f32, r[1] as f32);
    let (x2, y2) = d.forward(r[2] as f32, r[3] as f32);
    let (x3, y3) = d.forward(r[2] as f32, r[1] as f32);
    if y1 != y3 {
        let (x4, y4) = d.forward(r[0] as f32, r[3] as f32);
        let xs1 = x1.max(x4);
        let xs2 = x2.min(x3);
        let ys1 = y1.max(y3);
        let ys2 = y2.min(y4);
        return Rect { x1: xs1.ceil() as i32, y1: ys1.ceil() as i32, x2: xs2.floor() as i32, y2: ys2.floor() as i32 };
    }
    Rect { x1: x1.ceil() as i32, y1: y1.ceil() as i32, x2: x2.floor() as i32, y2: y2.floor() as i32 }
}

fn align_pyramid(
    cur: &[Plane16],
    refp: &[Plane16],
    limits: [f32; 4],
    bratio: f32,
    cfg: &AlignConfig,
    rect: Rect,
    work: &mut SearchWork,
) -> Transform {
    let (w0, h0) = (cur[0].w as f32, cur[0].h as f32);
    let mut start = Transform::identity_at(w0 * 0.5, h0 * 0.5);
    let levels = cur.len().min(refp.len());
    let free = limits.map(|l| l > 0.0);
    let mut lim = limits;
    for l in (0..levels).rev() {
        let f = (-(l as f32)).exp2();
        start = start.scaled(f);
        let rl = rect.scaled(f as f64);
        let refined = if cfg.refine && l == 0 { refine_layer(&cur[l], &refp[l], bratio, rl, start, free, &mut work.refine) } else { None };
        let res = match refined {
            Some(r) => r,
            None => align_one_layer(&cur[l], &refp[l], &mut lim, bratio, cfg.n, cfg.max_points, rl, start, f, &mut work.grid),
        };
        start = res;
        start.src = [res.src[0] / f, res.src[1] / f];
        start.dst = [res.dst[0] / f, res.dst[1] / f];
    }
    start
}

/// Candidate grid around a start transform.
#[derive(Clone, Copy, Debug)]
struct Variations {
    start: Transform,
    /// Samples per dimension: shift x, shift y, scale, rotation.
    n: [i32; 4],
    dist: [f32; 4],
    max_radius: f32,
}

impl Variations {
    fn new(start: Transform, lim: &[f32; 4], prec: f32, radius: f32, n: i32) -> Self {
        let s8 = prec / radius;
        let s9 = s8 * 0.5;
        let rot_prec = ((1.0f64 / radius as f64).asin() * prec as f64 * 180.0 / std::f64::consts::PI) as f32;
        let nmax = 2 * n + 1;
        let dim = |l: f32, q: f32| -> (i32, f32) {
            let k = (l / q) as i32;
            let m = (k.wrapping_mul(2) | 1).min(nmax);
            let d = if m - 1 == 0 { 0.0 } else { (l + l) / (m - 1) as f32 };
            (m, d)
        };
        let (n0, d0) = dim(lim[0], s9);
        let (n1, d1) = dim(lim[1], s9);
        let (n2, d2) = dim(lim[2], s8);
        let (n3, d3) = dim(lim[3], rot_prec);
        Self { start, n: [n0, n1, n2, n3], dist: [d0, d1, d2, d3], max_radius: radius }
    }

    fn total(&self) -> i32 {
        self.n[0] * self.n[1] * self.n[2] * self.n[3]
    }

    fn indices(&self, idx: i32) -> [i32; 4] {
        let a = idx / self.n[0];
        let b = a / self.n[1];
        let c = b / self.n[2];
        [idx - a * self.n[0], a - b * self.n[1], b - c * self.n[2], c - (c / self.n[3]) * self.n[3]]
    }

    fn params(&self, idx: i32) -> Transform {
        let k = self.indices(idx);
        let half = |m: i32| (1 - m) as f32 * 0.5;
        let off = |d: usize| (half(self.n[d]) + k[d] as f32) * self.dist[d];
        let s = &self.start;
        let mag = off(2) + s.mag[0];
        let rot = off(3) + s.rotation;
        let ox = off(0) * self.max_radius;
        let oy = off(1) * self.max_radius;
        Transform { src: s.src, dst: [2.0f32.mul_add(ox, s.dst[0]), 2.0f32.mul_add(oy, s.dst[1])], rotation: rot, mag: [mag, mag], brightness: 1.0 }
    }
}

#[allow(clippy::too_many_arguments)]
fn align_one_layer(
    cur: &Plane16,
    refl: &Plane16,
    lim: &mut [f32; 4],
    bratio: f32,
    n: i32,
    max_points: i32,
    rect: Rect,
    init: Transform,
    f: f32,
    work: &mut u64,
) -> Transform {
    let prec = if f == 1.0 { 0.2f32 } else { 0.5 };
    let radius = ((cur.w.max(cur.h) as i32) / 2) as f32;
    let mut cur_p = init;
    loop {
        let var = Variations::new(cur_p, lim, prec, radius, n);
        if var.total() <= 1 {
            return cur_p;
        }
        cur_p = best_candidate(cur, refl, bratio, &var, max_points, rect, work);
        for (d, l) in lim.iter_mut().enumerate() {
            if var.n[d] >= 2 {
                let h = *l * 0.5;
                *l = if var.dist[d] < h { var.dist[d] } else { h };
            }
        }
    }
}

fn best_candidate(cur: &Plane16, refl: &Plane16, bratio: f32, var: &Variations, max_points: i32, rect: Rect, work: &mut u64) -> Transform {
    let total = var.total();
    let cands: Vec<Mapping> = (0..total).map(|i| var.params(i).mapping()).collect();

    let mut r = rect;
    if !r.is_valid() {
        r = Rect::full(refl.w, refl.h);
    }
    r.clamp_to(cur.w, cur.h);
    r.clamp_to(refl.w, refl.h);
    let area = (r.y2 - r.y1) * (r.x2 - r.x1);
    let d0 = area as f64 / max_points as f64;
    let stepx = d0.sqrt().max(1.0) as i32;
    let stepy = (d0 / stepx as f64).max(1.0) as i32;
    let bf = (bratio * 1024.0) as i32;

    let (rw, rh) = (refl.w as i32, refl.h as i32);
    let (wf, hf) = (rw as f32, rh as f32);
    let (wm, hm) = ((rw - 1) as f32, (rh - 1) as f32);
    let (wc, hc) = (wf + -1.001f32, hf + -1.001f32);

    let rows: Vec<i32> = (r.y1..r.y2).step_by(stepy.max(1) as usize).collect();
    *work += (rows.len() * ((r.x2 - r.x1 + stepx - 1) / stepx) as usize * cands.len()) as u64;
    let partial: Vec<Vec<(u32, i64, i64)>> = rows
        .par_iter()
        .map(|&y| {
            let mut acc = vec![(0u32, 0i64, 0i64); cands.len()];
            let row = cur.row(y as usize);
            let yf = y as f32;
            let mut x = r.x1;
            while x < r.x2 {
                let v = (row[x as usize] as i32 * bf) >> 10;
                let xf = x as f32;
                for (c, a) in cands.iter().zip(acc.iter_mut()) {
                    let (sx, sy) = c.inverse(xf, yf);
                    if sy.is_nan() || sx.is_nan() || sy < 0.0 || sx < 0.0 || sy >= hf || sx >= wf {
                        continue;
                    }
                    let sx = if sx >= wm { wc } else { sx };
                    let sy = if sy >= hm { hc } else { sy };
                    let ix = sx as i32;
                    let iy = sy as i32;
                    let dx = ((sx - ix as f32) * 256.0) as u32;
                    let dy = ((sy - iy as f32) * 256.0) as u32;
                    let r0 = refl.row(iy as usize);
                    let t0 = r0[ix as usize] as u32 * (256 - dx) + r0[ix as usize + 1] as u32 * dx;
                    let mut s = t0 * (256 - dy);
                    if dy != 0 {
                        let r1 = refl.row(iy as usize + 1);
                        let t1 = r1[ix as usize] as u32 * (256 - dx) + r1[ix as usize + 1] as u32 * dx;
                        s += t1 * dy;
                    }
                    let diff = v - (s >> 16) as i32;
                    a.0 += 1;
                    a.1 += diff as i64;
                    a.2 += diff as i64 * diff as i64;
                }
                x += stepx;
            }
            acc
        })
        .collect();

    let mut best = 0usize;
    let mut best_cost = f32::MAX;
    for i in 0..cands.len() {
        let (mut cnt, mut sum, mut sq) = (0u64, 0i64, 0i64);
        for p in &partial {
            cnt += p[i].0 as u64;
            sum += p[i].1;
            sq += p[i].2;
        }
        let np = cnt as f32;
        let (m2, den) = if np <= 1.0 { (sq as f64, 1.0) } else { (sq as f64 / np as f64, np as f64) };
        let m1 = (sum as f64 / den) as f32;
        let cost = (-m1).mul_add(m1, m2 as f32).sqrt();
        if cost < best_cost && np > 0.0 {
            best_cost = cost;
            best = i;
        }
    }
    var.params(best as i32)
}

/// Sample points of the refinement.
const REFINE_POINTS: f64 = 200_000.0;

/// How far the refinement may move the frame from the coarser level's estimate, pixels.
const REFINE_REACH: f32 = 8.0;

/// Gauss-Newton refinement on one level: minimizes the grid search's cost (the squared difference
/// up to a constant offset) continuously, for shift, scale and rotation where `free`. `None` if the
/// cost does not drop or the frame would move more than [`REFINE_REACH`].
fn refine_layer(cur: &Plane16, refl: &Plane16, bratio: f32, rect: Rect, init: Transform, free: [bool; 4], work: &mut u64) -> Option<Transform> {
    let mut r = rect;
    if !r.is_valid() {
        r = Rect::full(refl.w, refl.h);
    }
    r.clamp_to(cur.w, cur.h);
    r.clamp_to(refl.w, refl.h);
    if !r.is_valid() || refl.w < 3 || refl.h < 3 {
        return None;
    }
    let (gx, gy) = gradients(refl);
    let area = ((r.x2 - r.x1) * (r.y2 - r.y1)) as f64;
    let step = (area / REFINE_POINTS).sqrt().max(1.0) as usize;
    let rows: Vec<usize> = (r.y1 as usize..r.y2 as usize).step_by(step).collect();
    let xs: Vec<usize> = (r.x1 as usize..r.x2 as usize).step_by(step).collect();
    // One unit of every parameter moves the frame's edge by about one pixel.
    let radius = (cur.w.max(cur.h) / 2) as f32;
    let unit = [1.0f32, 1.0, 1.0 / radius, (1.0 / radius).to_degrees()];
    let moved = |p: &Transform, i: usize, d: f32| {
        let mut q = *p;
        match i {
            0 => q.dst[0] += d,
            1 => q.dst[1] += d,
            2 => q.mag = [q.mag[0] + d, q.mag[1] + d],
            _ => q.rotation += d,
        }
        q
    };
    let (wl, hl) = ((refl.w - 1) as f32, (refl.h - 1) as f32);
    let mut best = init;
    let mut best_cost = f64::MAX;
    let mut p = init;
    for _ in 0..30 {
        let m = p.mapping();
        let dm: [Mapping; 4] = std::array::from_fn(|i| moved(&p, i, unit[i]).mapping());
        *work += (rows.len() * xs.len()) as u64;
        let acc = rows
            .par_iter()
            .map(|&y| {
                let mut a = [0f64; 23];
                let row = cur.row(y);
                let yf = y as f32;
                for &x in &xs {
                    let xf = x as f32;
                    let (sx, sy) = m.inverse(xf, yf);
                    if !(sx >= 0.0 && sy >= 0.0 && sx < wl && sy < hl) {
                        continue;
                    }
                    let e = bilinear(&refl.data, refl.w, sx, sy) - row[x] as f32 * bratio;
                    let (ex, ey) = (bilinear(&gx, refl.w, sx, sy), bilinear(&gy, refl.w, sx, sy));
                    let mut j = [0f32; 5];
                    for (i, d) in dm.iter().enumerate() {
                        if free[i] {
                            let (tx, ty) = d.inverse(xf, yf);
                            j[i] = ex * (tx - sx) + ey * (ty - sy);
                        }
                    }
                    j[4] = -1.0;
                    let mut k = 0;
                    for u in 0..5 {
                        for v in u..5 {
                            a[k] += (j[u] * j[v]) as f64;
                            k += 1;
                        }
                        a[15 + u] += (j[u] * e) as f64;
                    }
                    a[20] += 1.0;
                    a[21] += e as f64;
                    a[22] += (e * e) as f64;
                }
                a
            })
            // Sum in row order, thread order would change rounding.
            .collect::<Vec<_>>()
            .into_iter()
            .fold([0f64; 23], |mut a, b| {
                a.iter_mut().zip(b).for_each(|(x, y)| *x += y);
                a
            });
        let n = acc[20];
        if n < 16.0 {
            break;
        }
        let mean = acc[21] / n;
        let cost = acc[22] / n - mean * mean;
        if cost < best_cost {
            best_cost = cost;
            best = p;
        } else {
            break;
        }
        // `acc` holds the upper triangle row by row.
        let tri = |u: usize, v: usize| 5 * u - u * (u.max(1) - 1) / 2 + v - u;
        let mut h: [[f64; 5]; 5] = std::array::from_fn(|u| std::array::from_fn(|v| acc[tri(u.min(v), u.max(v))]));
        let mut g: [f64; 5] = std::array::from_fn(|u| -acc[15 + u]);
        for (i, &f) in free.iter().enumerate() {
            if !f {
                h[i] = [0.0; 5];
                h.iter_mut().for_each(|row| row[i] = 0.0);
                h[i][i] = 1.0;
                g[i] = 0.0;
            }
        }
        let Some(q) = solve5(h, g) else { break };
        let mut next = p;
        for i in 0..4 {
            next = moved(&next, i, q[i] as f32 * unit[i]);
        }
        p = next;
        if q[..4].iter().all(|v| v.abs() < 1e-3) {
            break;
        }
    }
    let (m0, m1) = (init.mapping(), best.mapping());
    let corners = [(r.x1, r.y1), (r.x2, r.y1), (r.x1, r.y2), (r.x2, r.y2)];
    let moved = corners.iter().any(|&(x, y)| {
        let (a, b) = (m0.inverse(x as f32, y as f32), m1.inverse(x as f32, y as f32));
        (a.0 - b.0).hypot(a.1 - b.1) > REFINE_REACH
    });
    (best != init && !moved).then_some(best)
}

/// Central differences, one-sided at the borders.
fn gradients(p: &Plane16) -> (Vec<f32>, Vec<f32>) {
    let (w, h) = (p.w, p.h);
    let mut gx = vec![0f32; w * h];
    let mut gy = vec![0f32; w * h];
    gx.par_chunks_mut(w).zip(gy.par_chunks_mut(w)).enumerate().for_each(|(y, (rx, ry))| {
        let (ym, yp) = (y.saturating_sub(1), (y + 1).min(h - 1));
        let (r, rm, rp) = (p.row(y), p.row(ym), p.row(yp));
        let fy = 1.0 / (yp - ym) as f32;
        for x in 0..w {
            let (xm, xp) = (x.saturating_sub(1), (x + 1).min(w - 1));
            rx[x] = (r[xp] as f32 - r[xm] as f32) / (xp - xm) as f32;
            ry[x] = (rp[x] as f32 - rm[x] as f32) * fy;
        }
    });
    (gx, gy)
}

#[inline]
fn bilinear<T: Copy + Into<f32>>(data: &[T], w: usize, sx: f32, sy: f32) -> f32 {
    let (ix, iy) = (sx as usize, sy as usize);
    let (fx, fy) = (sx - ix as f32, sy - iy as f32);
    let i = iy * w + ix;
    let top = data[i].into() + (data[i + 1].into() - data[i].into()) * fx;
    let bottom = data[i + w].into() + (data[i + w + 1].into() - data[i + w].into()) * fx;
    top + (bottom - top) * fy
}

/// Gaussian elimination with partial pivoting.
fn solve5(mut a: [[f64; 5]; 5], mut b: [f64; 5]) -> Option<[f64; 5]> {
    for c in 0..5 {
        let p = (c..5).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        for r in c + 1..5 {
            let f = a[r][c] / a[c][c];
            let pivot = a[c];
            for (x, &pv) in a[r][c..].iter_mut().zip(&pivot[c..]) {
                *x -= f * pv;
            }
            b[r] -= f * b[c];
        }
    }
    let mut x = [0f64; 5];
    for c in (0..5).rev() {
        let s: f64 = (c + 1..5).map(|k| a[c][k] * x[k]).sum();
        x[c] = (b[c] - s) / a[c][c];
    }
    Some(x)
}

/// Mean of every `step`-th row inside the rectangle (default: the central 80 %).
pub fn total_brightness(img: &Plane16, rect: Option<Rect>) -> f32 {
    let (w, h) = (img.w as i32, img.h as i32);
    let mut r = Rect { x1: w / 10, y1: h / 10, x2: w - w / 10, y2: h - h / 10 };
    if let Some(q) = rect.filter(Rect::is_valid) {
        r = q;
    }
    r.clamp_to(img.w, img.h);
    let maxpts = (w * h).min(240_000);
    let step = (((r.x2 - r.x1) * (r.y2 - r.y1)) as f64 / maxpts as f64).max(1.0) as i32;
    let mut total = 0f32;
    let mut count = 0i32;
    for i in (0..(r.y2 - r.y1)).step_by(step as usize) {
        let row = img.row((r.y1 + i) as usize);
        let s: u64 = row[r.x1 as usize..r.x2 as usize].iter().map(|&v| v as u64).sum();
        total += s as i64 as f32;
        count += r.x2 - r.x1;
    }
    total / count as f32
}

/// Warp a frame onto the canvas and apply the brightness factor. Rotation-free transforms use the
/// separable resampler with origin `dst - mag * src` and scale `1/mag`.
pub fn warp(img: &Image, p: &Transform, kernel: Kernel) -> Image {
    warp_to(img, p, kernel, img.w, img.h)
}

/// [`warp`] onto a canvas of `w` by `h` pixels instead of the frame's size: a part of the canvas
/// when `p` is moved to it.
pub fn warp_to(img: &Image, p: &Transform, kernel: Kernel, w: usize, h: usize) -> Image {
    if p.is_identity() && p.brightness == 1.0 && (w, h) == (img.w, img.h) {
        return img.clone();
    }
    let mut out = if p.rotation == 0.0 {
        let ox = (-p.mag[0]).mul_add(p.src[0], p.dst[0]);
        let oy = (-p.mag[1]).mul_add(p.src[1], p.dst[1]);
        crate::resample::draw(img, w, h, ox, oy, 1.0 / p.mag[0], 1.0 / p.mag[1], kernel)
    } else {
        warp_rotated(img, p, kernel, w, h)
    };
    if p.brightness != 1.0 {
        out.data.par_iter_mut().for_each(|v| *v *= p.brightness);
    }
    out
}

/// [`warp`] for images whose channels sit on shifted sample lattices (CFA planes): channel `c`
/// is warped with `src` and `dst` moved by `-phases[c]`.
pub fn warp_phased(img: &Image, p: &Transform, kernel: Kernel, phases: &[[f32; 2]]) -> Image {
    warp_phased_to(img, p, kernel, phases, img.w, img.h)
}

/// [`warp_phased`] onto a canvas of `w` by `h` pixels, like [`warp_to`].
pub fn warp_phased_to(img: &Image, p: &Transform, kernel: Kernel, phases: &[[f32; 2]], w: usize, h: usize) -> Image {
    assert_eq!(phases.len(), img.c, "one phase per channel");
    if p.is_identity() && p.brightness == 1.0 && (w, h) == (img.w, img.h) {
        return img.clone();
    }
    let c = img.c;
    let (cw, chh) = (w, h);
    let mut out = Image::new(cw, chh, c);
    for (ch, ph) in phases.iter().enumerate() {
        let mut q = *p;
        q.src = [p.src[0] - ph[0], p.src[1] - ph[1]];
        q.dst = [p.dst[0] - ph[0], p.dst[1] - ph[1]];
        let w = warp_to(&img.channel(ch), &q, kernel, cw, chh);
        out.data.par_chunks_mut(c).zip(w.data.par_iter()).for_each(|(o, &v)| o[ch] = v);
    }
    out
}

/// Rotated warp in two 1-D passes (Catmull-Smith), exact for affine maps: every source row is
/// resampled at the columns where the canvas columns cross it, then every canvas column is
/// resampled down those rows. Edges are clamped.
fn warp_rotated(img: &Image, p: &Transform, kernel: Kernel, ow: usize, oh: usize) -> Image {
    // Canvas (x, y) to frame: (a x + b y + c, d x + e y + f).
    let th = (p.rotation as f64).to_radians();
    let (sn, cs) = th.sin_cos();
    let (m0, m1) = (p.mag[0] as f64, p.mag[1] as f64);
    let (a, b, d, e) = (m0 * cs, m0 * sn, -m1 * sn, m1 * cs);
    let (src, dst) = (p.src.map(f64::from), p.dst.map(f64::from));
    let c = dst[0] - a * src[0] - b * src[1];
    let f = dst[1] - d * src[0] - e * src[1];
    // Where canvas column x crosses frame row j: frame x = ax * x + aj * j + a0.
    let (ax, aj, a0) = (a - b * d / e, b / e, c - b * f / e);
    let ch = img.c;
    let (w, h) = (img.w, img.h);
    let ph = Phases::new(kernel);
    let nt = ph.taps;
    // canvas columns by frame rows
    let mut mid = Image::new(ow, h, ch);
    mid.data.par_chunks_mut(ow * ch).enumerate().for_each(|(j, row)| {
        let srow = img.row(j);
        let base = aj * j as f64 + a0;
        for x in 0..ow {
            let (first, wts) = ph.at(ax * x as f64 + base);
            let o = &mut row[x * ch..(x + 1) * ch];
            if first >= 0 && first as usize + nt <= w {
                let s = &srow[first as usize * ch..(first as usize + nt) * ch];
                for (wt, px) in wts.iter().zip(s.chunks_exact(ch)) {
                    for (v, &s) in o.iter_mut().zip(px) {
                        *v += wt * s;
                    }
                }
            } else {
                for (t, &wt) in wts.iter().enumerate() {
                    let sx = (first + t as i64).clamp(0, w as i64 - 1) as usize;
                    for (v, &s) in o.iter_mut().zip(&srow[sx * ch..(sx + 1) * ch]) {
                        *v += wt * s;
                    }
                }
            }
        }
    });
    let mut out = Image::new(ow, oh, ch);
    out.data.par_chunks_mut(ow * ch).enumerate().for_each(|(y, row)| {
        let base = e * y as f64 + f;
        for x in 0..ow {
            let (first, wts) = ph.at(d * x as f64 + base);
            let o = &mut row[x * ch..(x + 1) * ch];
            if first >= 0 && first as usize + nt <= h {
                let mut i = (first as usize * ow + x) * ch;
                for &wt in wts {
                    for (v, &s) in o.iter_mut().zip(&mid.data[i..i + ch]) {
                        *v += wt * s;
                    }
                    i += ow * ch;
                }
            } else {
                for (t, &wt) in wts.iter().enumerate() {
                    let sy = (first + t as i64).clamp(0, h as i64 - 1) as usize;
                    let m = &mid.data[(sy * ow + x) * ch..(sy * ow + x + 1) * ch];
                    for (v, &s) in o.iter_mut().zip(m) {
                        *v += wt * s;
                    }
                }
            }
        }
    });
    out
}

/// Normalized kernel weights for 1024 sub-pixel phases.
struct Phases {
    taps: usize,
    rad: i64,
    w: Vec<f32>,
}

impl Phases {
    const N: usize = 1024;

    fn new(kernel: Kernel) -> Self {
        let rad = kernel.support().ceil() as i64;
        let taps = 2 * rad as usize;
        let (table, sup) = (kernel.table(), kernel.support());
        let mut w = vec![0f32; (Self::N + 1) * taps];
        for (i, ws) in w.chunks_exact_mut(taps).enumerate() {
            let frac = i as f32 / Self::N as f32;
            for (t, v) in ws.iter_mut().enumerate() {
                *v = Kernel::lookup(&table, sup, frac + (rad - 1) as f32 - t as f32);
            }
            let sum: f32 = ws.iter().sum();
            if sum != 0.0 {
                ws.iter_mut().for_each(|v| *v /= sum);
            }
        }
        Self { taps, rad, w }
    }

    /// First source index and the weights for sampling at `pos`.
    #[inline]
    fn at(&self, pos: f64) -> (i64, &[f32]) {
        let fl = pos.floor();
        let i = ((pos - fl) * Self::N as f64).round() as usize;
        (fl as i64 - self.rad + 1, &self.w[i * self.taps..(i + 1) * self.taps])
    }
}

/// Bilinear sample with 8-bit fractions, `background` outside.
#[inline]
pub fn sample_bilinear8(p: &Plane16, sx: f32, sy: f32, background: i32) -> i32 {
    let (wf, hf) = (p.w as f32, p.h as f32);
    if sx.is_nan() || sy.is_nan() || sx >= wf || sy >= hf {
        return background;
    }
    let sx = if sx >= wf - 1.0 { wf - 1.001 } else { sx };
    let sy = if sy >= hf - 1.0 { hf - 1.001 } else { sy };
    if sx < 0.0 || sy < 0.0 {
        return background;
    }
    let (ix, iy) = (sx as usize, sy as usize);
    let dx = ((sx - ix as f32) * 256.0) as u32;
    let dy = ((sy - iy as f32) * 256.0) as u32;
    let r0 = p.row(iy);
    let mut s = (r0[ix] as u32 * (256 - dx) + r0[ix + 1] as u32 * dx) * (256 - dy);
    if dy != 0 {
        let r1 = p.row(iy + 1);
        s += (r1[ix] as u32 * (256 - dx) + r1[ix + 1] as u32 * dx) * dy;
    }
    (s >> 16) as i32
}

/// Unaligned contrast map seen through the frame transform, 0 outside picture area `b`.
pub fn resample_contrast(o: &Plane16, p: &Transform, b: Bounds) -> Plane16 {
    let full = b == Bounds::full(o.w, o.h);
    if p.is_identity() && full {
        return o.clone();
    }
    let d = p.mapping();
    let (xm, ym) = (b.x2 - 1.0, b.y2 - 1.0);
    let mut out = Plane16::new(o.w, o.h);
    out.data.par_chunks_mut(o.w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let (sx, sy) = d.forward(x as f32, y as f32);
            let inside = full || (sx >= b.x1 && sy >= b.y1 && sx <= xm && sy <= ym);
            *v = if inside { sample_bilinear8(o, sx, sy, 0) as u16 } else { 0 };
        }
    });
    out
}

/// Bilinear warp of a 16-bit map, optionally scaled by brightness factor, 0 outside picture `area`.
pub fn warp_plane(o: &Plane16, p: &Transform, with_brightness: bool, area: Bounds) -> Plane16 {
    let b = if with_brightness { p.brightness } else { 1.0 };
    if p.is_identity() && b == 1.0 && area == Bounds::full(o.w, o.h) {
        return o.clone();
    }
    let mut q = *p;
    q.brightness = b;
    let mut f = warp(&o.to_f32(), &q, Kernel::Triangle);
    let d = p.mapping();
    let (xm, ym) = (area.x2 - 1.0, area.y2 - 1.0);
    f.data.par_chunks_mut(o.w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let (sx, sy) = d.forward(x as f32, y as f32);
            if sx < area.x1 || sy < area.y1 || sx > xm || sy > ym {
                *v = 0.0;
            }
        }
    });
    Plane16::from_f32_round(&f)
}

/// Zero where transform leaves the source's picture `b`, feathered over `smooth` pixels.
pub fn fill_margins_black(img: &mut Plane16, p: &Transform, b: Bounds, smooth: f32) {
    let d = p.mapping();
    let (xm, ym) = (b.x2 - 1.0, b.y2 - 1.0);
    let w = img.w;
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            let (sx, sy) = d.forward(x as f32, y as f32);
            let ed = (sx - b.x1).min(sy - b.y1).min((xm - sx).min(ym - sy));
            if ed < 0.0 {
                *v = 0;
            } else if ed < smooth {
                *v = (*v as f32 * (1024.0 * ed / smooth) * 0.000_976_562_5) as u16;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Per-pixel inverse mapping with the 2-D product kernel, edges clamped.
    fn warp_rotated_2d(img: &Image, p: &Transform, kernel: Kernel) -> Image {
        let d = p.mapping();
        let c = img.c;
        let mut out = Image::new(img.w, img.h, c);
        let rad = kernel.support().ceil() as i32;
        let table = kernel.table();
        let sup = kernel.support();
        out.data.par_chunks_mut(img.w * c).enumerate().for_each(|(y, row)| {
            let mut acc = vec![0f32; c];
            for x in 0..img.w {
                let (sx, sy) = d.forward(x as f32, y as f32);
                let (ix, iy) = (sx.floor() as i32, sy.floor() as i32);
                acc.iter_mut().for_each(|a| *a = 0.0);
                let mut wsum = 0f32;
                for jy in iy - rad + 1..=iy + rad {
                    let wy = Kernel::lookup(&table, sup, sy - jy as f32);
                    if wy == 0.0 {
                        continue;
                    }
                    let yy = jy.clamp(0, img.h as i32 - 1) as usize;
                    for jx in ix - rad + 1..=ix + rad {
                        let wgt = wy * Kernel::lookup(&table, sup, sx - jx as f32);
                        if wgt == 0.0 {
                            continue;
                        }
                        let xx = jx.clamp(0, img.w as i32 - 1) as usize;
                        for (a, &v) in acc.iter_mut().zip(img.px(xx, yy)) {
                            *a += wgt * v;
                        }
                        wsum += wgt;
                    }
                }
                for ch in 0..c {
                    row[x * c + ch] = if wsum != 0.0 { acc[ch] / wsum } else { 0.0 };
                }
            }
        });
        out
    }

    #[test]
    fn two_pass_rotation_matches_the_2d_kernel() {
        let (w, h) = (300usize, 200usize);
        let mut img = Image::new(w, h, 2);
        for y in 0..h {
            for x in 0..w {
                let (xf, yf) = (x as f32, y as f32);
                img.data[(y * w + x) * 2] = 0.5 + 0.4 * (xf * 0.21).sin() * (yf * 0.17).cos();
                img.data[(y * w + x) * 2 + 1] = 0.5 + 0.4 * (xf * 0.05 + yf * 0.09).sin();
            }
        }
        let p = Transform { src: [150.0, 100.0], dst: [152.3, 98.6], rotation: 0.7, mag: [0.97, 0.97], brightness: 1.0 };
        for k in [Kernel::Triangle, Kernel::Cubic, Kernel::Lanczos3] {
            let (a, b) = (warp_rotated(&img, &p, k, img.w, img.h), warp_rotated_2d(&img, &p, k));
            let mut worst = 0f32;
            for y in 10..h - 10 {
                for x in 10..w - 10 {
                    for c in 0..2 {
                        worst = worst.max((a.data[(y * w + x) * 2 + c] - b.data[(y * w + x) * 2 + c]).abs());
                    }
                }
            }
            assert!(worst < 0.004, "{k:?}: {worst}");
        }
    }

    #[test]
    fn compose_applies_both_transforms() {
        let a = Transform { src: [100.0, 80.0], dst: [101.5, 79.0], rotation: 0.0, mag: [0.99, 0.99], brightness: 1.0 };
        let b = Transform { src: [100.0, 80.0], dst: [99.0, 80.5], rotation: 0.0, mag: [1.01, 1.01], brightness: 1.0 };
        let mut c = a;
        c.compose(&b, false);
        for &(x, y) in &[(0.0f32, 0.0f32), (37.0, 12.0), (180.0, 150.0)] {
            let (ax, ay) = a.mapping().forward(x, y);
            let (bx, by) = b.mapping().forward(ax, ay);
            let (cx, cy) = c.mapping().forward(x, y);
            assert!((bx - cx).abs() < 1e-3 && (by - cy).abs() < 1e-3, "{x},{y}: {bx},{by} vs {cx},{cy}");
        }
    }

    #[test]
    fn inverse_undoes_forward() {
        let p = Transform { src: [50.0, 40.0], dst: [52.0, 37.5], rotation: 1.5, mag: [1.02, 1.02], brightness: 1.0 };
        let d = p.mapping();
        let (fx, fy) = d.forward(10.0, 20.0);
        let (bx, by) = d.inverse(fx, fy);
        assert!((bx - 10.0).abs() < 1e-3 && (by - 20.0).abs() < 1e-3);
    }

    #[test]
    fn search_grid_size() {
        let v = Variations::new(Transform::identity_at(1189.0, 909.0), &[0.05, 0.05, 0.03, 0.0], 0.2, 1189.0, 3);
        assert_eq!(v.n, [7, 7, 7, 1]);
    }

    #[test]
    fn refinement_recovers_rotation_to_a_tenth_of_a_pixel() {
        let (w, h) = (640usize, 480usize);
        let tex = |x: f32, y: f32| -> f32 {
            let v = (x * 0.11).sin() * (y * 0.07).cos() + (x * 0.031 + y * 0.047).sin() + ((x * 0.013).cos() * (y * 0.019).sin());
            (v * 9000.0 + 30000.0).clamp(0.0, 65535.0)
        };
        let truth = Transform { src: [320.0, 240.0], dst: [323.2, 237.9], rotation: 0.8, mag: [1.012, 1.012], brightness: 1.0 };
        let d = truth.mapping();
        let mut a = Plane16::new(w, h);
        let mut b = Plane16::new(w, h);
        for y in 0..h {
            for x in 0..w {
                a.data[y * w + x] = tex(x as f32, y as f32) as u16;
                let (cx, cy) = d.inverse(x as f32, y as f32);
                b.data[y * w + x] = tex(cx, cy) as u16;
            }
        }
        let worst = |refine: bool| {
            let mut al = Aligner::new(AlignConfig { refine, ..AlignConfig::new(Limits { brightness: false, ..Limits::default() }) });
            al.add_frame(&a);
            let p = al.add_frame(&b).mapping();
            [(40.0f32, 40.0f32), (600.0, 40.0), (40.0, 440.0), (600.0, 440.0)]
                .iter()
                .map(|&(x, y)| {
                    let (f, t) = (p.forward(x, y), d.forward(x, y));
                    (f.0 - t.0).hypot(f.1 - t.1)
                })
                .fold(0.0, f32::max)
        };
        let (grid, refined) = (worst(false), worst(true));
        assert!(refined < 0.1, "refined {refined}, grid {grid}");
        assert!(grid < 1.0, "grid {grid}");
    }

    /// Same result on any thread count.
    #[test]
    fn refinement_repeats_on_any_number_of_threads() {
        let (w, h, c) = (640usize, 480usize, [320.0, 240.0]);
        let start = Transform { src: c, dst: c, rotation: 0.0, mag: [1.0; 2], brightness: 1.0 };
        let moved = Transform { dst: [320.9, 239.3], rotation: 0.05, mag: [1.002; 2], ..start }.mapping();
        let wave = |x: f32, y: f32| 30000.0 + 9000.0 * ((x * 0.9).sin() * (y * 0.8).cos() + (x * 0.31 + y * 0.27).sin());
        let grain = |i: u64| {
            let z = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            3000.0 * (((z ^ (z >> 27)) & 0xffff) as f32 / 65535.0 - 0.5)
        };
        let (mut a, mut b) = (Plane16::new(w, h), Plane16::new(w, h));
        for i in 0..w * h {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let (mx, my) = moved.inverse(x, y);
            a.data[i] = (wave(x, y) + grain(i as u64 + (43 << 40))) as u16;
            b.data[i] = (wave(mx, my) + grain(i as u64 + (44 << 40))) as u16;
        }
        let refined = || refine_layer(&b, &a, 1.0, Rect::full(w, h), start, [true; 4], &mut 0).unwrap();
        let on = |threads: usize| rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap().install(refined);
        let one = on(1);
        // Repeated, a parallel sum fails only about a third of runs.
        for threads in [3, 4, 5].repeat(8) {
            assert_eq!(on(threads), one, "{threads} threads");
        }
    }

    #[test]
    fn recovers_a_known_shift_and_scale() {
        let (w, h) = (512usize, 384usize);
        let tex = |x: f32, y: f32| -> f32 {
            let v = (x * 0.11).sin() * (y * 0.07).cos() + (x * 0.031 + y * 0.047).sin() + ((x * 0.013).cos() * (y * 0.019).sin());
            (v * 9000.0 + 30000.0).clamp(0.0, 65535.0)
        };
        let truth = Transform { src: [256.0, 192.0], dst: [259.0, 190.0], rotation: 0.0, mag: [1.01, 1.01], brightness: 1.0 };
        let mut a = Plane16::new(w, h);
        let mut b = Plane16::new(w, h);
        let d = truth.mapping();
        for y in 0..h {
            for x in 0..w {
                a.data[y * w + x] = tex(x as f32, y as f32) as u16;
                let (cx, cy) = d.inverse(x as f32, y as f32);
                b.data[y * w + x] = tex(cx, cy) as u16;
            }
        }
        let mut al = Aligner::new(AlignConfig::new(Limits { brightness: false, ..Limits::cli_default() }));
        al.add_frame(&a);
        let p = al.add_frame(&b);
        let (fx, fy) = p.mapping().forward(100.0, 100.0);
        let (tx, ty) = d.forward(100.0, 100.0);
        assert!((fx - tx).abs() < 0.3 && (fy - ty).abs() < 0.3, "{p:?}: ({fx},{fy}) vs ({tx},{ty})");
        assert!((p.mag[0] - 1.01).abs() < 0.001, "{p:?}");
    }

    #[test]
    fn warping_a_region_matches_the_full_warp() {
        let (w, h) = (64, 48);
        let mut img = Image::new(w, h, 3);
        let mut s: u32 = 99;
        for v in img.data.iter_mut() {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *v = ((s >> 16) & 0xff) as f32 / 255.0;
        }
        let base = Transform { src: [32.0, 24.0], dst: [33.5, 22.25], rotation: 0.0, mag: [1.02, 1.02], brightness: 1.0 };
        for p in [base, Transform { rotation: 0.7, ..base }] {
            let full = warp(&img, &p, Kernel::Lanczos3);
            let (x0, y0, rw, rh) = (10usize, 7usize, 30usize, 20usize);
            let q = Transform { src: [p.src[0] - x0 as f32, p.src[1] - y0 as f32], ..p };
            let part = warp_to(&img, &q, Kernel::Lanczos3, rw, rh);
            let mut worst = 0f32;
            for y in 0..rh {
                for x in 0..rw {
                    for c in 0..3 {
                        worst = worst.max((part.px(x, y)[c] - full.px(x0 + x, y0 + y)[c]).abs());
                    }
                }
            }
            assert!(worst < 1e-4, "rotation {}: differs by {worst}", p.rotation);
        }
    }
}
