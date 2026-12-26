use crate::decode::{RawFile, crop_rect};
use crate::develop::develop_binned;
use crate::look::Look;
use anyhow::Result;
use rawler::RawImage;
use rawler::RawImageData;
use rawler::dng::writer::DngWriter;
use rawler::dng::{CropMode, DNG_VERSION_V1_4, DngCompression, DngPhotometricConversion};
use rawler::formats::tiff::writer::DirectoryWriter;
use rawler::formats::tiff::{CompressionMethod, PhotometricInterpretation, PreviewColorSpace, Rational, SRational, Value};
use rawler::imgop::{Dim2, Point, Rect as RawRect};
use rawler::rawimage::{BlackLevel, RawPhotometricInterpretation, WhiteLevel};
use rawler::tags::{DngTag, ExifTag, TiffCommonTag};
use stackrr_core::{Image, Rect};
use std::path::Path;

/// Color and profile tags copied from a DNG source's root IFD.
const ROOT_COPY: &[u16] = &[
    0xc621, 0xc622, 0xc623, 0xc624, 0xc625, 0xc626, 0xc627, 0xc628, 0xc629, 0xc62a, 0xc62b, 0xc62c, 0xc62e, 0xc62f, 0xc630, 0xc633, 0xc65a, 0xc65b,
    0xc6bf, 0xc6f3, 0xc6f4, 0xc6f6, 0xc6f8, 0xc6f9, 0xc6fa, 0xc6fb, 0xc6fc, 0xc6fd, 0xc6fe, 0xc714, 0xc715, 0xc725, 0xc726, 0xc761, 0xc7a3, 0xc7a4,
    0xc7a5, 0xc7a6, 0xcd31, 0xcd32, 0xcd33, 0xcd34, 0xcd35, 0xcd36, 0xcd37,
];

/// Raw IFD tags copied when the output keeps the source's raw geometry: opcode lists,
/// BayerGreenSplit, ChromaBlurRadius, AntiAliasStrength, NoiseProfile.
const RAW_COPY: &[u16] = &[0xc740, 0xc741, 0xc74e, 0xc62d, 0xc631, 0xc632, 0xc761];

const NOISE_PROFILE: u16 = 0xc761;

/// BaselineExposure of LinearRaw output from sources without one: Hardcode Adobes value for the OM-1.
/// Mixed results in raw viewers... Apples RAW engine renders mosaics of cameras it knows with own value
/// but takes LinearRaw at face value. E.g. darktable ignores it.
const LINEAR_BASELINE_EXPOSURE: SRational = SRational { n: 37, d: 100 };

pub struct DngOut<'a> {
    pub source: &'a RawFile,
    /// Rendering of the embedded previews.
    pub look: Look,
    pub software: String,
    /// Copy the source's raw IFD tags (valid while the output keeps the raw geometry).
    pub copy_raw_tags: bool,
    pub description: Option<String>,
}

fn raw_rect(r: Rect) -> RawRect {
    RawRect::new(Point::new(r.x1.max(0) as usize, r.y1.max(0) as usize), Dim2::new(r.width().max(0) as usize, r.height().max(0) as usize))
}

fn to_rgb8(img: &Image) -> image::DynamicImage {
    let data = img.data.iter().map(|&v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_raw(img.w as u32, img.h as u32, data).expect("buffer size"))
}

fn jpeg(img: &image::DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality))?;
    Ok(buf)
}

/// Tags of a strip holding a baseline JPEG (4:4:4 YCbCr) of `img`, written at `offset`.
fn jpeg_ifd(ifd: &mut DirectoryWriter, img: &image::DynamicImage, offset: u32, len: usize) {
    ifd.add_tag(TiffCommonTag::ImageWidth, img.width());
    ifd.add_tag(TiffCommonTag::ImageLength, img.height());
    ifd.add_tag(TiffCommonTag::BitsPerSample, [8u16, 8, 8]);
    ifd.add_tag(TiffCommonTag::Compression, CompressionMethod::ModernJPEG);
    ifd.add_tag(TiffCommonTag::PhotometricInt, PhotometricInterpretation::YCbCr);
    ifd.add_tag(TiffCommonTag::SamplesPerPixel, 3u16);
    ifd.add_tag(TiffCommonTag::RowsPerStrip, img.height());
    ifd.add_tag(TiffCommonTag::StripOffsets, offset);
    ifd.add_tag(TiffCommonTag::StripByteCounts, len as u32);
    ifd.add_tag(ExifTag::PlanarConfiguration, 1u16);
    ifd.add_tag(ExifTag::YCbCrSubSampling, [1u16, 1]);
    ifd.add_tag(ExifTag::YCbCrPositioning, 1u16);
    ifd.add_tag(ExifTag::ReferenceBlackWhite, [0, 255, 128, 255, 128, 255].map(|v| Rational::new(v, 1)).as_slice());
    ifd.add_tag(DngTag::PreviewColorSpace, PreviewColorSpace::SRgb);
}

/// Write a stacked raw (the mosaic from [`stacked_raw`] or LinearRaw from [`crate::linear`]) as a
/// DNG with a JPEG thumbnail and preview.
pub fn write_cfa_dng(path: &Path, image: &RawImage, out: &DngOut) -> Result<()> {
    stackrr_io::write_atomic(path, |file| write_dng(file, image, out))
}

fn write_dng(file: &mut std::io::BufWriter<std::fs::File>, image: &RawImage, out: &DngOut) -> Result<()> {
    let mut dng = DngWriter::new(file, DNG_VERSION_V1_4)?;
    let preview = develop_binned(image, &out.look, Some(1024)).map(|p| to_rgb8(&p)).ok();
    let thumb = match &preview {
        Some(p) => p.resize(256, 256, image::imageops::FilterType::Lanczos3),
        None => image::DynamicImage::new_rgb8(256, 192),
    };
    let data = jpeg(&thumb, 90)?;
    let offset = dng.dng.write_data(&data)?;
    dng.root_ifd_mut().add_tag(TiffCommonTag::NewSubFileType, 1u32);
    jpeg_ifd(dng.root_ifd_mut(), &thumb, offset, data.len());
    {
        let mut raw = dng.subframe(0);
        raw.raw_image(image, CropMode::Best, DngCompression::Lossless, DngPhotometricConversion::Original, 1)?;
        let keep = |t: &u16| RAW_COPY.contains(t) && (out.copy_raw_tags || *t == NOISE_PROFILE);
        let tags: Vec<(u16, Value)> = out.source.dng_raw.iter().filter(|(t, _)| keep(t)).cloned().collect();
        raw.ifd_mut().copy_with_override(tags.iter().map(|(t, v)| (t, v)));
        raw.finalize()?;
    }
    if let Some(p) = &preview {
        let data = jpeg(p, 85)?;
        let offset = dng.dng.write_data(&data)?;
        let mut pv = dng.subframe(1);
        jpeg_ifd(pv.ifd_mut(), p, offset, data.len());
        pv.finalize()?;
    }
    dng.load_base_tags(image)?;
    dng.load_metadata(&out.source.metadata)?;
    if !dng.root_ifd().contains(ExifTag::Orientation) {
        dng.root_ifd_mut().add_tag(ExifTag::Orientation, out.source.orientation() as u16);
    }
    let root: Vec<(u16, Value)> = out.source.dng_root.iter().filter(|(t, _)| ROOT_COPY.contains(t)).cloned().collect();
    dng.root_ifd_mut().copy_with_override(root.iter().map(|(t, v)| (t, v)));
    if image.photometric == RawPhotometricInterpretation::LinearRaw && !dng.root_ifd().contains(DngTag::BaselineExposure) {
        dng.root_ifd_mut().add_tag(DngTag::BaselineExposure, LINEAR_BASELINE_EXPOSURE);
    }
    if let Some(x) = &out.source.xpacket {
        dng.xpacket(x)?;
    }
    if let Some(d) = &out.description {
        dng.root_ifd_mut().add_tag(ExifTag::ImageDescription, d.as_str());
    }
    dng.root_ifd_mut().add_tag(TiffCommonTag::Software, out.software.as_str());
    dng.close()?;
    Ok(())
}

/// The source raw with a stacked mosaic in place of its data. `scale` multiplies black and white
/// levels (the mosaic was written times `scale`); `crop` (mosaic coordinates) is intersected with the
/// source crop and aligned to the 2x2 pattern.
pub fn stacked_raw(source: &RawImage, mosaic: Vec<u16>, scale: f32, crop: Option<Rect>) -> RawImage {
    let mut img = source.clone();
    img.data = RawImageData::Integer(mosaic);
    img.bps = 16;
    let bl: Vec<u32> = img.blacklevel.as_vec().iter().map(|v| (v * scale).round() as u32).collect();
    let (bw, bh, bc) = (img.blacklevel.width, img.blacklevel.height, img.blacklevel.cpp);
    img.blacklevel = BlackLevel::new(&bl, bw, bh, bc);
    img.whitelevel = WhiteLevel::new(img.whitelevel.0.iter().map(|v| ((*v as f32) * scale).round().min(65535.0) as u32).collect::<Vec<u32>>());
    let mut r = crop_rect(source);
    if let Some(c) = crop {
        r.x1 = r.x1.max(c.x1);
        r.y1 = r.y1.max(c.y1);
        r.x2 = r.x2.min(c.x2);
        r.y2 = r.y2.min(c.y2);
    }
    r.x1 += r.x1 & 1;
    r.y1 += r.y1 & 1;
    r.x2 -= (r.x2 - r.x1) & 1;
    r.y2 -= (r.y2 - r.y1) & 1;
    img.crop_area = Some(raw_rect(r));
    img
}
