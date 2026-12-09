//! Source frames: downscaled previews for the live stack, and full-resolution frames aligned onto
//! an output to paint from.

use crate::card::tiff::{Tiff, Value};
use crate::raw_edit::RawEdit;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use stackrr_core::{Frame, FrameSource, Image, Image16, Rect, Transform};
use stackrr_raw::{Defects, Look};
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;

/// Whether `path` stacks as a raw, in the CFA domain. Linear DNGs (Apple ProRAW, Samsung) have no
/// mosaic left: they develop into images and stack like them.
pub fn stacks_as_raw(path: &Path) -> bool {
    stackrr_io::is_raw_path(path) && !is_linear_dng(path)
}

/// Whether `path` is a DNG of demosaiced (LinearRaw) data. Reads only the IFDs.
pub fn is_linear_dng(path: &Path) -> bool {
    const LINEAR_RAW: u32 = 34892;
    stackrr_io::load::has_extension(path, &["dng"])
        && std::fs::File::open(path).is_ok_and(|f| raw_photometric(std::io::BufReader::new(f)) == Some(LINEAR_RAW))
}

/// Photometric interpretation of a DNG's raw data, in the IFD rawler takes: the first full-size one
/// with raw compression, each IFD before its SubIFDs.
fn raw_photometric<R: Read + Seek>(r: R) -> Option<u32> {
    let (mut t, mut next) = Tiff::open(r, 0).ok()?;
    // bounds the walk through broken or cyclic offsets
    let mut budget = 32;
    for _ in 0..4 {
        if next == 0 {
            break;
        }
        if let Some(p) = find_raw(&mut t, next, 0, &mut budget) {
            return Some(p);
        }
        next = t.ifd(next).ok()?.1;
    }
    None
}

fn find_raw<R: Read + Seek>(t: &mut Tiff<R>, offset: u64, depth: usize, budget: &mut usize) -> Option<u32> {
    if depth > 2 || *budget == 0 {
        return None;
    }
    *budget -= 1;
    let (entries, _) = t.ifd(offset).ok()?;
    let mut value = |tag: u16| entries.iter().find(|e| e.tag == tag).and_then(|e| t.value(e).ok().flatten());
    let number = |v: Option<Value>| v.and_then(|v| v.first_f64()).map(|x| x as u32);
    let compression = number(value(259));
    let reduced = number(value(254)).is_some_and(|s| s & 1 != 0);
    if compression.is_some_and(|c| [1, 7, 8, 0x884c, 52546].contains(&c)) && !reduced {
        return number(value(262));
    }
    let Some(Value::Unsigned(subs)) = value(330) else { return None };
    subs.into_iter().take(8).find_map(|s| find_raw(t, s as u64, depth + 1, budget))
}

/// Frames already in memory, such as previews.
pub struct ArcSource(pub Vec<Arc<Frame>>);

impl FrameSource for ArcSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        Ok((*self.0[index]).clone())
    }
}

/// A preview kept as 16 bit, half the memory of the float frame the stacker works on.
pub struct Compact {
    pub image: Image16,
    pub bits: u8,
}

impl Compact {
    pub fn of(f: &Frame) -> Self {
        Self { image: Image16::from_unit(&f.image), bits: f.bits }
    }

    pub fn frame(&self) -> Frame {
        Frame::new(self.image.to_unit(), self.bits)
    }

    pub fn size(&self) -> (usize, usize) {
        (self.image.w, self.image.h)
    }
}

/// Compact previews as a frame source.
pub struct CompactSource(pub Vec<Arc<Compact>>);

impl FrameSource for CompactSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn load(&self, index: usize) -> stackrr_core::Result<Frame> {
        Ok(self.0[index].frame())
    }
}

/// Where previews come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewKind {
    /// Raws developed like the result: what the stack will look like.
    Developed,
    /// The camera's embedded JPEG where it is large enough: a fraction of the reading and
    /// decoding, for measuring a stack. Falls back to developing.
    Embedded,
}

pub struct Preview {
    /// Full-resolution size in display orientation.
    pub size: (usize, usize),
    pub bits: u8,
    /// Fitted within the preview side, display orientation. Raws are developed with the look.
    pub frame: Frame,
    pub icc: Option<Vec<u8>>,
    /// Sortable capture time from the EXIF data.
    pub captured: Option<String>,
}

/// A source frame for the live preview, fitted within `side` pixels.
pub fn load_preview(path: &Path, side: usize, look: &Look) -> anyhow::Result<Preview> {
    if stackrr_io::is_raw_path(path) {
        let raw = stackrr_raw::decode(path)?;
        let o = raw.orientation();
        let img = stackrr_raw::develop_binned(&raw.image, look, Some(side))?.oriented(o);
        let full = raw.image.crop_area.map(|r| (r.d.w, r.d.h)).unwrap_or((raw.image.width, raw.image.height));
        let captured = stackrr_raw::metadata(&raw).and_then(|m| m.capture_time());
        return Ok(Preview { size: o.display_size(full.0, full.1), bits: 16, frame: Frame::new(img, 16), icc: None, captured });
    }
    let frame = stackrr_io::load_frame(path)?;
    let icc = stackrr_io::read_icc(path);
    let (w, h) = (frame.image.w, frame.image.h);
    let (pw, ph) = fit_within(w, h, side);
    let small = if (pw, ph) == (w, h) { frame.image } else { resize_to(&frame.image, pw, ph, Kernel::Lanczos3) };
    let captured = stackrr_io::read_metadata(path).and_then(|m| m.capture_time());
    Ok(Preview { size: (w, h), bits: frame.bits, frame: Frame::new(small, frame.bits), icc, captured })
}

/// A preview from the camera's embedded JPEG, fitted within `side`, if the file has one at least
/// that large.
pub fn load_embedded(path: &Path, side: usize) -> anyhow::Result<Option<Preview>> {
    use std::io::{Read, Seek, SeekFrom};
    let m = crate::card::meta::read(path, false)?;
    let Some(e) = m.preview_for(side).filter(|e| e.w.max(e.h) as usize >= side) else { return Ok(None) };
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(e.at))?;
    let mut buf = vec![0u8; e.len as usize];
    f.read_exact(&mut buf)?;
    let img = image::load_from_memory_with_format(&buf, image::ImageFormat::Jpeg)?;
    if (img.width().max(img.height()) as usize) < side {
        return Ok(None);
    }
    let rgb = img.thumbnail(side as u32, side as u32).into_rgb32f();
    let (w, h) = rgb.dimensions();
    let o = stackrr_core::Orientation::from_exif(m.orientation.unwrap_or(1));
    let image = Image { w: w as usize, h: h as usize, c: 3, data: rgb.into_raw() }.oriented(o);
    let full = (m.width.unwrap_or(w) as usize, m.height.unwrap_or(h) as usize);
    Ok(Some(Preview { size: o.display_size(full.0, full.1), bits: 8, frame: Frame::new(image, 8), icc: None, captured: m.time }))
}

pub struct AlignedSource {
    /// In the output's pixels, or in its CFA planes for a raw output.
    pub image: Image16,
    /// A raw source developed like the output, display orientation.
    pub developed: Option<Image>,
}

/// Warp source frame `path` onto an output: color frames into its pixels (cropped like the output),
/// raws into its CFA planes with the stack's hot and dead pixels fixed. `look` develops linear DNGs.
pub fn aligned_source(
    path: &Path,
    transform: &Transform,
    crop: Option<Rect>,
    raw: Option<(&RawEdit, &Defects)>,
    look: &Look,
) -> anyhow::Result<AlignedSource> {
    if let Some((edit, defects)) = raw {
        let mut file = stackrr_raw::decode(path)?;
        defects.fix(&mut file.image)?;
        let image = Image16::from_unit(&stackrr_raw::aligned_planes(&file.image, &edit.codec, transform)?);
        let developed = stackrr_raw::develop(&edit.raw(&image, &[(0, 0, image.w, image.h)])?, &edit.look, None)?;
        return Ok(AlignedSource { image, developed: Some(developed.oriented(edit.orientation)) });
    }
    let f = stackrr_raw::load_frame(path, look)?;
    let warped = stackrr_core::align::warp(&f.image, transform, Kernel::Cubic);
    let warped = match crop {
        Some(r) => warped.cropped(r),
        None => warped,
    };
    Ok(AlignedSource { image: Image16::from_unit(&warped), developed: None })
}

/// Source frame `path` aligned onto an output like [`aligned_source`], but only the parts inside
/// canvas rectangles `rects`, as shown (developed for raws). `origin` is the output's canvas
/// position. Each part comes with the canvas rectangle it covers, `None` outside the output.
pub fn aligned_regions(
    path: &Path,
    transform: &Transform,
    crop: Option<Rect>,
    raw: Option<(&RawEdit, &Defects)>,
    look: &Look,
    origin: (i32, i32),
    rects: &[Rect],
) -> anyhow::Result<Vec<Option<(Image, Rect)>>> {
    if let Some((edit, defects)) = raw {
        let mut file = stackrr_raw::decode(path)?;
        defects.fix(&mut file.image)?;
        // only the planes under the rectangles, with the margin development reads around them
        let (pw, ph) = (file.image.width / 2, file.image.height / 2);
        let mut planes = Image16::new(pw, ph, 4);
        for r in rects {
            let Some(pr @ (x0, y0, x1, _)) = edit.plane_rect(*r, stackrr_raw::DEVELOP_MARGIN / 2 + 2, (pw, ph)) else { continue };
            let part = Image16::from_unit(&stackrr_raw::aligned_planes_region(&file.image, &edit.codec, transform, pr)?);
            for (row, y) in part.data.chunks(part.w * 4).zip(y0..) {
                planes.data[(y * pw + x0) * 4..(y * pw + x1) * 4].copy_from_slice(row);
            }
        }
        return Ok(rects.iter().map(|r| edit.develop_canvas(&planes, *r)).collect());
    }
    let f = stackrr_raw::load_frame(path, look)?;
    let warped = stackrr_core::align::warp(&f.image, transform, Kernel::Cubic);
    let warped = match crop {
        Some(r) => warped.cropped(r),
        None => warped,
    };
    Ok(rects
        .iter()
        .map(|r| {
            let local = Rect { x1: r.x1 - origin.0, y1: r.y1 - origin.1, x2: r.x2 - origin.0, y2: r.y2 - origin.1 };
            let (x1, y1, x2, y2) = local.clip(warped.w, warped.h)?;
            let clip = Rect { x1: x1 as i32, y1: y1 as i32, x2: x2 as i32, y2: y2 as i32 };
            Some((warped.cropped(clip), Rect { x1: clip.x1 + origin.0, y1: clip.y1 + origin.1, x2: clip.x2 + origin.0, y2: clip.y2 + origin.1 }))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const SUB: u32 = 0xfff0_0000;

    /// A little-endian TIFF of `ifds` as (tag, LONG) entries, where `SUB + i` stands for the offset
    /// of IFD `i`. Only IFD 0 is in the chain.
    fn tiff(ifds: &[&[(u16, u32)]]) -> Vec<u8> {
        let mut offsets = Vec::new();
        let mut at = 8;
        for ifd in ifds {
            offsets.push(at);
            at += 2 + 12 * ifd.len() as u32 + 4;
        }
        let mut v = b"II*\0".to_vec();
        v.extend(8u32.to_le_bytes());
        for ifd in ifds {
            v.extend((ifd.len() as u16).to_le_bytes());
            for &(tag, value) in *ifd {
                let value = if value >= SUB { offsets[(value - SUB) as usize] } else { value };
                v.extend(tag.to_le_bytes());
                v.extend(4u16.to_le_bytes());
                v.extend(1u32.to_le_bytes());
                v.extend(value.to_le_bytes());
            }
            v.extend(0u32.to_le_bytes());
        }
        v
    }

    #[test]
    fn the_raw_ifd_is_found_like_rawler_finds_it() {
        let photometric = |ifds: &[&[(u16, u32)]]| raw_photometric(Cursor::new(tiff(ifds)));
        let preview: &[(u16, u32)] = &[(254, 1), (259, 7), (262, 6), (330, SUB + 1)];
        // Apple: a preview in IFD 0, the raw in a SubIFD
        assert_eq!(photometric(&[preview, &[(254, 0), (259, 7), (262, 34892)]]), Some(34892));
        assert_eq!(photometric(&[preview, &[(254, 0), (259, 7), (262, 32803)]]), Some(32803));
        // Samsung: the raw in IFD 0
        assert_eq!(photometric(&[&[(254, 0), (259, 7), (262, 34892), (330, SUB + 1)], &[(254, 1), (259, 7), (262, 6)]]), Some(34892));
        // reduced resolution only, an IFD that is its own SubIFD, not a TIFF
        assert_eq!(photometric(&[&[(254, 1), (259, 7), (262, 34892)]]), None);
        assert_eq!(photometric(&[&[(330, SUB)]]), None);
        assert_eq!(raw_photometric(Cursor::new(b"not a TIFF".to_vec())), None);
    }

    /// Linear DNGs in the folder `STACKRR_PHONES` names stack as images on a canvas of their
    /// developed size, or are refused for what rawler misreads.
    #[test]
    fn phone_linear_dngs_render_on_their_canvas() {
        let Some(dir) = std::env::var_os("STACKRR_PHONES") else { return };
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| is_linear_dng(p)).collect();
        files.sort();
        let settings = crate::settings::StackSettings::default();
        for p in files {
            assert!(!stacks_as_raw(&p));
            let mut stack = match crate::stack::Stack::open(vec![p.clone(), p.clone()], 512, PreviewKind::Developed, &settings, &()) {
                Ok(s) => s,
                Err(e) => {
                    assert!(format!("{e:#}").contains("restart markers"), "{}: {e:#}", p.display());
                    continue;
                }
            };
            let out = stack.render(&settings, &[0, 1], &()).unwrap();
            eprintln!("{:<32} {:?} on a {:?} canvas", p.file_name().unwrap().to_string_lossy(), out.size(), stack.size);
            assert!(!stack.raw && out.raw.is_none());
            assert_eq!(out.size(), stack.size, "{}", p.display());
        }
    }
}
