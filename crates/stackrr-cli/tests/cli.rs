//! The `stackrr` command from start to end, in folders with spaces and umlauts: reading TIFFs,
//! stacking, every output format, transforms written and read back and replacing an existing
//! output.

use stackrr_core::Image;
use stackrr_io::{SaveOptions, load_frame, save_image};
use std::path::{Path, PathBuf};
use std::process::Command;

const W: usize = 192;
const H: usize = 128;
const N: usize = 4;
const BAND: usize = W / N;

/// Faint noise that every frame shares, for the alignment to lock onto.
fn noise(x: usize, y: usize) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    ((h ^ (h >> 12)) % 1000) as f32 / 1000.0 * 0.06 - 0.03
}

/// Frame `k`: a fine checkerboard in band `k`, flat gray everywhere else, plus the shared noise.
fn frame(k: usize) -> Image {
    let mut img = Image::new(W, H, 3);
    for y in 0..H {
        for x in 0..W {
            let v = if x / BAND == k { if (x / 2 + y / 2) % 2 == 0 { 0.1 } else { 0.9 } } else { 0.5 };
            img.data[(y * W + x) * 3..][..3].fill(v + noise(x, y));
        }
    }
    img
}

/// Mean distance from gray in band `k` of the green channel.
fn contrast(img: &Image, k: usize) -> f32 {
    let mut sum = 0.0;
    for y in 0..img.h {
        for x in k * BAND..(k + 1) * BAND {
            sum += (img.data[(y * img.w + x) * img.c + 1] - 0.5).abs();
        }
    }
    sum / (img.h * BAND) as f32
}

fn stackrr(args: &[&Path]) {
    let out = Command::new(env!("CARGO_BIN_EXE_stackrr")).args(args).output().unwrap();
    assert!(out.status.success(), "stackrr {args:?} failed:\n{}", String::from_utf8_lossy(&out.stderr));
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn stacks_into_every_format_in_folders_with_umlauts() {
    let root = std::env::temp_dir().join(format!("stackrr-cli-test-{}", std::process::id()));
    let (input, output) = (root.join("Fotos März 2026"), root.join("Ergebnis ö"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::create_dir_all(&output).unwrap();
    let opts = SaveOptions { bits: 16, round8: true, icc: None, metadata: None, software: None };
    for k in 0..N {
        save_image(&frame(k), &input.join(format!("frame {}.tif", k + 1)), &opts).unwrap();
    }
    let o = |name: &str| -> PathBuf { output.join(name) };
    let (stack, transforms) = (o("stack.tif"), o("transforms.json"));
    let p = Path::new;

    stackrr(&[
        p("stack"),
        &input,
        p("-o"),
        &stack,
        p("--no-autocrop"),
        p("--depth-out"),
        &o("depth.png"),
        p("--transforms-out"),
        &transforms,
        p("--layers-out"),
        &o("layers"),
        p("--animation-out"),
        &o("stack.webp"),
        p("--glb-out"),
        &o("stack.glb"),
    ]);
    let first = load_frame(&stack).unwrap();
    assert_eq!((first.image.w, first.image.h, first.bits), (W, H, 16));
    // About 0.3 per band when every band comes from its sharp frame (0.4 minus the blended band
    // edges). An average of the frames would give 0.1, the wrong frame 0.015.
    let bands: Vec<f32> = (0..N).map(|k| contrast(&first.image, k)).collect();
    assert!(bands.iter().all(|&c| c > 0.2), "{bands:?}");
    assert_eq!(load_frame(&o("depth.png")).unwrap().image.w, W);
    assert_eq!(files(&o("layers")).len(), N);
    assert!(std::fs::metadata(o("stack.webp")).unwrap().len() > 0);
    assert_eq!(&std::fs::read(o("stack.glb")).unwrap()[..4], b"glTF");

    // Again over the existing result, with the saved transforms and the other formats
    for (name, animation, extra) in
        [("stack.tif", "stack.gif", None), ("stack.png", "stack.mp4", None), ("stack.jpg", "stack.mp4", Some("--animation-unaligned"))]
    {
        let anim = o(animation);
        let mut args = vec![p("stack"), &input, p("-o")];
        let out = o(name);
        args.extend([out.as_path(), p("--no-autocrop"), p("--transforms-in"), &transforms, p("--animation-out"), &anim]);
        args.extend(extra.map(p));
        stackrr(&args);
        assert_eq!(load_frame(&o(name)).unwrap().image.w, W, "{name}");
    }
    assert_eq!(&std::fs::read(o("stack.mp4")).unwrap()[4..8], b"ftyp");
    let names = files(&output);
    std::fs::remove_dir_all(&root).unwrap();
    assert!(names.iter().all(|n| !n.ends_with(".partial")), "{names:?}");
}

/// Linear DNGs (Apple ProRAW) develop and stack as images: TIFF and the other image formats, no
/// DNG, and no mixing with mosaic raws.
#[test]
fn linear_dngs_stack_as_images() {
    use stackrr_raw::testraw;
    let root = std::env::temp_dir().join(format!("stackrr-cli-linear-{}", std::process::id()));
    let (input, mixed) = (root.join("linear"), root.join("mixed"));
    std::fs::create_dir_all(&input).unwrap();
    std::fs::create_dir_all(&mixed).unwrap();
    for k in 0..N {
        // sensor values of the frame's linear light
        let data = frame(k).data.chunks(3).flat_map(|p| (0..3).map(move |c| testraw::sample(p[c].max(0.0).powf(2.2), c))).collect();
        testraw::write_dng(&input.join(format!("f{k}.dng")), &testraw::linear(W, H, data));
    }
    let p = Path::new;
    let stack = root.join("stack.tif");
    stackrr(&[p("stack"), &input, p("-o"), &stack, p("--no-autocrop")]);
    let result = load_frame(&stack).unwrap().image;
    assert_eq!((result.w, result.h), (W, H));
    // the tone curve moves the gray, so measure the spread: 0.25 and more where a band came through, about 0.03 where it is flat
    let spread = |k: usize| {
        let v: Vec<f32> = (0..H).flat_map(|y| (k * BAND + 2..(k + 1) * BAND - 2).map(move |x| (x, y))).map(|(x, y)| result.px(x, y)[1]).collect();
        let mean = v.iter().sum::<f32>() / v.len() as f32;
        (v.iter().map(|a| (a - mean) * (a - mean)).sum::<f32>() / v.len() as f32).sqrt()
    };
    let bands: Vec<f32> = (0..N).map(spread).collect();
    assert!(bands.iter().all(|&c| c > 0.15), "{bands:?}");
    let run = |args: &[&Path]| Command::new(env!("CARGO_BIN_EXE_stackrr")).args(args).output().unwrap();
    let dng = run(&[p("stack"), &input, p("-o"), &root.join("stack.dng")]);
    assert!(!dng.status.success() && String::from_utf8_lossy(&dng.stderr).contains("color mosaic"), "{dng:?}");
    std::fs::copy(input.join("f0.dng"), mixed.join("f0.dng")).unwrap();
    testraw::write_dng(&mixed.join("f1.dng"), &testraw::bayer(W, H, vec![4000; W * H]));
    let both = run(&[p("stack"), &mixed, p("-o"), &root.join("mixed.tif")]);
    assert!(!both.status.success() && String::from_utf8_lossy(&both.stderr).contains("can't be mixed"), "{both:?}");
    std::fs::remove_dir_all(&root).unwrap();
}

/// Raws of a compression rawler refuses: an error without `--adobe-dng-converter`, a stack with it.
/// The sources and their folder stay as they were and no temporary DNG is left.
#[test]
fn the_converter_needs_its_flag() {
    use stackrr_raw::testraw;
    let root = testraw::temp_dir("cli-adobe");
    let (input, output, temp) = (root.join("Fotos \u{e4} he"), root.join("out"), root.join("temp"));
    for d in [&input, &output, &temp] {
        std::fs::create_dir_all(d).unwrap();
    }
    for k in 0..N {
        let img = frame(k);
        let v = |x: usize, y: usize| testraw::sample(img.data[(y * W + x) * 3].powf(2.2), y % 2 + x % 2);
        let data = (0..W * H).map(|i| v(i % W, i / W)).collect();
        testraw::high_efficiency(&input.join(format!("DSC {k}.NEF")), "convert", &testraw::bayer(W, H, data));
    }
    let bytes = |dir: &Path| files(dir).iter().map(|f| std::fs::read(dir.join(f)).unwrap()).collect::<Vec<_>>();
    let before = bytes(&input);
    let converter = testraw::fake_converter(&root);
    let run = |flag: Option<&Path>, name: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_stackrr"));
        c.args([Path::new("stack"), &input, Path::new("-o"), &output.join(name)]);
        c.args(flag.map(|p| format!("--adobe-dng-converter={}", p.display())));
        // the temporary folder on Unix and Windows
        let out = c.env("TMPDIR", &temp).env("TMP", &temp).env("TEMP", &temp).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };

    let (ok, said) = run(None, "off.dng");
    assert!(!ok && said.contains("DSC 0.NEF: Nikon's High Efficiency compression isn't supported"), "{said}");
    let (ok, said) = run(Some(&root.join("gone")), "gone.dng");
    assert!(!ok && said.contains("DSC 0.NEF") && said.contains("Adobe DNG Converter wasn't found at"), "{said}");
    assert!(testraw::converter_runs(&root).is_empty() && files(&output).is_empty());
    assert!(files(&temp).is_empty() || files(&temp.join("stackrr-dng")) == ["lock"]);

    let (ok, said) = run(Some(&converter), "on.dng");
    assert!(ok, "{said}");
    assert_eq!((files(&output), files(&temp.join("stackrr-dng"))), (vec!["on.dng".to_string()], vec!["lock".to_string()]));
    assert_eq!(testraw::converter_runs(&root), ["DSC 0.NEF DSC 1.NEF DSC 2.NEF DSC 3.NEF"]);
    let stacked = stackrr_raw::decode(&output.join("on.dng")).unwrap();
    assert!(stacked.image.width <= W && stacked.image.width > W / 2);
    assert_eq!(bytes(&input), before);
    let _ = std::fs::remove_dir_all(&root);
}
