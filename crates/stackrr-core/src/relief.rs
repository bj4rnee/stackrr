//! Relief: a smooth depth map for 3D views, depth calculated between frames.
//!
//! Every aligned frame's focus measure (the squared Laplacian of its gray, averaged over small
//! window) is followed through the stack per pixel. Gaussian through the best frame and its
//! neighbors places the peak between frames. The same happens for the measure averaged over ever
//! larger areas. Each scale keeps its own peak where the peak is clear and takes the next coarser
//! scale's depth elsewhere. The coarsest scale uses half-size gray, where faint detail of areas
//! never in focus still beats noise. Empty areas follow their surroundings, else go to the far end.
//! A guided filter on the sharpest gray then lines depth edges up with the image.
//!
//! The stack's depth map is made for merging: whole frames, feathered. This one is made for
//! looking at. At preview size it takes about a third of the live preview's time, twice that when
//! it has to align the frames itself.

use crate::align::{self, AlignConfig, Aligner, Rect, Transform};
use crate::error::{Error, Result};
use crate::focus::detection_scale;
use crate::frame::{FrameSource, detection};
use crate::image::Image;
use crate::params::Params;
use crate::progress::{Progress, Stage, check};
use crate::resample::Kernel;
use rayon::prelude::*;

/// Longer side of the analysis grid: frames larger than `1.33 *` this are halved.
const ANALYSIS_SIDE: usize = 900;

/// Halvings from analysis grid to coarsest level (16 px cells).
const HALVINGS: usize = 4;

pub struct Relief {
    /// Depth in frames, `0.0` at the first frame, row-major `w × h`.
    pub depth: Vec<f32>,
    pub w: usize,
    pub h: usize,
    pub frames: usize,
    /// Area of the frames the map covers, in frame pixels.
    pub area: Rect,
    /// First frame is focused nearest.
    pub near_first: bool,
}

/// A float image.
#[derive(Clone)]
struct Map {
    w: usize,
    h: usize,
    d: Vec<f32>,
}

impl Map {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, d: vec![0.0; w * h] }
    }

    #[inline]
    fn at(&self, x: isize, y: isize) -> f32 {
        let x = x.clamp(0, self.w as isize - 1) as usize;
        let y = y.clamp(0, self.h as isize - 1) as usize;
        self.d[y * self.w + x]
    }

    fn zip(&self, o: &Map, f: impl Fn(f32, f32) -> f32 + Sync) -> Map {
        Map { w: self.w, h: self.h, d: self.d.par_iter().zip(&o.d).map(|(&a, &b)| f(a, b)).collect() }
    }

    fn crop(&self, x0: usize, y0: usize, w: usize, h: usize) -> Map {
        let mut o = Map::new(w, h);
        o.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let s = (y0 + y) * self.w + x0;
            row.copy_from_slice(&self.d[s..s + w]);
        });
        o
    }

    /// 2×2 box average.
    fn halve(&self) -> Map {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut o = Map::new(w, h);
        o.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let (r0, r1) = (&self.d[2 * y * self.w..], &self.d[(2 * y + 1) * self.w..]);
            for (x, v) in row.iter_mut().enumerate() {
                *v = 0.25 * (r0[2 * x] + r0[2 * x + 1] + r1[2 * x] + r1[2 * x + 1]);
            }
        });
        o
    }

    /// Squared Laplacian of 3×3 mean.
    fn detail(&self) -> Map {
        let smooth = self.box_mean(1);
        let mut o = Map::new(self.w, self.h);
        o.d.par_chunks_mut(self.w).enumerate().for_each(|(y, row)| {
            let y = y as isize;
            for (x, v) in row.iter_mut().enumerate() {
                let x = x as isize;
                let l = 4.0 * smooth.at(x, y) - smooth.at(x - 1, y) - smooth.at(x + 1, y) - smooth.at(x, y - 1) - smooth.at(x, y + 1);
                *v = l * l;
            }
        });
        o
    }

    /// Halving with the separable `[1 3 3 1] / 8` filter, smoother than the box.
    fn reduce(&self) -> Map {
        const K: [f32; 4] = [1.0, 3.0, 3.0, 1.0];
        let (w, h) = (self.w / 2, self.h / 2);
        let mut t = Map::new(w, self.h);
        t.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = K.iter().enumerate().map(|(i, k)| k * self.at(2 * x as isize - 1 + i as isize, y as isize)).sum::<f32>() / 8.0;
            }
        });
        let mut o = Map::new(w, h);
        o.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = K.iter().enumerate().map(|(i, k)| k * t.at(x as isize, 2 * y as isize - 1 + i as isize)).sum::<f32>() / 8.0;
            }
        });
        o
    }

    /// Bilinear enlargement to `w × h`, pixel centers aligned.
    fn expand(&self, w: usize, h: usize) -> Map {
        let (sx, sy) = (self.w as f32 / w as f32, self.h as f32 / h as f32);
        let mut o = Map::new(w, h);
        o.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
            let (y0, ty) = (fy as isize, fy.fract());
            for (x, v) in row.iter_mut().enumerate() {
                let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
                let (x0, tx) = (fx as isize, fx.fract());
                let a = self.at(x0, y0) * (1.0 - tx) + self.at(x0 + 1, y0) * tx;
                let b = self.at(x0, y0 + 1) * (1.0 - tx) + self.at(x0 + 1, y0 + 1) * tx;
                *v = a * (1.0 - ty) + b * ty;
            }
        });
        o
    }

    /// Mean over a `(2r + 1)²` box, edges clamped. Running sums are `f64`: in `f32` a flat area
    /// after bright texture keeps a rounding error, which can be negative.
    fn box_mean(&self, r: usize) -> Map {
        let (w, h, r) = (self.w, self.h, r as isize);
        let norm = 1.0 / (2 * r + 1) as f64;
        let mut t = Map::new(w, h);
        t.d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let y = y as isize;
            let mut s: f64 = (-r..=r).map(|i| self.at(i, y) as f64).sum();
            for (x, v) in row.iter_mut().enumerate() {
                *v = (s * norm) as f32;
                s += self.at(x as isize + r + 1, y) as f64 - self.at(x as isize - r, y) as f64;
            }
        });
        let t = t.transposed();
        let mut o = Map::new(h, w);
        o.d.par_chunks_mut(h).enumerate().for_each(|(x, col)| {
            let x = x as isize;
            let mut s: f64 = (-r..=r).map(|i| t.at(i, x) as f64).sum();
            for (y, v) in col.iter_mut().enumerate() {
                *v = (s * norm) as f32;
                s += t.at(y as isize + r + 1, x) as f64 - t.at(y as isize - r, x) as f64;
            }
        });
        o.transposed()
    }

    fn transposed(&self) -> Map {
        let mut o = Map::new(self.h, self.w);
        o.d.par_chunks_mut(self.h).enumerate().for_each(|(x, col)| {
            for (y, v) in col.iter_mut().enumerate() {
                *v = self.d[y * self.w + x];
            }
        });
        o
    }

    /// Value at fraction `q` of the sorted samples (every 7th sample).
    fn percentile(&self, q: f32) -> f32 {
        let mut s: Vec<f32> = self.d.iter().step_by(7).copied().collect();
        s.sort_unstable_by(f32::total_cmp);
        s[((s.len() - 1) as f32 * q) as usize]
    }
}

/// He et al.'s guided filter of `p` with guide `g`.
fn guided(g: &Map, p: &Map, r: usize, eps: f32) -> Map {
    let mg = g.box_mean(r);
    let mp = p.box_mean(r);
    let mgg = g.zip(g, |a, b| a * b).box_mean(r);
    let mgp = g.zip(p, |a, b| a * b).box_mean(r);
    let var = mgg.zip(&mg, |s, m| s - m * m);
    let a = Map { w: g.w, h: g.h, d: (0..g.d.len()).into_par_iter().map(|i| (mgp.d[i] - mg.d[i] * mp.d[i]) / (var.d[i] + eps)).collect() };
    let b = Map { w: g.w, h: g.h, d: (0..g.d.len()).into_par_iter().map(|i| mp.d[i] - a.d[i] * mg.d[i]).collect() };
    let (ma, mb) = (a.box_mean(r), b.box_mean(r));
    Map { w: g.w, h: g.h, d: (0..g.d.len()).into_par_iter().map(|i| ma.d[i] * g.d[i] + mb.d[i]).collect() }
}

/// Per pixel: the largest focus measure so far, its frame, the measures of the frames around it,
/// and the running sum.
struct Peaks {
    best: Vec<f32>,
    frame: Vec<u32>,
    before: Vec<f32>,
    after: Vec<f32>,
    prev: Vec<f32>,
    sum: Vec<f32>,
    w: usize,
    h: usize,
}

impl Peaks {
    fn new(w: usize, h: usize) -> Self {
        let z = vec![0.0; w * h];
        Self { best: z.clone(), frame: vec![0; w * h], before: z.clone(), after: z.clone(), prev: z.clone(), sum: z, w, h }
    }

    /// Frame `k`'s measure `f`; frames must come in order. Where `k` is best, `guide` takes the
    /// frame's gray `g`.
    fn add(&mut self, f: &Map, k: u32, guide: Option<(&mut [f32], &Map)>) {
        let w = self.w;
        let (gd, gs): (Vec<&mut [f32]>, Option<&Map>) = match guide {
            Some((d, g)) => (d.chunks_mut(w).collect(), Some(g)),
            None => ((0..self.h).map(|_| &mut [][..]).collect(), None),
        };
        self.best
            .par_chunks_mut(w)
            .zip(self.frame.par_chunks_mut(w))
            .zip(self.before.par_chunks_mut(w))
            .zip(self.after.par_chunks_mut(w))
            .zip(self.prev.par_chunks_mut(w))
            .zip(self.sum.par_chunks_mut(w))
            .zip(gd.into_par_iter())
            .enumerate()
            .for_each(|(y, ((((((best, frame), before), after), prev), sum), gd))| {
                let fv = &f.d[y * w..(y + 1) * w];
                let gv = gs.map(|g| &g.d[y * w..(y + 1) * w]);
                for x in 0..w {
                    let v = fv[x];
                    let new = if k == 0 {
                        (best[x], before[x], after[x]) = (v, v, v);
                        true
                    } else {
                        if frame[x] + 1 == k {
                            after[x] = v;
                        }
                        let new = v > best[x];
                        if new {
                            (best[x], frame[x], before[x]) = (v, k, prev[x]);
                        }
                        new
                    };
                    if new && let Some(gv) = gv {
                        gd[x] = gv[x];
                    }
                    prev[x] = v;
                    sum[x] += v;
                }
            });
    }

    /// Depth in frames and its weight `confidence^4 * best / (best + knee)`, where confidence is
    /// how far the peak stands above the mean and the knee sits at 8 times the 10th percentile of
    /// the peaks. Noise peaks reach a confidence of 0.3 to 0.5, focus peaks about 0.8: the fourth
    /// power keeps the noise out of blurred areas. Areas without any detail get no weight.
    fn depth(&self, n: usize) -> (Map, Map) {
        let best = Map { w: self.w, h: self.h, d: self.best.clone() };
        // Floor for clipped backgrounds, which hold only rounding errors. One bad sample would lift a maximum.
        let knee = (8.0 * best.percentile(0.1)).max(1e-10 * best.percentile(0.99));
        let out: Vec<(f32, f32)> = (0..self.w * self.h)
            .into_par_iter()
            .map(|i| {
                let (b, k) = (self.best[i].max(0.0), self.frame[i] as usize);
                let inside = k > 0 && k + 1 < n;
                let d = k as f32 + if inside { peak_offset(self.before[i], b, self.after[i]) } else { 0.0 };
                let mean = self.sum[i] / n as f32;
                let conf = ((b - mean) / b.max(1e-30)).clamp(0.0, 1.0);
                (d, (conf.powi(4) * b / (b + knee).max(1e-30)).min(1.0))
            })
            .collect();
        let (d, w) = out.into_iter().unzip();
        (Map { w: self.w, h: self.h, d }, Map { w: self.w, h: self.h, d: w })
    }
}

/// Subframe offset of the focus peak from the best frame, by Gaussian fit through its neighbors.
fn peak_offset(before: f32, best: f32, after: f32) -> f32 {
    let eps = 1e-12;
    let (l0, l1, l2) = ((before + eps).ln(), (best + eps).ln(), (after + eps).ln());
    let den = 2.0 * l1 - l0 - l2;
    if den > 1e-6 { (0.5 * (l2 - l0) / den).clamp(-0.5, 0.5) } else { 0.0 }
}

/// Smooth rise from 0 at `a` to 1 at `b`.
fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Depth of coarse cells and how much detail they have (`0.0..=1.0`). Empty cells take `back`.
fn coarse_depth(cells: &[Map], back: &Map) -> (Map, Map) {
    let (n, w, h) = (cells.len(), cells[0].w, cells[0].h);
    let back = back.expand(w, h);
    // Average over a sixth of the stack to suppress frame noise.
    let r = n / 12;
    let curve = |i: usize| -> Vec<f32> {
        let mean = |f: &[Map]| f.iter().map(|c| c.d[i]).sum::<f32>() / f.len() as f32;
        (0..n).map(|k| mean(&cells[k.saturating_sub(r)..(k + r + 1).min(n)])).collect()
    };
    let curves: Vec<Vec<f32>> = (0..w * h).into_par_iter().map(curve).collect();
    let best = Map { w, h, d: curves.iter().map(|c| c.iter().copied().fold(0.0, f32::max)).collect() };
    // Ignore rounding errors in clipped areas.
    let floor = (3e-4 * best.percentile(0.99)).max(1e-30);
    let cell = |((c, &b), &back): ((&Vec<f32>, &f32), &f32)| {
        let k = c.iter().position(|&v| v >= b).unwrap_or(0);
        let d = k as f32 + if k > 0 && k + 1 < n { peak_offset(c[k - 1], b, c[k + 1]) } else { 0.0 };
        let ratio = (b + floor) / (c.iter().copied().fold(b, f32::min) + floor);
        // Noise alone varies by about 1.2 along the stack, real detail by more.
        let known = smoothstep(1.2f32.ln(), 1.5f32.ln(), ratio.ln());
        (d * known + back * (1.0 - known), known)
    };
    let (depth, known) = curves.iter().zip(&best.d).zip(&back.d).map(cell).unzip();
    let depth = Map { w, h, d: depth };
    // 5x5 median drops glow around blurred edges, which would get a false depth.
    let median = |i: usize| {
        let (x, y) = ((i % w) as isize, (i / w) as isize);
        let mut v: [f32; 25] = std::array::from_fn(|j| depth.at(x + j as isize % 5 - 2, y + j as isize / 5 - 2));
        *v.select_nth_unstable_by(12, f32::total_cmp).1
    };
    (Map { w, h, d: (0..w * h).map(median).collect() }, Map { w, h, d: known })
}

/// Gray of frame. Float files can hold NaN, infinite or huge samples. They count as black.
fn luma(img: &Image) -> Image {
    const MAX: f32 = 1e6;
    let c = img.c;
    let gray = |p: &[f32]| if c >= 3 { 0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2] } else { p[0] };
    let data = img.data.par_chunks(c).map(gray).map(|v| if v.abs() < MAX { v } else { 0.0 }).collect();
    Image { w: img.w, h: img.h, c: 1, data }
}

/// Whether the first of frames aligned by `transforms` is focused nearest: an image shrinks along
/// a stack focused from near to far with most lenses. True without alignment.
pub fn near_first(transforms: &[Transform]) -> bool {
    match (transforms.first(), transforms.last()) {
        (Some(a), Some(b)) if transforms.len() > 1 => b.mag[0] <= a.mag[0],
        _ => true,
    }
}

/// Frame transforms at frame resolution and the area all frames cover.
fn register(src: &dyn FrameSource, p: &Params, progress: &dyn Progress) -> Result<(Vec<Transform>, Rect, (usize, usize))> {
    let n = src.len();
    let limits = p.align.or_else(|| p.transforms.as_ref().map(|_| align::Limits::gui_default()));
    let mut aligner = limits.map(|l| Aligner::new(AlignConfig { refine: p.fixes.align_refine, ..AlignConfig::new(l) }));
    let mut dims = (0, 0);
    let mut scale = 0.5;
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        check(progress)?;
        let mut f = src.load(k)?;
        let wh = (f.image.w, f.image.h);
        if k == 0 {
            dims = wh;
        } else if wh != dims {
            return Err(Error::SizeMismatch { frame: k, expected: dims, found: wh });
        }
        let t = match (&p.transforms, &mut aligner) {
            (Some(ts), a) => {
                let full = *ts.get(k).ok_or(Error::MissingTransform(k))?;
                scale = detection_scale(wh.0);
                if let Some(a) = a {
                    a.add_known(full.scaled(scale), (wh.0 as f32 * scale + 0.01) as usize, (wh.1 as f32 * scale + 0.01) as usize);
                }
                full
            }
            (None, Some(a)) => {
                let (gray, s) = detection(&mut f);
                scale = s;
                a.add_frame(&gray).scaled(1.0 / s)
            }
            (None, None) => Transform::zero(),
        };
        out.push(t);
        progress.report(Stage::Analyze, 0.3 * (k + 1) as f32 / n as f32);
    }
    let area = aligner.and_then(|a| a.valid_rect_full(scale)).unwrap_or(Rect::full(dims.0, dims.1));
    Ok((out, area, dims))
}

/// Relief of preview-sized frames, aligned by `p`.
/// `near_first` picks the near end from the transforms, areas without detail go to the far end.
pub fn relief(src: &dyn FrameSource, p: &Params, near_first: impl Fn(&[Transform]) -> bool, progress: &dyn Progress) -> Result<Relief> {
    let n = src.len();
    if n == 0 {
        return Err(Error::EmptyStack);
    }
    let (transforms, area, (fw, fh)) = register(src, p, progress)?;
    let half = fw.max(fh) * 3 > ANALYSIS_SIDE * 4;
    let s = if half { 2 } else { 1 };
    let clip = |v: i32, max: usize| (v.max(0) as usize / s).min(max / s);
    let (x0, y0) = (clip(area.x1, fw), clip(area.y1, fh));
    let (w, h) = (clip(area.x2, fw).saturating_sub(x0).max(1), clip(area.y2, fh).saturating_sub(y0).max(1));
    let side = w.max(h);
    let window = (side as f32 / 225.0).round().max(2.0) as usize;
    let halvings = (0..HALVINGS).take_while(|i| w.min(h) >> i > 8).count();

    // Focus pyramid, coarse half-size detail and analysis gray of frame `k`.
    let measure = |k: usize| -> Result<(Vec<Map>, Map, Map)> {
        let f = src.load(k)?;
        let warped = align::warp(&luma(&f.image), &transforms[k], Kernel::Cubic);
        let full = Map { w: warped.w, h: warped.h, d: warped.data };
        let gray = if half { full.halve() } else { full }.crop(x0, y0, w, h);
        let mut levels = vec![gray.detail().box_mean(window)];
        while levels.len() < halvings {
            let next = levels.last().unwrap().reduce();
            levels.push(next);
        }
        let small = if halvings > 0 { gray.halve() } else { gray.clone() };
        let cells = (1..halvings).fold(small.detail(), |m, _| m.reduce());
        Ok((levels, cells, gray))
    };

    let mut peaks: Vec<Peaks> = Vec::new();
    let mut cells: Vec<Map> = Vec::with_capacity(n);
    let mut guide = vec![0.0f32; w * h];
    let batch = rayon::current_num_threads().clamp(1, 4);
    for start in (0..n).step_by(batch) {
        check(progress)?;
        let end = (start + batch).min(n);
        let measured: Vec<(Vec<Map>, Map, Map)> = (start..end).into_par_iter().map(measure).collect::<Result<_>>()?;
        for (k, (levels, coarse, gray)) in (start..end).zip(measured) {
            if peaks.is_empty() {
                peaks = levels.iter().map(|l| Peaks::new(l.w, l.h)).collect();
            }
            for (j, (pk, l)) in peaks.iter_mut().zip(&levels).enumerate() {
                pk.add(l, k as u32, (j == 0).then_some((&mut guide, &gray)));
            }
            cells.push(coarse);
        }
        progress.report(Stage::Analyze, 0.3 + 0.65 * end as f32 / n as f32);
    }

    // Coarse to fine, each level keeps its depth where confident. 3x3 mean hides bilinear creases.
    let near_first = near_first(&transforms);
    let mut back = Map { w: 1, h: 1, d: vec![if near_first { (n - 1) as f32 } else { 0.0 }] };
    if halvings > 0 {
        // Wider cells first, so smooth middles of blurred objects follow their outline.
        let wide: Vec<Map> = cells.par_iter().map(Map::reduce).collect();
        back = coarse_depth(&wide, &back).0;
    }
    let (mut depth, mut known) = coarse_depth(&cells, &back);
    for pk in peaks.iter().rev() {
        let (d, wt) = pk.depth(n);
        let up = depth.expand(d.w, d.h).box_mean(1);
        known = known.expand(d.w, d.h);
        let merge = |i: usize| {
            let (t, k) = (wt.d[i], known.d[i]);
            // In empty areas weak peaks are noise, clear ones thin objects in focus.
            let t = t * k + smoothstep(0.05, 0.3, t) * (1.0 - k);
            d.d[i] * t + up.d[i] * (1.0 - t)
        };
        depth = Map { w: d.w, h: d.h, d: (0..d.d.len()).into_par_iter().map(merge).collect() };
    }
    let guide = Map { w, h, d: guide };
    let depth = guided(&guide, &depth, (side as f32 / 150.0).round().max(2.0) as usize, 1e-3);
    progress.report(Stage::Finish, 1.0);

    let area = Rect { x1: (x0 * s) as i32, y1: (y0 * s) as i32, x2: ((x0 + w) * s) as i32, y2: ((y0 + h) * s) as i32 };
    let depth = depth.d.into_iter().map(|v| v.clamp(0.0, (n - 1) as f32)).collect();
    Ok(Relief { depth, w, h, frames: n, area, near_first })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Frame, MemSource};

    /// A tilted plane of fine texture: frame `k` is sharp where the plane's depth is `k`.
    fn tilted_stack(n: usize, w: usize, h: usize) -> Vec<Frame> {
        let tex: Vec<f32> = (0..w * h).map(|i| ((i * 2654435761usize) >> 7 & 255) as f32 / 255.0).collect();
        (0..n)
            .map(|k| {
                let mut img = Image::new(w, h, 3);
                for y in 0..h {
                    for x in 0..w {
                        let depth = x as f32 / (w - 1) as f32 * (n - 1) as f32;
                        let r = ((depth - k as f32).abs() * 1.2) as isize;
                        let mut s = 0.0;
                        let mut c = 0.0;
                        for dy in -r..=r {
                            for dx in -r..=r {
                                let (xx, yy) =
                                    ((x as isize + dx).clamp(0, w as isize - 1) as usize, (y as isize + dy).clamp(0, h as isize - 1) as usize);
                                s += tex[yy * w + xx];
                                c += 1.0;
                            }
                        }
                        let v = 0.25 + 0.5 * s / c;
                        img.data[(y * w + x) * 3..(y * w + x) * 3 + 3].fill(v);
                    }
                }
                Frame::new(img, 16)
            })
            .collect()
    }

    #[test]
    fn tilted_plane_rises_smoothly() {
        let (n, w, h) = (8, 160, 60);
        let p = Params { align: None, ..Params::default() };
        let r = relief(&MemSource(tilted_stack(n, w, h)), &p, near_first, &()).unwrap();
        assert_eq!((r.w, r.h, r.frames), (w, h, n));
        let row = &r.depth[h / 2 * w..h / 2 * w + w];
        // Away from the ends the depth follows the plane within half a frame.
        for (x, &d) in row.iter().enumerate().take(w * 7 / 8).skip(w / 8) {
            let want = x as f32 / (w - 1) as f32 * (n - 1) as f32;
            assert!((d - want).abs() < 0.5, "x {x}: {d} vs {want}");
        }
    }

    /// `tilted_stack` inside the box `x0..x1` by `y0..y1`, `flat` around it.
    fn boxed_stack(n: usize, w: usize, h: usize, flat: f32, (x0, x1): (usize, usize), (y0, y1): (usize, usize)) -> Vec<Frame> {
        let mut frames = tilted_stack(n, w, h);
        for f in &mut frames {
            for (i, px) in f.image.data.chunks_mut(3).enumerate() {
                if !(x0..x1).contains(&(i % w)) || !(y0..y1).contains(&(i / w)) {
                    px.fill(flat);
                }
            }
        }
        frames
    }

    #[test]
    fn flat_backgrounds_keep_the_relief_finite() {
        let (n, w, h) = (8, 320, 240);
        let p = Params { align: None, ..Params::default() };
        for flat in [0.0, 1.0] {
            let r = relief(&MemSource(boxed_stack(n, w, h, flat, (80, 240), (60, 180))), &p, near_first, &()).unwrap();
            let bad = r.depth.iter().filter(|d| !d.is_finite()).count();
            assert_eq!(bad, 0, "background {flat}");
            // inside the box the depth still follows the plane
            for x in 100..220 {
                let (d, want) = (r.depth[h / 2 * w + x], x as f32 / (w - 1) as f32 * (n - 1) as f32);
                assert!((d - want).abs() < 0.5, "background {flat}, x {x}: {d} vs {want}");
            }
        }
    }

    #[test]
    fn clipped_backgrounds_have_no_spikes() {
        let (n, w, h) = (8, 480, 320);
        let r = relief(&MemSource(boxed_stack(n, w, h, 0.0, (120, 360), (80, 240))), &Params::default(), near_first, &()).unwrap();
        // running sums leave rounding errors right of the box
        let step = |x: usize, y: usize| (r.depth[y * r.w + x] - r.depth[(y + 1) * r.w + x]).abs();
        let worst = (382..r.w - 4).flat_map(|x| (90..230).map(move |y| (x, y))).map(|(x, y)| step(x, y)).fold(0.0, f32::max);
        assert!(worst < 0.06, "step of {worst} frames");
    }

    /// White noise in `-0.5..=0.5`.
    fn noise(seed: u64, w: usize, h: usize) -> Map {
        let hash = |i: u64| {
            let z = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            ((z ^ (z >> 27)) & 0xffff) as f32 / 65535.0 - 0.5
        };
        Map { w, h, d: (0..(w * h) as u64).map(|i| hash(i + (seed << 32))).collect() }
    }

    /// Detail before first or behind last frame goes to that end, pure noise to the far end.
    #[test]
    fn unfocused_areas_lie_beyond_their_end() {
        let (n, w, h) = (12, 960, 320);
        let texture = noise(0, w, h);
        // four vertical bands, second in focus at frame 6
        let depths = [Some(-4.0), Some(6.0), Some(n as f32 + 3.0), None];
        let frames: Vec<Frame> = (0..n)
            .map(|k| {
                let blurred = depths.map(|d: Option<f32>| d.map(|d| texture.box_mean(((d - k as f32).abs() * 1.2) as usize)));
                // sensor noise, stronger in some frames
                let grain = noise(k as u64 + 1, w, h);
                let level = 0.01 * (1.0 + 0.05 * (k * 5 % 3) as f32);
                let at = |i: usize| 0.5 + blurred[i % w * 4 / w].as_ref().map_or(0.0, |b| b.d[i]) + level * grain.d[i];
                Frame::new(Image { w, h, c: 1, data: (0..w * h).map(at).collect() }, 16)
            })
            .collect();
        let src = MemSource(frames);
        let last = (n - 1) as f32;
        for near_first in [true, false] {
            let r = relief(&src, &Params { align: None, ..Params::default() }, |_| near_first, &()).unwrap();
            assert_eq!(r.near_first, near_first);
            let far = if near_first { last } else { 0.0 };
            for (band, want) in [0.0, 6.0, last, far].into_iter().enumerate() {
                // middle third of each band
                let inside = (0..w * h).filter(|i| (band * 240 + 80..band * 240 + 160).contains(&(i % w)));
                let worst = inside.map(|i| (r.depth[i] - want).abs()).fold(0.0, f32::max);
                assert!(worst < 1.0, "band {band}, first frame near {near_first}: off by {worst}");
            }
        }
    }

    /// Smooth block before first frame, with detail only at its outline.
    #[test]
    fn blurred_things_keep_their_middle() {
        let (n, w, h) = (12, 960, 480);
        let inside = |i: usize| (400..560).contains(&(i % w)) && (160..320).contains(&(i / w));
        let block = Map { w, h, d: (0..w * h).map(|i| if inside(i) { 0.7 } else { 0.2 }).collect() };
        let frame = |k: usize| {
            let (blurred, grain) = (block.box_mean(4 + k).box_mean(4 + k), noise(k as u64 + 1, w, h));
            Frame::new(Image { w, h, c: 1, data: blurred.d.iter().zip(&grain.d).map(|(b, g)| b + 0.01 * g).collect() }, 16)
        };
        let r = relief(&MemSource((0..n).map(frame).collect()), &Params { align: None, ..Params::default() }, |_| true, &()).unwrap();
        let (middle, background) = (r.depth[240 * w + 480], r.depth[40 * w + 40]);
        assert!(middle < 4.0 && background > 10.0, "middle at {middle}, background at {background}");
    }

    #[test]
    fn tiny_frames_have_a_relief() {
        for (w, h) in [(1, 1), (1, 40), (9, 6), (300, 17)] {
            let r = relief(&MemSource(tilted_stack(3, w.max(2), h)), &Params { align: None, ..Params::default() }, near_first, &()).unwrap();
            assert!(r.depth.len() == w.max(2) * h && r.depth.iter().all(|d| d.is_finite()), "{w}x{h}");
        }
    }

    #[test]
    fn bad_samples_stay_local() {
        let (n, w, h) = (8, 160, 60);
        let p = Params { align: None, ..Params::default() };
        let clean = relief(&MemSource(tilted_stack(n, w, h)), &p, near_first, &()).unwrap().depth;
        for bad in [f32::NAN, f32::INFINITY, f32::MIN] {
            let mut frames = tilted_stack(n, w, h);
            frames[0].image.data[(30 * w + 80) * 3] = bad;
            let depth = relief(&MemSource(frames), &p, near_first, &()).unwrap().depth;
            // 40 columns away nothing changes
            let far = (0..w * h).filter(|i| (i % w).abs_diff(80) > 40);
            let worst = far.map(|i| (depth[i] - clean[i]).abs()).fold(0.0, |a: f32, b| if b.is_finite() { a.max(b) } else { f32::INFINITY });
            assert!(depth.iter().all(|d| d.is_finite()) && worst < 0.1, "{bad}: off by {worst}");
        }
    }
}
