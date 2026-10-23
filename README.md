# stackrr

Focus stacking for macro and product photography: a desktop app and a command line tool.

## Features

- Methods A (weighted average), B (depth map), C (pyramid) and D (pyramid by local energy), plus B legacy (depth map merged at full resolution)
- Alignment of shift, scale, rotation and brightness between neighboring frames, auto crop,
  transforms saved as JSON and reusable
- Camera raws demosaiced (RCD) for alignment and merging, saved as DNG in two ways: sampled back
  into the sensor's color mosaic, so demosaicing, denoising and lens corrections stay in the raw
  editor, or as linear DNG with the merged colors, which keeps more fine detail. A faster merge of
  the half-resolution color planes is optional, hot pixels can be corrected. Raws are shown,
  previewed in the DNG and exported as TIFF with RCD and a tone curve fitted to the camera's own
  JPEG rendering
- TIFF, PNG and JPEG in and out, 8 or 16 bit, with ICC profile and camera EXIF carried over
- 16-bit depth maps, aligned frames as layers (opaque, effective regions or a blend pyramid) and
  animations of the frames (WebP, or GIF with a shared dithered palette)
- Desktop app: live preview while adjusting parameters, background renders at full resolution
  shown as the sharp detail of each frame lighting up until the result fills in, source and result
  side by side, retouching of color and raw outputs (copy from source, clone, erase) with color
  tolerance, undo and a source map, projects that keep sources, parameters, alignment and strokes

## Build

Rust 1.95 or newer.

```sh
cargo build --release
```

## Desktop app

```sh
cargo run --release -p stackrr-gui -- [folder, images or project]
```

Folders, images and `.stackrr` projects can also be dropped onto the window. Sources are sorted by
name or capture time. On macOS the commands are in the menu bar, elsewhere in the menus of the top
bar; Help | Keyboard Shortcuts lists the shortcuts.

On macOS, `scripts/bundle-macos.sh` builds `target/release/stackrr.app`. Its icon is compiled from
`assets/stackrr.icon` (Icon Composer), so macOS draws the squircle and the dark and tinted looks.
This needs Xcode 26. Without it the bundle uses the pre-drawn `assets/stackrr.icns`.

## Command line

```sh
stackrr stack photos/ -o stacked.tif -m b -r 8 -s 4
stackrr stack raws/ -o stacked.dng
stackrr stack raws/ -o stacked.dng --dng linear
stackrr stack raws/ -o stacked.dng --raw-merge planes
stackrr stack photos/ -o stacked.tif --depth-out depth.png --transforms-out transforms.json
stackrr stack photos/ -o stacked.tif --layers-out layers/ --layer-alpha regions --animation-out stack.webp
stackrr compare a.tif b.tif --diff diff.png
```

`stackrr stack --help` lists all options.

## Tests

```sh
cargo test --release
STACKRR_CORPUS=path/to/corpus cargo test --release -p stackrr-cli --test corpus
```

`stackrr-core/tests/golden.rs` checks every method on a synthetic stack against recorded result
hashes (`STACKRR_BLESS=1` records them anew). The corpus tests compare stacks of 24 TIFF frames
with renders of Helicon Focus 9 and run when `STACKRR_CORPUS` names a folder with the frames in
`samples24tif/` and the renders in `ref/`. They use `--preset reference`, which turns off the
corrections stackrr makes by default: rounded 8-bit output, exact expansion of 8-bit input, the
mean of all frames as Method C's base level, clamped Method C weights, depth maps smoothed with
a registered guide and alignment refined below the search grid's steps.

## Crates

| Crate          | Contents                                                           |
| -------------- | ------------------------------------------------------------------ |
| `stackrr-core` | Alignment, focus measures, depth maps, methods, retouching; no I/O |
| `stackrr-io`   | Image files, ICC profiles, EXIF, transform files, layer export     |
| `stackrr-raw`  | Raw decoding, CFA stacking, DNG output, development                |
| `stackrr-cli`  | The `stackrr` command                                              |
| `stackrr-gui`  | The desktop app (egui)                                             |

## License

Copyright (C) 2026 bj4rnee. stackrr is free software under the GNU General Public License,
version 3 or (at your option) any later version, see [LICENSE](LICENSE).

RCD demosaicing (Luis Sanz Rodríguez) is ported from [darktable](https://www.darktable.org)
(GPL-3.0-or-later). Method D is ported from the pyramid stacking of
[shinestacker](https://github.com/lucalista/shinestacker) (Luca Lista, LGPL-3.0). Notable
dependency licenses: [rawler](https://github.com/dnglab/dnglab) LGPL-2.1,
[libwebp](https://chromium.googlesource.com/webm/libwebp) BSD-3-Clause,
[libimagequant](https://pngquant.org/lib) GPL-3.0-or-later, [Lucide](https://lucide.dev) icons ISC,
kamadak-exif BSD-2-Clause, moxcms BSD-3-Clause or Apache-2.0,
[muda](https://github.com/tauri-apps/muda) (macOS menu bar) MIT or Apache-2.0.
