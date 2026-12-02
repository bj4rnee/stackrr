//! Images for the model: downscaled or composed, encoded and ready for a tool result.

use anyhow::Result;
use base64::Engine;
use rmcp::model::ContentBlock;
use serde_json::{Value, json};
use stackrr_core::Image;
use stackrr_core::resample::{Kernel, fit_within, resize_to};
use stackrr_io::save::to_u8;

/// Claude counts about one token per 750 pixels of an image.
pub fn tokens(w: usize, h: usize) -> usize {
    (w * h).div_ceil(750)
}

/// An encoded image with what the model should know about it.
pub struct Picture {
    pub block: ContentBlock,
    pub w: usize,
    pub h: usize,
}

impl Picture {
    pub fn info(&self) -> Value {
        json!({ "size": [self.w, self.h], "tokens": tokens(self.w, self.h) })
    }
}

fn rgb8(img: &Image) -> Vec<u8> {
    if img.c >= 3 {
        img.data.chunks(img.c).flat_map(|p| [to_u8(p[0], true), to_u8(p[1], true), to_u8(p[2], true)]).collect()
    } else {
        img.data.iter().flat_map(|&v| [to_u8(v, true); 3]).collect()
    }
}

fn block(bytes: &[u8], mime: &str) -> ContentBlock {
    ContentBlock::image(base64::engine::general_purpose::STANDARD.encode(bytes), mime)
}

/// `img` fitted within `side` pixels as a JPEG: overviews, where a little compression is fine.
pub fn jpeg(img: &Image, side: usize) -> Result<Picture> {
    let (w, h) = fit_within(img.w, img.h, side);
    let small = if (w, h) == (img.w, img.h) { img.clone() } else { resize_to(img, w, h, Kernel::Lanczos3) };
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90).encode(&rgb8(&small), w as u32, h as u32, image::ExtendedColorType::Rgb8)?;
    Ok(Picture { block: block(&buf, "image/jpeg"), w, h })
}

/// `img` as it is, losslessly: sheets, where grain and hairs are judged pixel by pixel.
pub fn png(img: &Image) -> Result<Picture> {
    use image::ImageEncoder;
    let mut buf = Vec::new();
    image::codecs::png::PngEncoder::new(&mut buf).write_image(&rgb8(img), img.w as u32, img.h as u32, image::ExtendedColorType::Rgb8)?;
    Ok(Picture { block: block(&buf, "image/png"), w: img.w, h: img.h })
}
