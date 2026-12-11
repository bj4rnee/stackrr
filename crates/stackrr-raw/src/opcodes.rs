//! Lens shading corrections that DNG files carry as opcodes: GainMap in OpcodeList2 (Android
//! phones: falloff and color shading, up to 2 EV in the corners) and FixVignetteRadial in
//! OpcodeList3 (iPhone raws of other camera apps). rawler leaves opcodes to its caller. They are
//! applied to the raw data after decoding, positions and clipping as in Adobe's DNG SDK, and taken
//! out of the lists DNG output copies, so raw editors don't apply them twice.

use rawler::RawImage;
use rawler::formats::tiff::Value;
use rayon::prelude::*;

const OPCODE_LIST2: u16 = 0xc741;
const OPCODE_LIST3: u16 = 0xc74e;
const GAIN_MAP: u32 = 9;
const FIX_VIGNETTE_RADIAL: u32 = 3;

/// An opcode of a list: its id and parameters, and its bytes in the list.
struct Opcode<'a> {
    id: u32,
    params: &'a [u8],
    bytes: &'a [u8],
}

/// The opcodes of a list (big-endian, as the DNG spec writes them), `None` if it is malformed.
fn opcodes(list: &[u8]) -> Option<Vec<Opcode<'_>>> {
    let be32 = |b: &[u8], at: usize| b.get(at..at + 4).map(|v| u32::from_be_bytes([v[0], v[1], v[2], v[3]]));
    let count = be32(list, 0)?;
    let mut out = Vec::new();
    let mut at = 4usize;
    for _ in 0..count.min(256) {
        let (id, size) = (be32(list, at)?, be32(list, at + 12)? as usize);
        let end = at.checked_add(16)?.checked_add(size)?;
        out.push(Opcode { id, params: list.get(at + 16..end)?, bytes: &list[at..end] });
        at = end;
    }
    Some(out)
}

/// Big-endian fields of an opcode's parameters.
struct Fields<'a>(&'a [u8], usize);

impl Fields<'_> {
    fn u32(&mut self) -> Option<u32> {
        let v = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }
    fn f64(&mut self) -> Option<f64> {
        let v = self.0.get(self.1..self.1 + 8)?;
        self.1 += 8;
        Some(f64::from_be_bytes(v.try_into().ok()?)).filter(|x| x.is_finite())
    }
    fn f32(&mut self) -> Option<f32> {
        let v = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(f32::from_be_bytes(v.try_into().ok()?)).filter(|x| x.is_finite())
    }
}

/// A GainMap: gains over a grid of map points for the samples of an area, at a pitch.
struct GainMap {
    area: [usize; 4],
    planes: std::ops::Range<usize>,
    pitch: (usize, usize),
    points: (usize, usize),
    spacing: (f64, f64),
    origin: (f64, f64),
    map_planes: usize,
    gains: Vec<f32>,
}

impl GainMap {
    fn parse(p: &[u8]) -> Option<Self> {
        let mut f = Fields(p, 0);
        let area = [f.u32()?, f.u32()?, f.u32()?, f.u32()?].map(|v| v as usize);
        let (plane, planes, row_pitch, col_pitch) = (f.u32()? as usize, f.u32()? as usize, f.u32()? as usize, f.u32()? as usize);
        let points = (f.u32()? as usize, f.u32()? as usize);
        let spacing = (f.f64()?, f.f64()?);
        let origin = (f.f64()?, f.f64()?);
        let map_planes = f.u32()? as usize;
        let n = points.0.checked_mul(points.1)?.checked_mul(map_planes)?;
        if n == 0 || n > 1 << 20 || row_pitch == 0 || col_pitch == 0 || spacing.0 <= 0.0 || spacing.1 <= 0.0 {
            return None;
        }
        let gains = (0..n).map(|_| f.f32()).collect::<Option<Vec<f32>>>()?;
        Some(Self { area, planes: plane..plane.saturating_add(planes), pitch: (row_pitch, col_pitch), points, spacing, origin, map_planes, gains })
    }

    /// Map index and weight of the next one along an axis, for pixel `i` of `n`.
    fn axis(i: usize, n: usize, origin: f64, spacing: f64, points: usize) -> (usize, f32) {
        let f = (((i as f64 + 0.5) / n as f64 - origin) / spacing).max(0.0);
        if f >= (points - 1) as f64 { (points - 1, 0.0) } else { (f as usize, (f - f.floor()) as f32) }
    }
}

/// FixVignetteRadial: gain `1 + k0 r^2 + k1 r^4 + ... + k4 r^10` around a center, `r` 1 at the
/// corner farthest from it.
struct Vignette {
    k: [f64; 5],
    /// x and y, 0 to 1 across the image.
    center: (f64, f64),
}

impl Vignette {
    fn parse(p: &[u8]) -> Option<Self> {
        let mut f = Fields(p, 0);
        let k = [f.f64()?, f.f64()?, f.f64()?, f.f64()?, f.f64()?];
        let center = (f.f64()?, f.f64()?);
        Some(Self { k, center })
    }
}

/// Black level of sample `c` at pixel `(x, y)` of `raw`, white level of sample `c`.
fn levels(raw: &RawImage) -> (impl Fn(usize, usize, usize) -> f32 + Sync + use<>, Vec<f32>) {
    let (bw, bh) = (raw.blacklevel.width, raw.blacklevel.height);
    let black = raw.blacklevel.as_vec();
    let cpp = raw.cpp.max(1);
    let patterned = bw.checked_mul(bh).and_then(|n| n.checked_mul(cpp)) == Some(black.len()) && !black.is_empty();
    let (ax, ay) = raw.active_area.map_or((0, 0), |r| (r.p.x, r.p.y));
    let lookup = move |x: usize, y: usize, c: usize| -> f32 {
        if patterned {
            let i = (y.saturating_sub(ay) % bh) * bw + x.saturating_sub(ax) % bw;
            black[i * cpp + c]
        } else {
            black.get(c).or(black.first()).copied().unwrap_or(0.0)
        }
    };
    let white = raw.whitelevel.as_vec();
    let white = (0..cpp).map(|c| white.get(c).or(white.first()).copied().unwrap_or(65535.0)).collect();
    (lookup, white)
}

/// Multiplies the samples of `raw` above black by `gain(x, y, c)`, clipping at white like the
/// DNG SDK. Samples below black (noise) scale too, down to 0.
fn scale(raw: &mut RawImage, rows: std::ops::Range<usize>, gain: impl Fn(usize, usize, usize) -> Option<f32> + Sync) {
    let (w, cpp) = (raw.width, raw.cpp.max(1));
    let (black, white) = levels(raw);
    let rawler::RawImageData::Integer(data) = &mut raw.data else { return };
    let start = rows.start * w * cpp;
    let end = (rows.end * w * cpp).min(data.len());
    data[start..end].par_chunks_mut(w * cpp).enumerate().for_each(|(i, row)| {
        let y = rows.start + i;
        for x in 0..w {
            for c in 0..cpp {
                if let Some(g) = gain(x, y, c) {
                    let v = &mut row[x * cpp + c];
                    let b = black(x, y, c);
                    let range = (white[c] - b).max(0.0);
                    *v = (b + ((*v as f32 - b) * g).min(range)).round().clamp(0.0, 65535.0) as u16;
                }
            }
        }
    });
}

fn apply_gain_map(raw: &mut RawImage, m: &GainMap) {
    let (ax, ay, aw, ah) = raw.active_area.map_or((0, 0, raw.width, raw.height), |r| (r.p.x, r.p.y, r.d.w, r.d.h));
    let [top, left, bottom, right] = m.area;
    let (y0, y1) = (ay + top.min(ah), ay + bottom.min(ah));
    let (x0, x1) = (ax + left.min(aw), ax + right.min(aw));
    if y0 >= y1 || x0 >= x1 {
        return;
    }
    let cols: Vec<(usize, f32)> = (0..aw).map(|x| GainMap::axis(x, aw, m.origin.1, m.spacing.1, m.points.1)).collect();
    let cpp = raw.cpp.max(1);
    let gain = |x: usize, y: usize, c: usize| -> Option<f32> {
        if x < x0 || x >= x1 || !(x - x0).is_multiple_of(m.pitch.1) || !(y - y0).is_multiple_of(m.pitch.0) || !m.planes.contains(&c) || c >= cpp {
            return None;
        }
        let (r, fr) = GainMap::axis(y - ay, ah, m.origin.0, m.spacing.0, m.points.0);
        let (q, fc) = cols[x - ax];
        let p = c.min(m.map_planes - 1);
        let at = |r: usize, q: usize| m.gains[(r.min(m.points.0 - 1) * m.points.1 + q.min(m.points.1 - 1)) * m.map_planes + p];
        let top = at(r, q) * (1.0 - fc) + at(r, q + 1) * fc;
        let bottom = at(r + 1, q) * (1.0 - fc) + at(r + 1, q + 1) * fc;
        Some(top * (1.0 - fr) + bottom * fr)
    };
    scale(raw, y0..y1, gain);
}

fn apply_vignette(raw: &mut RawImage, v: &Vignette) {
    let (ax, ay, aw, ah) = raw.active_area.map_or((0, 0, raw.width, raw.height), |r| (r.p.x, r.p.y, r.d.w, r.d.h));
    let (cx, cy) = (ax as f64 + v.center.0 * aw as f64, ay as f64 + v.center.1 * ah as f64);
    let reach = |c: f64, lo: usize, n: usize| (c - lo as f64).abs().max((c - (lo + n) as f64).abs());
    let radius = reach(cx, ax, aw).hypot(reach(cy, ay, ah));
    if radius.is_nan() || radius <= 0.0 {
        return;
    }
    let k = v.k;
    let gain = |x: usize, y: usize, _c: usize| -> Option<f32> {
        if x < ax || x >= ax + aw {
            return None;
        }
        let r2 = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)) / (radius * radius);
        Some((1.0 + r2 * (k[0] + r2 * (k[1] + r2 * (k[2] + r2 * (k[3] + r2 * k[4]))))) as f32)
    };
    scale(raw, ay..ay + ah, gain);
}

fn list(tags: &[(u16, Value)], tag: u16) -> Option<&[u8]> {
    match tags.iter().find(|(t, _)| *t == tag)?.1 {
        Value::Undefined(ref v) | Value::Byte(ref v) => Some(v),
        _ => None,
    }
}

/// Applies the shading opcodes of a DNG's raw IFD `tags` to its decoded `raw`, and takes what
/// was applied out of `tags`: OpcodeList2 when it holds only GainMaps, FixVignetteRadial out of
/// OpcodeList3. Lists with anything else stay as they are.
pub fn apply_shading(raw: &mut RawImage, tags: &mut Vec<(u16, Value)>) {
    if let Some(ops) = list(tags, OPCODE_LIST2).and_then(opcodes)
        && !ops.is_empty()
        && ops.iter().all(|o| o.id == GAIN_MAP)
        && let Some(maps) = ops.iter().map(|o| GainMap::parse(o.params)).collect::<Option<Vec<_>>>()
    {
        for m in &maps {
            apply_gain_map(raw, m);
        }
        tags.retain(|(t, _)| *t != OPCODE_LIST2);
    }
    // the fixes and what stays of the list
    let split = list(tags, OPCODE_LIST3).and_then(opcodes).filter(|ops| ops.iter().any(|o| o.id == FIX_VIGNETTE_RADIAL)).and_then(|ops| {
        let fixes = ops.iter().filter(|o| o.id == FIX_VIGNETTE_RADIAL).map(|o| Vignette::parse(o.params)).collect::<Option<Vec<_>>>()?;
        let rest: Vec<&Opcode> = ops.iter().filter(|o| o.id != FIX_VIGNETTE_RADIAL).collect();
        let mut bytes = (rest.len() as u32).to_be_bytes().to_vec();
        for o in &rest {
            bytes.extend_from_slice(o.bytes);
        }
        Some((fixes, (!rest.is_empty()).then_some(bytes)))
    });
    if let Some((fixes, rest)) = split {
        for v in &fixes {
            apply_vignette(raw, v);
        }
        tags.retain(|(t, _)| *t != OPCODE_LIST3);
        if let Some(bytes) = rest {
            tags.push((OPCODE_LIST3, Value::Undefined(bytes)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testraw::{self, BLACK, WHITE};

    /// An opcode list of `ops`, each an id and its parameters.
    fn list_of(ops: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut v = (ops.len() as u32).to_be_bytes().to_vec();
        for (id, p) in ops {
            for x in [*id, 0x0103_0000, 0, p.len() as u32] {
                v.extend(x.to_be_bytes());
            }
            v.extend(p);
        }
        v
    }

    /// GainMap parameters over the whole image for samples at `(row pitch, col pitch)` offset
    /// `(top, left)`, with a map of `rows` x `cols` points spread over the image.
    fn gain_map(h: u32, w: u32, (top, left): (u32, u32), pitch: u32, rows: &[&[f32]]) -> Vec<u8> {
        let (mv, mh) = (rows.len() as u32, rows[0].len() as u32);
        let mut p = Vec::new();
        for v in [top, left, h, w, 0, 1, pitch, pitch, mv, mh] {
            p.extend(v.to_be_bytes());
        }
        for v in [1.0 / (mv - 1).max(1) as f64, 1.0 / (mh - 1).max(1) as f64, 0.0, 0.0] {
            p.extend(v.to_be_bytes());
        }
        p.extend(1u32.to_be_bytes());
        for g in rows.iter().flat_map(|r| r.iter()) {
            p.extend(g.to_be_bytes());
        }
        p
    }

    fn value(raw: &RawImage, x: usize, y: usize) -> f32 {
        let rawler::RawImageData::Integer(d) = &raw.data else { unreachable!() };
        (d[y * raw.width + x] as f32 - BLACK as f32) / (WHITE - BLACK) as f32
    }

    #[test]
    fn gain_maps_scale_their_samples_and_leave_the_list() {
        let (w, h) = (40, 30);
        let mut raw = testraw::bayer(w, h, vec![testraw::sample(0.2, 1); w * h]);
        // one map for the samples at even rows and columns: 1 at the left, 3 at the right
        let ops = list_of(&[(GAIN_MAP, gain_map(h as u32, w as u32, (0, 0), 2, &[&[1.0, 3.0], &[1.0, 3.0]]))]);
        // NoiseProfile stays
        let mut tags = vec![(OPCODE_LIST2, Value::Undefined(ops)), (0xc761, Value::Undefined(vec![0; 4]))];
        apply_shading(&mut raw, &mut tags);
        assert_eq!(tags.len(), 1);
        // pixel centers: x = 0 is 1/80 of the way, x = 38 is 77/80
        assert!((value(&raw, 0, 0) - 0.2 * (1.0 + 2.0 / 80.0)).abs() < 1e-3, "{}", value(&raw, 0, 0));
        assert!((value(&raw, 38, 10) - 0.2 * (1.0 + 2.0 * 77.0 / 80.0)).abs() < 1e-3, "{}", value(&raw, 38, 10));
        // other samples untouched
        assert!((value(&raw, 1, 0) - 0.2).abs() < 1e-3 && (value(&raw, 0, 1) - 0.2).abs() < 1e-3);
        // clipped at white
        let mut bright = testraw::bayer(w, h, vec![testraw::sample(0.6, 1); w * h]);
        let ops = list_of(&[(GAIN_MAP, gain_map(h as u32, w as u32, (0, 0), 1, &[&[3.0, 3.0], &[3.0, 3.0]]))]);
        apply_shading(&mut bright, &mut vec![(OPCODE_LIST2, Value::Undefined(ops))]);
        assert!((value(&bright, 5, 5) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn radial_vignetting_is_fixed_and_other_opcodes_stay() {
        let (w, h) = (40, 30);
        let mut raw = testraw::bayer(w, h, vec![testraw::sample(0.2, 1); w * h]);
        let mut vignette = Vec::new();
        for v in [1.0f64, 0.0, 0.0, 0.0, 0.0, 0.5, 0.5] {
            vignette.extend(v.to_be_bytes());
        }
        let warp = vec![7u8; 12];
        let ops = list_of(&[(1, warp.clone()), (FIX_VIGNETTE_RADIAL, vignette)]);
        let mut tags = vec![(OPCODE_LIST3, Value::Undefined(ops))];
        apply_shading(&mut raw, &mut tags);
        // 1 + r^2: about 1 in the center, 2 at the corners
        assert!((value(&raw, 20, 15) - 0.2).abs() < 2e-3, "{}", value(&raw, 20, 15));
        assert!((value(&raw, 0, 0) - 0.4).abs() < 0.02, "{}", value(&raw, 0, 0));
        assert_eq!(tags, vec![(OPCODE_LIST3, Value::Undefined(list_of(&[(1, warp)])))]);
    }

    /// From a DNG file: decoding applies the gain map, and DNG output no longer carries it.
    #[test]
    fn decoded_dngs_come_corrected_and_their_output_without_the_list() {
        let (w, h) = (40, 30);
        let dir = testraw::temp_dir("shading");
        let (src, out) = (dir.join("phone.dng"), dir.join("stacked.dng"));
        let maps: Vec<(u32, Vec<u8>)> =
            [(0, 0), (0, 1), (1, 0), (1, 1)].iter().map(|&o| (GAIN_MAP, gain_map(h as u32, w as u32, o, 2, &[&[2.0, 2.0], &[2.0, 2.0]]))).collect();
        let raw = testraw::bayer(w, h, vec![testraw::sample(0.2, 1); w * h]);
        testraw::write_dng_with(&src, &raw, vec![(OPCODE_LIST2, Value::Undefined(list_of(&maps)))]);
        let f = crate::decode(&src).unwrap();
        assert!((value(&f.image, 7, 5) - 0.4).abs() < 1e-3, "{}", value(&f.image, 7, 5));
        assert!(f.dng_raw.iter().all(|(t, _)| *t != OPCODE_LIST2));
        let o = crate::DngOut { source: &f, look: crate::Look::default(), software: "test".into(), copy_raw_tags: true, description: None };
        crate::write_cfa_dng(&out, &f.image, &o).unwrap();
        let again = crate::decode(&out).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        // corrected once, not twice
        assert!((value(&again.image, 7, 5) - 0.4).abs() < 1e-3, "{}", value(&again.image, 7, 5));
    }

    #[test]
    fn lists_with_other_opcodes_or_broken_ones_stay() {
        let (w, h) = (16, 12);
        let data = vec![testraw::sample(0.2, 1); w * h];
        let map = gain_map(h as u32, w as u32, (0, 0), 1, &[&[2.0, 2.0], &[2.0, 2.0]]);
        for ops in [list_of(&[(GAIN_MAP, map.clone()), (13, vec![0; 8])]), list_of(&[(GAIN_MAP, map[..40].to_vec())]), vec![0, 0, 0, 9]] {
            let mut raw = testraw::bayer(w, h, data.clone());
            let mut tags = vec![(OPCODE_LIST2, Value::Undefined(ops.clone()))];
            apply_shading(&mut raw, &mut tags);
            assert_eq!(tags, vec![(OPCODE_LIST2, Value::Undefined(ops))]);
            assert!((value(&raw, 3, 3) - 0.2).abs() < 1e-3);
        }
    }
}
