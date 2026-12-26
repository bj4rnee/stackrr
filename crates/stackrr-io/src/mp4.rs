//! H.264 video in an MP4 file. OpenH264 encodes
//! at a fixed quantizer in High profile, BT.709 limited range, 25 frames per second. Frames
//! longer than 40 ms repeat.

use crate::save::write_atomic;
use anyhow::{Result, bail, ensure};
use openh264_sys2 as oh;
use stackrr_core::Image;
use std::io::Write;
use std::mem::MaybeUninit;
use std::path::Path;

pub const FPS: u32 = 25;
/// Fixed quantizer, 0 to 51: low enough that a sweep looks like its frames, files of about 1 MB.
const QP: i32 = 14;
/// Media time units per second, 512 per frame at 25 fps.
const TIMESCALE: u32 = 12800;
/// OpenH264 encodes up to level 5.2.
const MAX_SIDE: (usize, usize) = (3840, 2160);

/// Write `frames` with their durations in milliseconds as an MP4. Odd sizes lose their last
/// column or row, because 4:2:0 color needs even sizes.
pub fn save_mp4(frames: &[(Image, u32)], path: &Path) -> Result<()> {
    let bytes = encode_mp4(frames)?;
    write_atomic(path, |f| Ok(f.write_all(&bytes)?))
}

fn encode_mp4(frames: &[(Image, u32)]) -> Result<Vec<u8>> {
    let (w, h) = (frames[0].0.w & !1, frames[0].0.h & !1);
    ensure!(w >= 16 && h >= 16, "{}\u{d7}{} is too small for a video", frames[0].0.w, frames[0].0.h);
    let (long, short) = (w.max(h), w.min(h));
    ensure!(long <= MAX_SIDE.0 && short <= MAX_SIDE.1, "{w}\u{d7}{h} is too large for a video ({}\u{d7}{} at most)", MAX_SIDE.0, MAX_SIDE.1);
    let mut enc = Encoder::new(w, h)?;
    let mut track = Track::default();
    for (img, ms) in frames {
        let yuv = i420(img, w, h);
        for _ in 0..repeats(*ms) {
            match enc.encode(&yuv, w, h)? {
                Some(sample) => track.push(sample),
                None => track.extend_last()?,
            }
        }
    }
    track.mp4(w, h)
}

/// Frames at [`FPS`] that show an image for `ms` milliseconds, at least one.
fn repeats(ms: u32) -> usize {
    ((ms as f64 * FPS as f64 / 1000.0).round() as usize).max(1)
}

/// The top left `w x h` of `img` as 8-bit Y, Cb and Cr planes, BT.709 limited range, chroma
/// averaged over 2x2 pixels.
fn i420(img: &Image, w: usize, h: usize) -> Vec<u8> {
    let (cw, ch) = (w / 2, h / 2);
    let mut out = vec![0u8; w * h + 2 * cw * ch];
    let (y_plane, c_planes) = out.split_at_mut(w * h);
    let (cb_plane, cr_plane) = c_planes.split_at_mut(cw * ch);
    let px = |x: usize, y: usize| {
        let i = (y * img.w + x) * img.c;
        let [r, g, b] = [0, 1, 2].map(|k| img.data[i + k].clamp(0.0, 1.0));
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        (luma, (b - luma) / 1.8556, (r - luma) / 1.5748)
    };
    let q = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u8;
    for cy in 0..ch {
        for cx in 0..cw {
            let (mut cb, mut cr) = (0.0, 0.0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (x, y) = (2 * cx + dx, 2 * cy + dy);
                let (l, b, r) = px(x, y);
                y_plane[y * w + x] = q(16.0 + 219.0 * l);
                cb += b;
                cr += r;
            }
            cb_plane[cy * cw + cx] = q(128.0 + 224.0 * cb / 4.0);
            cr_plane[cy * cw + cx] = q(128.0 + 224.0 * cr / 4.0);
        }
    }
    out
}

/// One encoded frame: its NAL units without start codes.
struct Sample {
    nals: Vec<Vec<u8>>,
}

struct Encoder(*mut oh::ISVCEncoder);

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            if let Some(uninit) = (**self.0).Uninitialize {
                uninit(self.0);
            }
            oh::source::APILoader::WelsDestroySVCEncoder(self.0);
        }
    }
}

impl Encoder {
    fn new(w: usize, h: usize) -> Result<Self> {
        let mut ptr: *mut oh::ISVCEncoder = std::ptr::null_mut();
        ensure!(unsafe { oh::source::APILoader::WelsCreateSVCEncoder(&mut ptr) } == 0 && !ptr.is_null(), "H.264 encoder failed to start");
        let enc = Self(ptr);
        let vt = unsafe { &**ptr };
        let (Some(defaults), Some(init), Some(set_option)) = (vt.GetDefaultParams, vt.InitializeExt, vt.SetOption) else {
            bail!("H.264 encoder is incomplete");
        };
        let mut quiet = oh::WELS_LOG_QUIET;
        unsafe { set_option(ptr, oh::ENCODER_OPTION_TRACE_LEVEL, (&raw mut quiet).cast()) };
        // Zeroed like the C API expects, then filled with the library defaults
        let mut p = unsafe { MaybeUninit::<oh::SEncParamExt>::zeroed().assume_init() };
        ensure!(unsafe { defaults(ptr, &mut p) } == 0, "H.264 encoder defaults failed");
        p.iUsageType = oh::CAMERA_VIDEO_REAL_TIME;
        p.iPicWidth = w as i32;
        p.iPicHeight = h as i32;
        p.iRCMode = oh::RC_OFF_MODE;
        p.fMaxFrameRate = FPS as f32;
        p.iSpatialLayerNum = 1;
        p.iTemporalLayerNum = 1;
        p.bEnableFrameSkip = false;
        p.bEnableDenoise = false;
        p.bEnableAdaptiveQuant = true;
        // Seeking in long sweeps without growing short clips
        p.uiIntraPeriod = 10 * FPS;
        // One thread and one slice: the same file on every run
        p.iMultipleThreadIdc = 1;
        p.iComplexityMode = oh::HIGH_COMPLEXITY;
        p.iEntropyCodingModeFlag = 1;
        p.iLoopFilterDisableIdc = 0;
        let l = &mut p.sSpatialLayers[0];
        l.iVideoWidth = w as i32;
        l.iVideoHeight = h as i32;
        l.fFrameRate = FPS as f32;
        l.iDLayerQp = QP;
        l.uiProfileIdc = oh::PRO_HIGH;
        l.uiLevelIdc = oh::LEVEL_UNKNOWN;
        l.sSliceArgument.uiSliceMode = oh::SM_SINGLE_SLICE;
        l.sSliceArgument.uiSliceNum = 1;
        l.bVideoSignalTypePresent = true;
        l.bFullRange = false;
        l.bColorDescriptionPresent = true;
        l.uiColorPrimaries = 1;
        l.uiTransferCharacteristics = 1;
        l.uiColorMatrix = 1;
        ensure!(unsafe { init(ptr, &p) } == 0, "H.264 encoder rejected {w}\u{d7}{h}");
        Ok(enc)
    }

    /// Encode one I420 frame, `None` when the encoder skipped it.
    fn encode(&mut self, yuv: &[u8], w: usize, h: usize) -> Result<Option<Sample>> {
        let Some(encode) = (unsafe { (**self.0).EncodeFrame }) else { bail!("H.264 encoder is incomplete") };
        let base = yuv.as_ptr().cast_mut();
        let mut pic = unsafe { MaybeUninit::<oh::SSourcePicture>::zeroed().assume_init() };
        pic.iColorFormat = oh::videoFormatI420;
        pic.iPicWidth = w as i32;
        pic.iPicHeight = h as i32;
        pic.iStride = [w as i32, (w / 2) as i32, (w / 2) as i32, 0];
        // The encoder only reads the planes
        pic.pData = unsafe { [base, base.add(w * h), base.add(w * h + w * h / 4), std::ptr::null_mut()] };
        let mut info = unsafe { MaybeUninit::<oh::SFrameBSInfo>::zeroed().assume_init() };
        ensure!(unsafe { encode(self.0, &pic, &mut info) } == 0, "H.264 encoding failed");
        if info.eFrameType == oh::videoFrameTypeSkip {
            return Ok(None);
        }
        let mut nals = Vec::new();
        for layer in &info.sLayerInfo[..info.iLayerNum.max(0) as usize] {
            let mut at = layer.pBsBuf.cast_const();
            for i in 0..layer.iNalCount.max(0) as usize {
                let len = unsafe { *layer.pNalLengthInByte.add(i) }.max(0) as usize;
                let nal = unsafe { std::slice::from_raw_parts(at, len) };
                at = unsafe { at.add(len) };
                nals.push(strip_start_code(nal).to_vec());
            }
        }
        Ok((!nals.is_empty()).then_some(Sample { nals }))
    }
}

fn strip_start_code(nal: &[u8]) -> &[u8] {
    match nal {
        [0, 0, 0, 1, rest @ ..] | [0, 0, 1, rest @ ..] => rest,
        _ => nal,
    }
}

/// The video track: samples as 4-byte length prefixed NAL units, parameter sets apart.
#[derive(Default)]
struct Track {
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    data: Vec<u8>,
    sizes: Vec<u32>,
    /// Frames each sample lasts.
    frames: Vec<u32>,
    /// Sample numbers from 1 that start with an IDR picture.
    sync: Vec<u32>,
}

const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;

impl Track {
    fn push(&mut self, s: Sample) {
        let start = self.data.len();
        let mut idr = false;
        for nal in s.nals {
            match nal.first().map(|b| b & 0x1f) {
                Some(NAL_SPS) => self.sps = Some(nal),
                Some(NAL_PPS) => self.pps = Some(nal),
                Some(NAL_AUD) | None => {}
                Some(t) => {
                    idr |= t == NAL_IDR;
                    self.data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                    self.data.extend_from_slice(&nal);
                }
            }
        }
        self.sizes.push((self.data.len() - start) as u32);
        self.frames.push(1);
        if idr {
            self.sync.push(self.sizes.len() as u32);
        }
    }

    /// A skipped frame: the previous sample lasts one frame longer.
    fn extend_last(&mut self) -> Result<()> {
        match self.frames.last_mut() {
            Some(f) => *f += 1,
            None => bail!("H.264 encoder skipped the first frame"),
        }
        Ok(())
    }

    fn mp4(self, w: usize, h: usize) -> Result<Vec<u8>> {
        let (Some(sps), Some(pps)) = (&self.sps, &self.pps) else { bail!("H.264 encoder wrote no parameter sets") };
        ensure!(sps.len() >= 4 && self.sync.first() == Some(&1), "H.264 stream does not start with a key frame");
        ensure!(self.data.len() < u32::MAX as usize - 1024, "video larger than 4 GB");
        let ftyp = bx(b"ftyp", &cat(&[b"isom", &0x200u32.to_be_bytes(), b"isom", b"iso2", b"avc1", b"mp41"]));
        // moov comes first so browsers can start playing before the whole file arrived
        let moov_len = self.moov(w, h, sps, pps, 0).len();
        let offset = (ftyp.len() + moov_len + 8) as u32;
        let moov = self.moov(w, h, sps, pps, offset);
        let mdat_len = (self.data.len() + 8) as u32;
        Ok(cat(&[&ftyp, &moov, &mdat_len.to_be_bytes(), b"mdat", &self.data]))
    }

    fn moov(&self, w: usize, h: usize, sps: &[u8], pps: &[u8], offset: u32) -> Vec<u8> {
        let frames: u32 = self.frames.iter().sum();
        let ms = (frames as u64 * 1000 / FPS as u64) as u32;
        let ticks = frames * (TIMESCALE / FPS);
        let matrix: Vec<u8> = [0x10000u32, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000].iter().flat_map(|v| v.to_be_bytes()).collect();
        let mvhd = fbx(
            b"mvhd",
            0,
            0,
            &cat(&[
                &[0; 8],
                &1000u32.to_be_bytes(),
                &ms.to_be_bytes(),
                &0x10000u32.to_be_bytes(),
                &[1, 0],
                &[0; 10],
                &matrix,
                &[0; 24],
                &2u32.to_be_bytes(),
            ]),
        );
        let tkhd = fbx(
            b"tkhd",
            0,
            3,
            &cat(&[
                &[0; 8],
                &1u32.to_be_bytes(),
                &[0; 4],
                &ms.to_be_bytes(),
                &[0; 8],
                &[0; 8],
                &matrix,
                &((w as u32) << 16).to_be_bytes(),
                &((h as u32) << 16).to_be_bytes(),
            ]),
        );
        // language "und" packed as three 5-bit letters
        let mdhd = fbx(b"mdhd", 0, 0, &cat(&[&[0; 8], &TIMESCALE.to_be_bytes(), &ticks.to_be_bytes(), &0x55c4u16.to_be_bytes(), &[0; 2]]));
        let hdlr = fbx(b"hdlr", 0, 0, &cat(&[&[0; 4], b"vide", &[0; 12], b"VideoHandler\0"]));
        let vmhd = fbx(b"vmhd", 0, 1, &[0; 8]);
        let dinf = bx(b"dinf", &fbx(b"dref", 0, 0, &cat(&[&1u32.to_be_bytes(), &fbx(b"url ", 0, 1, &[])])));
        let stbl = bx(b"stbl", &cat(&[&self.stsd(w, h, sps, pps), &self.stts(), &self.stss(), &self.stsc(), &self.stsz(), &stco(offset)]));
        let minf = bx(b"minf", &cat(&[&vmhd, &dinf, &stbl]));
        let mdia = bx(b"mdia", &cat(&[&mdhd, &hdlr, &minf]));
        let trak = bx(b"trak", &cat(&[&tkhd, &mdia]));
        bx(b"moov", &cat(&[&mvhd, &trak]))
    }

    fn stsd(&self, w: usize, h: usize, sps: &[u8], pps: &[u8]) -> Vec<u8> {
        let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(pps);
        if matches!(sps[1], 100 | 110 | 122 | 144) {
            // 4:2:0, 8-bit luma and chroma, no SPS extensions
            avcc.extend_from_slice(&[0xfc | 1, 0xf8, 0xf8, 0]);
        }
        let colr = bx(b"colr", &cat(&[b"nclx", &1u16.to_be_bytes(), &1u16.to_be_bytes(), &1u16.to_be_bytes(), &[0]]));
        let pasp = bx(b"pasp", &cat(&[&1u32.to_be_bytes(), &1u32.to_be_bytes()]));
        let mut name = [0u8; 32];
        name[0] = 7;
        name[1..8].copy_from_slice(b"stackrr");
        let avc1 = bx(
            b"avc1",
            &cat(&[
                &[0; 6],
                &1u16.to_be_bytes(),
                &[0; 16],
                &(w as u16).to_be_bytes(),
                &(h as u16).to_be_bytes(),
                &0x0048_0000u32.to_be_bytes(),
                &0x0048_0000u32.to_be_bytes(),
                &[0; 4],
                &1u16.to_be_bytes(),
                &name,
                &0x18u16.to_be_bytes(),
                &(-1i16).to_be_bytes(),
                &bx(b"avcC", &avcc),
                &colr,
                &pasp,
            ]),
        );
        fbx(b"stsd", 0, 0, &cat(&[&1u32.to_be_bytes(), &avc1]))
    }

    /// Sample durations, run-length coded.
    fn stts(&self) -> Vec<u8> {
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &f in &self.frames {
            let delta = f * (TIMESCALE / FPS);
            match runs.last_mut() {
                Some((n, d)) if *d == delta => *n += 1,
                _ => runs.push((1, delta)),
            }
        }
        let mut body = (runs.len() as u32).to_be_bytes().to_vec();
        for (n, d) in runs {
            body.extend_from_slice(&n.to_be_bytes());
            body.extend_from_slice(&d.to_be_bytes());
        }
        fbx(b"stts", 0, 0, &body)
    }

    fn stss(&self) -> Vec<u8> {
        let mut body = (self.sync.len() as u32).to_be_bytes().to_vec();
        self.sync.iter().for_each(|s| body.extend_from_slice(&s.to_be_bytes()));
        fbx(b"stss", 0, 0, &body)
    }

    /// All samples in one chunk.
    fn stsc(&self) -> Vec<u8> {
        fbx(b"stsc", 0, 0, &cat(&[&1u32.to_be_bytes(), &1u32.to_be_bytes(), &(self.sizes.len() as u32).to_be_bytes(), &1u32.to_be_bytes()]))
    }

    fn stsz(&self) -> Vec<u8> {
        let mut body = [0u32.to_be_bytes(), (self.sizes.len() as u32).to_be_bytes()].concat();
        self.sizes.iter().for_each(|s| body.extend_from_slice(&s.to_be_bytes()));
        fbx(b"stsz", 0, 0, &body)
    }
}

fn stco(offset: u32) -> Vec<u8> {
    fbx(b"stco", 0, 0, &cat(&[&1u32.to_be_bytes(), &offset.to_be_bytes()]))
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// An ISO base media box.
fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    cat(&[&((body.len() + 8) as u32).to_be_bytes(), kind.as_slice(), body])
}

/// A full box: a box with version and flags.
fn fbx(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let vf = ((version as u32) << 24) | flags;
    bx(kind, &cat(&[&vf.to_be_bytes(), body]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gradient that moves with `k`, odd sized.
    fn frames(w: usize, h: usize) -> Vec<(Image, u32)> {
        (0..3)
            .map(|k| {
                let mut data = Vec::with_capacity(w * h * 3);
                for y in 0..h {
                    for x in 0..w {
                        let t = ((x + 4 * k) % w) as f32 / w as f32;
                        data.extend_from_slice(&[t, y as f32 / h as f32, 0.5 * (1.0 - t)]);
                    }
                }
                (Image { w, h, c: 3, data }, if k == 2 { 2000 } else { 120 })
            })
            .collect()
    }

    /// Top-level boxes, or the children of a box body.
    fn boxes(mut b: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = Vec::new();
        while b.len() >= 8 {
            let len = u32::from_be_bytes(b[..4].try_into().unwrap()) as usize;
            out.push((b[4..8].try_into().unwrap(), &b[8..len]));
            b = &b[len..];
        }
        out
    }

    fn child<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> &'a [u8] {
        path.iter().fold(b, |b, kind| boxes(b).into_iter().find(|(k, _)| k == *kind).unwrap_or_else(|| panic!("no {:?}", kind)).1)
    }

    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_be_bytes(b[i..i + 4].try_into().unwrap())
    }

    #[test]
    fn durations_become_frames() {
        assert_eq!([120, 2000, 10, 0].map(repeats), [3, 50, 1, 1]);
    }

    #[test]
    fn layout_and_timing() {
        let mp4 = encode_mp4(&frames(97, 63)).unwrap();
        let top: Vec<_> = boxes(&mp4).iter().map(|(k, _)| *k).collect();
        assert_eq!(top, [*b"ftyp", *b"moov", *b"mdat"]);
        let moov = child(&mp4, &[b"moov"]);
        let tkhd = child(moov, &[b"trak", b"tkhd"]);
        assert_eq!((u32_at(tkhd, tkhd.len() - 8) >> 16, u32_at(tkhd, tkhd.len() - 4) >> 16), (96, 62));
        let stbl = child(moov, &[b"trak", b"mdia", b"minf", b"stbl"]);
        assert_eq!(u32_at(child(stbl, &[b"stsz"]), 8), 56);
        let stts = child(stbl, &[b"stts"]);
        let ticks: u32 = (0..u32_at(stts, 4) as usize).map(|i| u32_at(stts, 8 + 8 * i) * u32_at(stts, 12 + 8 * i)).sum();
        assert_eq!(ticks, 56 * TIMESCALE / FPS);
        assert_eq!(u32_at(child(stbl, &[b"stss"]), 8), 1);
        // The chunk offset points at the first sample, a length-prefixed slice
        let off = u32_at(child(stbl, &[b"stco"]), 8) as usize;
        let first = u32_at(&mp4, off) as usize;
        assert_eq!(mp4[off + 4] & 0x1f, NAL_IDR);
        assert!(off + 4 + first <= mp4.len());
        let avc1 = child(stbl, &[b"stsd"]);
        let entry = &avc1[8 + 8..];
        let ext = &entry[78..];
        let avcc = child(ext, &[b"avcC"]);
        assert_eq!(avcc[1], 100, "High profile");
        let colr = child(ext, &[b"colr"]);
        assert_eq!(colr, &[b'n', b'c', b'l', b'x', 0, 1, 0, 1, 0, 1, 0]);
    }

    #[test]
    fn same_file_every_time() {
        let f = frames(48, 32);
        assert_eq!(encode_mp4(&f).unwrap(), encode_mp4(&f).unwrap());
    }

    /// Decode the first sample with OpenH264's decoder and compare it with the source.
    #[test]
    fn decodes_close_to_the_source() {
        let (w, h) = (96, 64);
        let f = frames(w, h);
        let mp4 = encode_mp4(&f).unwrap();
        let stbl = child(&mp4, &[b"moov", b"trak", b"mdia", b"minf", b"stbl"]);
        let avcc = child(&child(stbl, &[b"stsd"])[16 + 78..], &[b"avcC"]);
        let sps_len = u16::from_be_bytes([avcc[6], avcc[7]]) as usize;
        let sps = &avcc[8..8 + sps_len];
        let pps_len = u16::from_be_bytes([avcc[9 + sps_len], avcc[10 + sps_len]]) as usize;
        let pps = &avcc[11 + sps_len..11 + sps_len + pps_len];
        let off = u32_at(child(stbl, &[b"stco"]), 8) as usize;
        let size = u32_at(child(stbl, &[b"stsz"]), 12) as usize;
        let mut annexb = Vec::new();
        for nal in [sps, pps] {
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(nal);
        }
        let mut at = off;
        while at < off + size {
            let len = u32_at(&mp4, at) as usize;
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(&mp4[at + 4..at + 4 + len]);
            at += 4 + len;
        }
        let luma = unsafe {
            let mut dec: *mut oh::ISVCDecoder = std::ptr::null_mut();
            assert_eq!(oh::source::APILoader::WelsCreateDecoder(&mut dec), 0);
            let vt = &**dec;
            let mut param = MaybeUninit::<oh::SDecodingParam>::zeroed().assume_init();
            param.sVideoProperty.eVideoBsType = oh::VIDEO_BITSTREAM_AVC;
            assert_eq!((vt.Initialize.unwrap())(dec, &param), 0);
            let mut dst = [std::ptr::null_mut::<u8>(); 3];
            let mut info = MaybeUninit::<oh::SBufferInfo>::zeroed().assume_init();
            let r = (vt.DecodeFrameNoDelay.unwrap())(dec, annexb.as_ptr(), annexb.len() as i32, dst.as_mut_ptr(), &mut info);
            assert_eq!(r, 0);
            if info.iBufferStatus != 1 {
                // High profile streams may hold a frame back for reordering
                assert_eq!((vt.FlushFrame.unwrap())(dec, dst.as_mut_ptr(), &mut info), 0);
            }
            assert_eq!(info.iBufferStatus, 1);
            let buf = info.UsrData.sSystemBuffer;
            assert_eq!((buf.iWidth as usize, buf.iHeight as usize), (w, h));
            let stride = buf.iStride[0] as usize;
            let luma: Vec<u8> = (0..h).flat_map(|y| std::slice::from_raw_parts(dst[0].add(y * stride), w).to_vec()).collect();
            (vt.Uninitialize.unwrap())(dec);
            oh::source::APILoader::WelsDestroyDecoder(dec);
            luma
        };
        let src = &i420(&f[0].0, w, h)[..w * h];
        let mse = src.iter().zip(&luma).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum::<f64>() / (w * h) as f64;
        let psnr = 10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10();
        assert!(psnr > 40.0, "PSNR {psnr:.1} dB");
    }

    #[test]
    fn i420_levels() {
        let img = Image { w: 2, h: 2, c: 3, data: [[0.0; 3], [1.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]].concat() };
        let yuv = i420(&img, 2, 2);
        assert_eq!(&yuv[..4], &[16, 235, 63, 32]);
        // Averaged chroma of black, white, red and blue
        assert_eq!(yuv[4], (128.0 + 224.0 * ((-0.2126 / 1.8556) + (1.0 - 0.0722) / 1.8556) / 4.0 + 0.5) as u8);
    }
}
