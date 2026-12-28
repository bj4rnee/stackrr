//! Synthetic stack: frame k is sharp only in horizontal band k. Every method must reconstruct the
//! sharp texture far better than any single frame, and the depth map must pick the right frame.

use stackrr_core::depth::depth_step;
use stackrr_core::{Fixes, Frame, Image, MemSource, Method, Params, StackOutput, stack};

const W: usize = 240;
const H: usize = 200;
const N: usize = 5;

fn texture() -> Image {
    let mut s: u32 = 12345;
    let mut img = Image::new(W, H, 3);
    for y in 0..H {
        for x in 0..W {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let n = ((s >> 16) & 0xff) as f32 / 255.0;
            let stripes = if ((x / 6) + (y / 6)) % 2 == 0 { 0.25 } else { 0.0 };
            let v = 0.2 + 0.5 * n * 0.6 + stripes;
            let px = &mut img.data[(y * W + x) * 3..(y * W + x) * 3 + 3];
            px[0] = v;
            px[1] = v * 0.9 + 0.05;
            px[2] = v * 0.8 + 0.1;
        }
    }
    img
}

fn box_blur(img: &Image, r: usize) -> Image {
    let mut out = img.clone();
    for _ in 0..3 {
        let src = out.clone();
        for y in 0..H {
            for x in 0..W {
                for c in 0..3 {
                    let mut acc = 0.0;
                    let mut n = 0.0;
                    for dy in -(r as i64)..=(r as i64) {
                        for dx in -(r as i64)..=(r as i64) {
                            let xx = (x as i64 + dx).clamp(0, W as i64 - 1) as usize;
                            let yy = (y as i64 + dy).clamp(0, H as i64 - 1) as usize;
                            acc += src.data[(yy * W + xx) * 3 + c];
                            n += 1.0;
                        }
                    }
                    out.data[(y * W + x) * 3 + c] = acc / n;
                }
            }
        }
    }
    out
}

fn band(y: usize) -> usize {
    y * N / H
}

fn frames() -> (Image, Vec<Frame>) {
    let sharp = texture();
    let blurred = box_blur(&sharp, 3);
    let frames = (0..N)
        .map(|k| {
            let mut f = blurred.clone();
            for y in 0..H {
                if band(y) == k {
                    let s = y * W * 3;
                    f.data[s..s + W * 3].copy_from_slice(&sharp.data[s..s + W * 3]);
                }
            }
            Frame::new(f, 32)
        })
        .collect();
    (sharp, frames)
}

fn interior_mae(a: &Image, b: &Image) -> f32 {
    let (mut s, mut n) = (0.0, 0.0);
    for y in 0..H {
        let in_band = (y * N) % H;
        let margin = H / N / 4;
        if in_band < margin * N || in_band > H - margin * N || !(8..=H - 8).contains(&y) {
            continue;
        }
        for x in 12..W - 12 {
            for c in 0..3 {
                s += (a.data[(y * W + x) * 3 + c] - b.data[(y * W + x) * 3 + c]).abs();
                n += 1.0;
            }
        }
    }
    s / n
}

fn run(method: Method, fixes: Fixes) -> StackOutput {
    let (_, f) = frames();
    let p =
        Params { method, radius: 2.0, smoothing: 2.0, feathering: 3.0, fixes, depth_map: true, align: None, auto_crop: false, ..Params::default() };
    stack(&MemSource(f), &p, &()).unwrap()
}

#[test]
fn every_method_recovers_the_sharp_texture() {
    let (sharp, f) = frames();
    let single = interior_mae(&f[2].image, &sharp);
    for m in Method::ALL {
        let e = interior_mae(&run(m, Fixes::default()).image, &sharp);
        assert!(e < 0.35 * single, "{m:?} error {e} vs single frame {single}");
    }
}

#[test]
fn depth_map_finds_the_sharp_frame() {
    let d = run(Method::B, Fixes::default()).depth.unwrap();
    let step = depth_step(N) as f32;
    let (mut ok, mut total) = (0, 0);
    for y in (0..H).step_by(4) {
        let in_band = (y * N) % H;
        if !(H / 4..=H - H / 4).contains(&in_band) {
            continue;
        }
        for x in (20..W - 20).step_by(4) {
            let k = (d.data[y * W + x] as f32 / step).round() as usize;
            total += 1;
            if k == band(y) {
                ok += 1;
            }
        }
    }
    let frac = ok as f32 / total as f32;
    assert!(frac > 0.9, "only {frac} of depth samples correct");
}

#[test]
fn corrections_change_method_c() {
    let base = run(Method::C, Fixes::reference());
    let fixed = run(Method::C, Fixes::default());
    assert_ne!(base.image.data, fixed.image.data);
    let (sharp, _) = frames();
    assert!(interior_mae(&fixed.image, &sharp) < 0.1);
}

/// A gray bar in front of plain green, less sharp from frame to frame. Levels of a pyramid
/// from different frames, which turns the bar magenta without the limit.
#[test]
fn method_c_does_not_tint_gray_detail() {
    const SIZE: usize = 512;
    let bar = 236..276;
    let frame = |r: usize| {
        let mut row: Vec<f32> = (0..SIZE).map(|x| if bar.contains(&x) { 1.0 } else { 0.0 }).collect();
        for _ in 0..3 {
            row = (0..SIZE).map(|x| (x..=x + 2 * r).map(|i| row[i.saturating_sub(r).min(SIZE - 1)]).sum::<f32>() / (2 * r + 1) as f32).collect();
        }
        let row: Vec<f32> = row.iter().flat_map(|m| [0.3, 0.55, 0.2].map(|green| green + m * (0.6 - green))).collect();
        Frame::new(Image { w: SIZE, h: SIZE, c: 3, data: row.repeat(SIZE) }, 32)
    };
    let frames: Vec<Frame> = (0..6).map(|k| frame(2 * k)).collect();
    let magenta = |fixes: Fixes| {
        let p = Params { method: Method::C, fixes, align: None, auto_crop: false, ..Params::default() };
        let out = stack(&MemSource(frames.clone()), &p, &()).unwrap().image;
        let middle = &out.data[SIZE * SIZE / 2 * 3..][..SIZE * 3];
        middle.chunks(3).map(|p| (p[0] + p[2]) / 2.0 - p[1]).skip(bar.start).take(bar.len()).fold(0.0, f32::max)
    };
    let (before, after) = (magenta(Fixes { c_color_limit: false, ..Fixes::default() }), magenta(Fixes::default()));
    assert!(before > 0.01, "the scene shows no tint: {before}");
    assert!(after < 0.05 * before, "magenta {before} without the limit, {after} with it");
}

#[test]
fn cancellation_stops_the_stack() {
    struct Cancel;
    impl stackrr_core::Progress for Cancel {
        fn is_canceled(&self) -> bool {
            true
        }
    }
    let (_, f) = frames();
    let r = stack(&MemSource(f), &Params::default(), &Cancel);
    assert!(matches!(r, Err(stackrr_core::Error::Canceled)));
}

/// Frame `k` moved by `(k, k / 2)` pixels.
fn shifted(f: &Image, k: usize) -> Image {
    let (dx, dy) = (k, k / 2);
    let mut out = f.clone();
    for y in 0..H {
        for x in 0..W {
            let (sx, sy) = (x.saturating_sub(dx), y.saturating_sub(dy));
            out.data[(y * W + x) * 3..][..3].copy_from_slice(&f.data[(sy * W + sx) * 3..][..3]);
        }
    }
    out
}

/// Smooth random blobs without a period, which the aligner can lock onto unambiguously.
fn blobs() -> Image {
    let mut s: u32 = 777;
    let mut noise = Image::new(W, H, 3);
    for v in noise.data.chunks_mut(3) {
        s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
        v.fill(((s >> 16) & 0xff) as f32 / 255.0);
    }
    box_blur(&noise, 2)
}

#[test]
fn alignment_alone_gives_the_stacks_transforms() {
    let base = blobs();
    let moved: Vec<Frame> = (0..N).map(|k| Frame::new(shifted(&base, k), 32)).collect();
    let p = Params { align: Some(stackrr_core::Limits::default()), ..Params::default() };
    let aligned = stackrr_core::align_frames(&MemSource(moved.clone()), &p, &()).unwrap();
    for m in [Method::B, Method::D] {
        let out = stack(&MemSource(moved.clone()), &Params { method: m, ..p.clone() }, &()).unwrap();
        assert_eq!(aligned.transforms, out.transforms, "{m:?}");
        assert_eq!(aligned.crop, out.crop, "{m:?}");
    }
    // the shift was found: the canvas center lies 4 pixels left and 2 up in frame 4
    let (cx, cy) = (W as f32 / 2.0, H as f32 / 2.0);
    let (fx, fy) = aligned.transforms[4].mapping().forward(cx, cy);
    assert!((fx - cx - 4.0).abs() < 0.5 && (fy - cy - 2.0).abs() < 0.5, "{:?}", (fx - cx, fy - cy));
}

/// Frames with a masked sensor border: picture starts at `AREA`, border filled from its edge like
/// raw sources do.
struct Bordered(Vec<Frame>);

const AREA: stackrr_core::Rect = stackrr_core::Rect { x1: 12, y1: 6, x2: W as i32, y2: H as i32 };

impl stackrr_core::FrameSource for Bordered {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        Ok(self.0[index].clone())
    }

    fn area(&self) -> Option<stackrr_core::Rect> {
        Some(AREA)
    }
}

/// `f` with everything outside `AREA` copied from the area's nearest edge pixel.
fn filled_border(f: &Image) -> Image {
    let mut out = f.clone();
    for y in 0..H {
        for x in 0..W {
            let (sx, sy) = (x.max(AREA.x1 as usize), y.max(AREA.y1 as usize));
            out.data[(y * W + x) * 3..][..3].copy_from_slice(&f.data[(sy * W + sx) * 3..][..3]);
        }
    }
    out
}

/// Frame `k` moved by `(-k, -k / 2)` pixels, its masked border lands on frame 0's picture.
fn shifted_back(f: &Image, k: usize) -> Image {
    let (dx, dy) = (k, k / 2);
    let mut out = f.clone();
    for y in 0..H {
        for x in 0..W {
            let (sx, sy) = ((x + dx).min(W - 1), (y + dy).min(H - 1));
            out.data[(y * W + x) * 3..][..3].copy_from_slice(&f.data[(sy * W + sx) * 3..][..3]);
        }
    }
    out
}

#[test]
fn masked_border_stays_out_of_the_result() {
    let base = blobs();
    let frames: Vec<Frame> = (0..N).map(|k| Frame::new(filled_border(&shifted_back(&base, k)), 32)).collect();
    let p = Params { align: Some(stackrr_core::Limits::default()), ..Params::default() };
    let runs = [(Method::A, false), (Method::B, false), (Method::BLegacy, false), (Method::C, false), (Method::C, true), (Method::D, false)];
    for (m, halo) in runs {
        let out = stack(&Bordered(frames.clone()), &Params { method: m, halo_reduction: halo, ..p.clone() }, &()).unwrap();
        let r = out.crop.unwrap();
        // frame 4's area and the crop start at canvas (16, 8), one detection pixel slack
        assert!(r.x1 >= AREA.x1 + 4 && r.y1 >= AREA.y1 + 2, "{m:?} halo {halo}: crop {r:?}");
        assert!(r.x1 <= AREA.x1 + 6 && r.y1 <= AREA.y1 + 4, "{m:?} halo {halo}: crop {r:?} lost picture");
        // scene up to the crop edge, not the stretched border
        let img = &out.image;
        let mut worst = 0f32;
        for x in 0..6 {
            let mut d = 0f32;
            for y in 0..img.h {
                let (bx, by) = (r.x1 as usize + x, r.y1 as usize + y);
                d += (img.data[(y * img.w + x) * 3] - base.data[(by * W + bx) * 3]).abs();
            }
            worst = worst.max(d / img.h as f32);
        }
        assert!(worst < 0.01, "{m:?} halo {halo}: edge column off the scene by {worst}");
    }
}
