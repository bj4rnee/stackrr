//! Every method on a synthetic stack, compared with the result hashes in `tests/golden.txt`.
//! `STACKRR_BLESS=1 cargo test -p stackrr-core --test golden` records them anew.

use stackrr_core::{Fixes, Frame, Image, MemSource, Method, Params, Plane16, stack};
use std::path::PathBuf;

const W: usize = 512;
const H: usize = 384;
const N: usize = 7;
/// Margin of the scene around the frames, enough for the shifts and blurs.
const M: i32 = 16;

fn hash(x: u32, y: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9e37_79b1) ^ y.wrapping_mul(0x85eb_ca77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^ (h >> 12)
}

/// Scene value of channel `c` at integer position `(x, y)`, `0..=65535`.
fn scene(x: i32, y: i32, c: u32) -> u64 {
    let noise = hash(x as u32, y as u32 ^ (c << 20)) >> 22;
    let checks = if ((x >> 3) + (y >> 3)) & 1 == 0 { 20000 } else { 6000 };
    (checks + noise * 30 + c * 4000).min(65535) as u64
}

/// Summed-area table of channel `c` over `-M..W+M` × `-M..H+M`.
fn integral(c: u32) -> Vec<u64> {
    let (sw, sh) = (W + 2 * M as usize + 1, H + 2 * M as usize + 1);
    let mut t = vec![0u64; sw * sh];
    for y in 1..sh {
        for x in 1..sw {
            let v = scene(x as i32 - 1 - M, y as i32 - 1 - M, c);
            t[y * sw + x] = v + t[(y - 1) * sw + x] + t[y * sw + x - 1] - t[(y - 1) * sw + x - 1];
        }
    }
    t
}

/// Frame `k`: sharp where the scene's depth is `k`, box-blurred by the depth distance, shifted by
/// `k` pixels and `k/2` lines, brightness changing by up to 3 %.
fn frame(k: usize, tables: &[Vec<u64>]) -> Frame {
    let sw = W + 2 * M as usize + 1;
    let mut img = Image::new(W, H, 3);
    let gain = 1000 + [0, 12, -8, 25, -15, 5, 30][k];
    for y in 0..H as i32 {
        for x in 0..W as i32 {
            let depth = (x * (N as i32) / W as i32 + y * 2 / H as i32).min(N as i32 - 1);
            let r = (depth - k as i32).abs();
            let (x0, y0) = ((x - k as i32 - r + M) as usize, (y - k as i32 / 2 - r + M) as usize);
            let (x1, y1) = (x0 + 2 * r as usize + 1, y0 + 2 * r as usize + 1);
            let n = ((2 * r + 1) * (2 * r + 1)) as u64;
            for (c, t) in tables.iter().enumerate() {
                let sum = t[y1 * sw + x1] + t[y0 * sw + x0] - t[y0 * sw + x1] - t[y1 * sw + x0];
                let v = ((sum / n) * gain as u64 / 1000).min(65535) as u16;
                img.data[(y as usize * W + x as usize) * 3 + c] = v as f32 / 65535.0;
            }
        }
    }
    Frame::new(img, 16)
}

fn frames() -> Vec<Frame> {
    let tables: Vec<Vec<u64>> = (0..3).map(integral).collect();
    (0..N).map(|k| frame(k, &tables)).collect()
}

fn target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

fn golden_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden.txt")
}

fn fnv1a(data: &[u16]) -> u64 {
    data.iter().flat_map(|v| v.to_le_bytes()).fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// Compare the hash of 16-bit samples with `tests/golden.txt`, or record it when blessing.
/// Results are the same on every platform, header only names the one they were recorded on.
fn check(name: &str, data: &[u16]) {
    let hash = format!("{:016x}", fnv1a(data));
    let path = golden_file();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if std::env::var_os("STACKRR_BLESS").is_some() {
        let _lock = BLESS.lock().unwrap();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = text.lines().filter(|l| !l.starts_with('#') && l.split(' ').next() != Some(name)).map(String::from).collect();
        lines.push(format!("{name} {hash}"));
        lines.sort();
        std::fs::write(&path, format!("# {}\n{}\n", target(), lines.join("\n"))).unwrap();
        return;
    }
    let recorded = text.lines().next().and_then(|l| l.strip_prefix("# ")).unwrap_or("an unknown platform");
    let expected = text.lines().find_map(|l| l.strip_prefix(&format!("{name} ")));
    assert_eq!(
        expected,
        Some(hash.as_str()),
        "{name} changed (recorded on {recorded}, this is {}); STACKRR_BLESS=1 records the new result",
        target()
    );
}

static BLESS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn run(name: &str, method: Method, fixes: Fixes) {
    run_params(name, Params { method, fixes, depth_map: true, ..Params::default() });
}

fn run_params(name: &str, p: Params) {
    let frames = frames();
    let out = stack(&MemSource(frames), &p, &()).unwrap();
    let to16 = |v: &f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
    check(name, &out.image.data.iter().map(to16).collect::<Vec<_>>());
    let d: Plane16 = out.depth.expect("depth map");
    check(&format!("{name}_depth"), &d.data);
}

#[test]
fn method_a() {
    run("a", Method::A, Fixes::reference());
}

#[test]
fn method_b() {
    run("b", Method::B, Fixes::reference());
}

#[test]
fn method_b_legacy() {
    run("bl", Method::BLegacy, Fixes::reference());
}

#[test]
fn method_c() {
    run("c", Method::C, Fixes::reference());
}

#[test]
fn method_d() {
    run("d", Method::D, Fixes::reference());
}

#[test]
fn method_d_single_frames() {
    run_params("d_s1", Params { method: Method::D, smoothing: 1.0, depth_map: true, fixes: Fixes::reference(), ..Params::default() });
}

#[test]
fn corrections() {
    run("c_fixed", Method::C, Fixes::default());
}
