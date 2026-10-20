# stackrr

Focus stacking for macro and product photography: a desktop app and a command line tool.

## Features

- Methods A (weighted average), B (depth map) and C (pyramid), plus B legacy (depth map merged at
  full resolution)
- Alignment of shift, scale, rotation and brightness between neighbouring frames, auto crop,
  transforms saved as JSON and reusable
- Camera raws stacked in the sensor's colour mosaic and saved as DNG, so demosaicing, denoising and
  lens corrections stay in the raw editor; hot-pixel correction
- TIFF, PNG and JPEG in and out, 8 or 16 bit, with ICC profile and camera EXIF carried over
- 16-bit depth maps
- Desktop app: live preview while adjusting parameters, background renders at full resolution,
  source and result side by side, retouching (copy from source, clone, erase) with colour
  tolerance, undo and a source map

## Build

Rust 1.95 or newer.

```sh
cargo build --release
```

## Desktop app

```sh
cargo run --release -p stackrr-gui -- [folder or images]
```

Folders and images can also be dropped onto the window. The keyboard icon in the top bar lists the
shortcuts.

## Command line

```sh
stackrr stack photos/ -o stacked.tif -m b -r 8 -s 4
stackrr stack raws/ -o stacked.dng
stackrr stack photos/ -o stacked.tif --depth-out depth.png --transforms-out transforms.json
stackrr compare a.tif b.tif --diff diff.png
```

`stackrr stack --help` lists all options.

## Crates

| Crate          | Contents                                                           |
| -------------- | ------------------------------------------------------------------ |
| `stackrr-core` | Alignment, focus measures, depth maps, methods, retouching; no I/O |
| `stackrr-io`   | Image files, ICC profiles, EXIF, transform files                   |
| `stackrr-raw`  | Raw decoding, CFA stacking, DNG output, basic development          |
| `stackrr-cli`  | The `stackrr` command                                              |
| `stackrr-gui`  | The desktop app (egui)                                             |

## Licence

MIT, see [LICENSE](LICENSE). Notable dependency licences: [rawler](https://github.com/dnglab/dnglab)
LGPL-2.1, [Lucide](https://lucide.dev) icons ISC, kamadak-exif BSD-2-Clause, moxcms BSD-3-Clause or
Apache-2.0.
