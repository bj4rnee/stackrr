//! Fidelity against reference renders of Helicon Focus 9.0.7 (CPU path), run when
//! `STACKRR_CORPUS` names a folder with the 24 TIFF frames in `samples24tif/` and the renders in
//! `ref/` (the `work` folder of rea-stacker). The thresholds are the measured values less 0.5 dB.

use std::path::{Path, PathBuf};
use std::process::Command;

fn corpus() -> Option<PathBuf> {
    std::env::var_os("STACKRR_CORPUS").map(PathBuf::from).filter(|p| p.join("ref").is_dir() && p.join("samples24tif").is_dir())
}

fn psnr(a: &Path, b: &Path) -> f64 {
    let (a, b) = (stackrr_io::load_frame(a).unwrap().image, stackrr_io::load_frame(b).unwrap().image);
    assert_eq!((a.w, a.h), (b.w, b.h), "sizes differ");
    let mse = a.data.iter().zip(&b.data).map(|(x, y)| ((x - y) as f64).powi(2)).sum::<f64>() / a.data.len() as f64;
    if mse == 0.0 { f64::INFINITY } else { 10.0 * (1.0 / mse).log10() }
}

/// Stack the corpus like reference `id` and compare image (and depth map, if given) with it.
fn case(id: &str, method: &str, radius: u32, smoothing: u32, feathering: u32, min_db: f64, min_depth_db: Option<f64>) {
    let Some(root) = corpus() else {
        eprintln!("STACKRR_CORPUS is not set, skipping {id}");
        return;
    };
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{id}.tif"));
    let depth = out.with_file_name(format!("{id}_depth.tif"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_stackrr"));
    cmd.arg("stack").arg(root.join("samples24tif")).arg("-o").arg(&out);
    cmd.args(["-m", method, "-r", &radius.to_string(), "-s", &smoothing.to_string(), "-f", &feathering.to_string(), "--align", "cli", "--bits", "8"]);
    cmd.args(["--preset", "reference"]);
    if min_depth_db.is_some() {
        cmd.arg("--depth-out").arg(&depth);
    }
    let run = cmd.output().unwrap();
    assert!(run.status.success(), "{id}: stackrr failed: {}", String::from_utf8_lossy(&run.stderr));
    let p = psnr(&out, &root.join("ref").join(format!("{id}.tif")));
    let pd = min_depth_db.map(|_| psnr(&depth, &root.join("ref").join(format!("{id}_dmap.tiff"))));
    let _ = (std::fs::remove_file(&out), std::fs::remove_file(&depth));
    assert!(p >= min_db, "{id}: {p:.2} dB against Helicon, expected at least {min_db}");
    if let (Some(pd), Some(min)) = (pd, min_depth_db) {
        assert!(pd >= min, "{id}: depth map {pd:.2} dB against Helicon, expected at least {min}");
    }
}

#[test]
fn a_r8s4() {
    case("tif_a_r8s4", "a", 8, 4, 0, 74.0, None);
}

#[test]
fn b_r8s4() {
    case("tif_b_r8s4", "b", 8, 4, 0, 72.0, Some(91.5));
}

#[test]
fn c_r8s4() {
    case("tif_c_r8s4", "c", 8, 4, 0, 71.3, None);
}

#[test]
fn bl_r8s4() {
    case("tif_bl_r8s4", "bl", 8, 4, 0, 79.8, None);
}

#[test]
fn small_radius() {
    case("tif_a_r3s1", "a", 3, 1, 0, 73.8, None);
    case("tif_b_r3s1", "b", 3, 1, 0, 72.6, None);
    case("tif_c_r3s1", "c", 3, 1, 0, 68.0, None);
}

#[test]
fn large_radius() {
    case("tif_a_r20s8", "a", 20, 8, 0, 73.2, None);
    case("tif_b_r20s8", "b", 20, 8, 0, 70.1, None);
    case("tif_c_r20s8", "c", 20, 8, 0, 71.7, None);
}

#[test]
fn feathering() {
    case("tif_b_r8s4_f3", "b", 8, 4, 3, 72.1, None);
}
