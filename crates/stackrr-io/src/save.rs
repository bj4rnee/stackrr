use crate::metadata::{Metadata, encode};
use anyhow::{Context, Result, bail};
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageBuffer, ImageEncoder, Luma};
use stackrr_core::{Image, Plane16};
use std::fs::File;
use std::io::{BufWriter, Seek, Write};
use std::path::Path;
use tiff::encoder::{DirectoryEncoder, TiffEncoder, TiffKindStandard, colortype};
use tiff::tags::{Tag, Type};

#[derive(Clone, Copy, Debug, Default)]
pub struct SaveOptions<'a> {
    /// 8 or 16.
    pub bits: u8,
    /// 8-bit output rounds instead of truncating `v16 / 257`.
    pub round8: bool,
    pub icc: Option<&'a [u8]>,
    pub metadata: Option<&'a Metadata>,
    pub software: Option<&'a str>,
}

/// A new file at `path`, after removing what is there: a leftover temp file, or a link someone placed
/// there, which is removed itself and never written through.
pub fn create_new(path: &Path) -> Result<File> {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("removing {}", path.display()));
    }
    File::options().write(true).create_new(true).open(path).with_context(|| format!("creating {}", path.display()))
}

/// Write `path` through a hidden file in the same folder that replaces it once complete, so other
/// programs never see a partial file.
pub fn write_atomic<T>(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> Result<T>) -> Result<T> {
    let name = path.file_name().with_context(|| format!("{} has no file name", path.display()))?.to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.partial"));
    // hidden one means nothing to the user
    let mut file = BufWriter::new(create_new(&tmp).with_context(|| match path.parent().filter(|d| !d.as_os_str().is_empty() && !d.is_dir()) {
        Some(d) => format!("writing {}: the folder {} does not exist", path.display(), d.display()),
        None => format!("writing {}", path.display()),
    })?);
    let written = write(&mut file).and_then(|v| {
        // the last buffered bytes go out here: failing to write them is an error, never a short file
        file.into_inner().map_err(|e| e.into_error()).with_context(|| format!("writing {}", tmp.display()))?;
        Ok(v)
    });
    match written {
        Ok(v) => {
            std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
            Ok(v)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Save RGB or RGBA as 8 or 16 bit (TIFF, PNG or JPEG by extension) with ICC profile and
/// metadata.
pub fn save_image(img: &Image, path: &Path, opts: &SaveOptions) -> Result<()> {
    assert!(img.c == 3 || img.c == 4);
    let alpha = img.c == 4;
    let (w, h) = (img.w as u32, img.h as u32);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if alpha && !matches!(ext.as_str(), "tif" | "tiff" | "png") {
        bail!("{} cannot store transparency", path.display());
    }
    write_atomic(path, |file| match (ext.as_str(), opts.bits) {
        ("tif" | "tiff", 8) => write_tiff::<colortype::RGB8, _>(file, w, h, &to_rgb8(img, opts.round8), alpha, opts),
        ("tif" | "tiff", 16) => write_tiff::<colortype::RGB16, _>(file, w, h, &to_rgb16(img), alpha, opts),
        ("png", 8) => put(
            PngEncoder::new(file),
            &to_rgb8(img, opts.round8),
            w,
            h,
            if alpha { ExtendedColorType::Rgba8 } else { ExtendedColorType::Rgb8 },
            opts,
            false,
        ),
        ("png", 16) => {
            let bytes: Vec<u8> = to_rgb16(img).iter().flat_map(|v| v.to_ne_bytes()).collect();
            put(PngEncoder::new(file), &bytes, w, h, if alpha { ExtendedColorType::Rgba16 } else { ExtendedColorType::Rgb16 }, opts, false)
        }
        ("jpg" | "jpeg", _) => {
            put(image::codecs::jpeg::JpegEncoder::new_with_quality(file, 95), &to_rgb8(img, opts.round8), w, h, ExtendedColorType::Rgb8, opts, true)
        }
        (_, 8 | 16) => bail!("unsupported output format: {}", path.display()),
        (_, b) => bail!("unsupported bit depth {b}"),
    })
}

#[inline]
pub fn to_u8(v: f32, round: bool) -> u8 {
    let v = v.clamp(0.0, 1.0);
    if round { (v * 255.0 + 0.5) as u8 } else { (((v * 65535.0 + 0.5) as u32) / 257) as u8 }
}

fn to_rgb8(img: &Image, round: bool) -> Vec<u8> {
    img.data.iter().map(|&v| to_u8(v, round)).collect()
}

fn to_rgb16(img: &Image) -> Vec<u16> {
    img.data.iter().map(|&v| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).collect()
}

fn put<E: ImageEncoder>(mut e: E, data: &[u8], w: u32, h: u32, ct: ExtendedColorType, opts: &SaveOptions, jpeg: bool) -> Result<()> {
    if let Some(p) = opts.icc {
        e.set_icc_profile(p.to_vec()).map_err(|e| anyhow::anyhow!("ICC profile: {e}"))?;
    }
    if let Some(blob) = opts.metadata.and_then(|m| m.blob(w, h, jpeg)) {
        e.set_exif_metadata(blob).map_err(|e| anyhow::anyhow!("EXIF: {e}"))?;
    }
    e.write_image(data, w, h, ct)?;
    Ok(())
}

/// Write tags with raw typed values, each value word-aligned.
fn write_raw<W: Write + Seek>(dir: &mut DirectoryEncoder<'_, W, TiffKindStandard>, values: impl Iterator<Item = (u16, Type, Vec<u8>)>) -> Result<()> {
    let mut entries = tiff::Directory::empty();
    for (tag, ty, bytes) in values {
        let offset = dir.write_data(&[] as &[u8])?;
        if offset % 2 == 1 {
            dir.write_data(&[0u8] as &[u8])?;
        }
        let entry = dir.write_entry_bytes(ty, &bytes)?;
        entries.extend([(Tag::from_u16_exhaustive(tag), entry)]);
    }
    dir.extend_from(&entries);
    Ok(())
}

fn fields<'a>(fields: impl Iterator<Item = &'a exif::Field>) -> impl Iterator<Item = (u16, Type, Vec<u8>)> {
    fields.filter_map(|f| encode(&f.value).map(|(ty, bytes)| (f.tag.number(), ty, bytes)))
}

fn write_tiff<C, W>(out: W, w: u32, h: u32, data: &[C::Inner], alpha: bool, opts: &SaveOptions) -> Result<()>
where
    C: colortype::ColorType,
    [C::Inner]: tiff::encoder::TiffValue,
    W: Write + Seek,
{
    let mut enc = TiffEncoder::new(out)?;
    let exif = match opts.metadata.filter(|m| m.exif().next().is_some()) {
        Some(m) => {
            let mut dir = enc.extra_directory()?;
            write_raw(&mut dir, fields(m.exif()))?;
            Some(dir.finish_with_offsets()?.offset)
        }
        None => None,
    };
    let mut image = enc.new_image::<C>(w, h)?;
    if alpha {
        image.extra_samples(&[tiff::tags::ExtraSamples::UnassociatedAlpha])?;
    }
    let dir = image.encoder();
    if let Some(p) = opts.icc {
        write_raw(dir, std::iter::once((Tag::IccProfile.to_u16(), Type::UNDEFINED, p.to_vec())))?;
    }
    if let Some(s) = opts.software {
        dir.write_tag(Tag::Software, s)?;
    }
    if let Some(m) = opts.metadata {
        write_raw(dir, fields(m.ifd0()))?;
    }
    if let Some(offset) = exif {
        dir.write_tag(Tag::ExifDirectory, offset)?;
    }
    image.write_data(data)?;
    Ok(())
}

pub fn save_gray16(p: &Plane16, path: &Path) -> Result<()> {
    let img = ImageBuffer::<Luma<u16>, _>::from_raw(p.w as u32, p.h as u32, p.data.clone()).context("plane size")?;
    let format = image::ImageFormat::from_path(path)?;
    write_atomic(path, |file| img.write_to(file, format).with_context(|| format!("writing {}", path.display())))
}
