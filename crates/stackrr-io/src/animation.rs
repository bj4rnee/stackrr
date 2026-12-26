//! Animations of RGB frames with their durations in milliseconds: looping animated WebP (libwebp),
//! looping GIF with a palette shared by all frames and dithering (imagequant), and H.264 MP4
//! (`mp4.rs`).

use crate::save::{to_u8, write_atomic};
use anyhow::{Context, Result, bail, ensure};
use libwebp_sys as webp;
use stackrr_core::Image;
use std::borrow::Cow;
use std::io::Write;
use std::mem::MaybeUninit;
use std::path::Path;

/// Lossy WebP quality, 0 to 100.
pub const WEBP_QUALITY: f32 = 95.0;

/// Write `frames` as an animation. Format follows the extension (`.webp`, `.mp4` or `.gif`).
pub fn save_animation(frames: &[(Image, u32)], path: &Path) -> Result<()> {
    ensure!(!frames.is_empty(), "no frames");
    ensure!(frames.iter().all(|(f, _)| f.c == 3 && (f.w, f.h) == (frames[0].0.w, frames[0].0.h)), "frames differ in size");
    match path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).as_deref() {
        Some("webp") => {
            let bytes = encode_webp(frames, WEBP_QUALITY)?;
            write_atomic(path, |f| Ok(f.write_all(&bytes)?))
        }
        Some("gif") => save_gif(frames, path),
        Some("mp4") => crate::mp4::save_mp4(frames, path),
        _ => bail!("unsupported animation format: {} (webp, mp4 or gif)", path.display()),
    }
}

fn rgb8(img: &Image) -> Vec<u8> {
    img.data.iter().map(|&v| to_u8(v, true)).collect()
}

struct AnimEncoder(*mut webp::WebPAnimEncoder);

impl Drop for AnimEncoder {
    fn drop(&mut self) {
        unsafe { webp::WebPAnimEncoderDelete(self.0) }
    }
}

impl AnimEncoder {
    fn error(&self, what: &str) -> anyhow::Error {
        let msg = unsafe { webp::WebPAnimEncoderGetError(self.0) };
        let msg = if msg.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        anyhow::anyhow!("WebP {what}: {msg}")
    }
}

fn encode_webp(frames: &[(Image, u32)], quality: f32) -> Result<Vec<u8>> {
    let (w, h) = (frames[0].0.w as i32, frames[0].0.h as i32);
    let mux_abi = webp::WEBP_MUX_ABI_VERSION as i32;
    let enc_abi = webp::WEBP_ENCODER_ABI_VERSION as i32;
    let mut opts = MaybeUninit::<webp::WebPAnimEncoderOptions>::zeroed();
    ensure!(unsafe { webp::WebPAnimEncoderOptionsInitInternal(opts.as_mut_ptr(), mux_abi) } != 0, "libwebp version mismatch");
    let mut opts = unsafe { opts.assume_init() };
    opts.anim_params.loop_count = 0;
    let enc = AnimEncoder(unsafe { webp::WebPAnimEncoderNewInternal(w, h, &opts, mux_abi) });
    ensure!(!enc.0.is_null(), "WebP encoder for {w}\u{d7}{h} failed");

    let mut config = MaybeUninit::<webp::WebPConfig>::zeroed();
    ensure!(
        unsafe { webp::WebPConfigInitInternal(config.as_mut_ptr(), webp::WebPPreset::WEBP_PRESET_PHOTO, quality, enc_abi) } != 0,
        "libwebp version mismatch"
    );
    let mut config = unsafe { config.assume_init() };
    config.method = 5;
    config.use_sharp_yuv = 1;
    config.thread_level = 1;
    ensure!(unsafe { webp::WebPValidateConfig(&config) } != 0, "invalid WebP configuration");

    let mut t = 0i32;
    for (img, ms) in frames {
        let rgb = rgb8(img);
        let mut pic = MaybeUninit::<webp::WebPPicture>::zeroed();
        ensure!(unsafe { webp::WebPPictureInitInternal(pic.as_mut_ptr(), enc_abi) } != 0, "libwebp version mismatch");
        let mut pic = unsafe { pic.assume_init() };
        pic.width = w;
        pic.height = h;
        pic.use_argb = 1;
        let ok = unsafe { webp::WebPPictureImportRGB(&mut pic, rgb.as_ptr(), w * 3) } != 0
            && unsafe { webp::WebPAnimEncoderAdd(enc.0, &mut pic, t, &config) } != 0;
        unsafe { webp::WebPPictureFree(&mut pic) };
        if !ok {
            return Err(enc.error("frame"));
        }
        t += *ms as i32;
    }
    if unsafe { webp::WebPAnimEncoderAdd(enc.0, std::ptr::null_mut(), t, std::ptr::null()) } == 0 {
        return Err(enc.error("end"));
    }
    let mut data = webp::WebPData::default();
    if unsafe { webp::WebPAnimEncoderAssemble(enc.0, &mut data) } == 0 {
        return Err(enc.error("assembly"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(data.bytes, data.size) }.to_vec();
    unsafe { webp::WebPDataClear(&mut data) };
    Ok(bytes)
}

fn save_gif(frames: &[(Image, u32)], path: &Path) -> Result<()> {
    let (w, h) = (frames[0].0.w, frames[0].0.h);
    ensure!(w <= u16::MAX as usize && h <= u16::MAX as usize, "{w}\u{d7}{h} is too large for a GIF");
    let rgba: Vec<Vec<imagequant::RGBA>> =
        frames.iter().map(|(f, _)| rgb8(f).chunks(3).map(|p| imagequant::RGBA::new(p[0], p[1], p[2], 255)).collect()).collect();
    let mut attr = imagequant::new();
    attr.set_speed(4)?;
    let mut hist = imagequant::Histogram::new(&attr);
    for px in &rgba {
        hist.add_image(&attr, &mut attr.new_image_borrowed(px, w, h, 0.0)?)?;
    }
    let mut quant = hist.quantize(&attr)?;
    quant.set_dithering_level(1.0)?;
    write_atomic(path, |file| {
        let mut enc = gif::Encoder::new(file, w as u16, h as u16, &[]).context("GIF header")?;
        enc.set_repeat(gif::Repeat::Infinite)?;
        for (px, (_, ms)) in rgba.iter().zip(frames) {
            let (palette, indices) = quant.remapped(&mut attr.new_image_borrowed(px, w, h, 0.0)?)?;
            let frame = gif::Frame {
                width: w as u16,
                height: h as u16,
                delay: (*ms / 10) as u16,
                palette: Some(palette.iter().flat_map(|c| [c.r, c.g, c.b]).collect()),
                buffer: Cow::Owned(indices),
                ..gif::Frame::default()
            };
            enc.write_frame(&frame)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<(Image, u32)> {
        let (w, h) = (24, 16);
        (0..3)
            .map(|k| {
                let data = (0..w * h * 3).map(|i| ((i / 3) % w) as f32 / w as f32 * (k + 1) as f32 / 3.0).collect();
                (Image { w, h, c: 3, data }, if k == 2 { 2000 } else { 120 })
            })
            .collect()
    }

    #[test]
    fn webp_is_an_animation() {
        let bytes = encode_webp(&frames(), WEBP_QUALITY).unwrap();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WEBP");
        assert_eq!(bytes.windows(4).filter(|w| w == b"ANMF").count(), 3);
    }

    #[test]
    fn gif_keeps_frames_and_delays() {
        let path = std::env::temp_dir().join(format!("stackrr-anim-test-{}.gif", std::process::id()));
        save_animation(&frames(), &path).unwrap();
        let mut dec = gif::DecodeOptions::new().read_info(std::fs::File::open(&path).unwrap()).unwrap();
        let mut delays = Vec::new();
        while let Some(f) = dec.read_next_frame().unwrap() {
            delays.push(f.delay);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(delays, [12, 12, 200]);
    }
}
