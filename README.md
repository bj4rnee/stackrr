<p align="center">
  <img src="assets/stackrr-icon.svg" width="128" height="128" alt="stackrr app icon">
</p>

<h1 align="center">stackrr</h1>

<p align="center">
  <b>Focus stacking for macro photographers.</b><br>
  Free, fast and raw to raw.
</p>

<p align="center">
  <a href="https://github.com/bj4rnee/stackrr/releases/latest"><img src="https://img.shields.io/github/v/release/bj4rnee/stackrr?include_prereleases&label=release" alt="Latest release"></a>
  <a href="https://github.com/bj4rnee/stackrr/releases"><img src="https://img.shields.io/github/downloads/bj4rnee/stackrr/total?style=flat" alt="GitHub downloads, all releases"></a>
  <img src="https://img.shields.io/badge/macOS-11%2B-000000?logo=apple&logoColor=white" alt="macOS 11 or newer">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License GPL-3.0-or-later"></a>
  <img src="https://img.shields.io/badge/Rust-1.95%2B-orange?logo=rust" alt="Rust 1.95 or newer">
</p>

<p align="center">
  <img src="docs/images/stackrr-window.webp" width="900" alt="stackrr with a 31-frame stack of a fly on a flower: the first source frame on the left, the stacked result on the right">
</p>

You shot a focus bracket of a spider or a tiny flower. Now what? stackrr turns those frames into
one picture that is sharp from front to back. Open the folder, watch the result appear in the
live preview and render the full stack in seconds! Shoot raw and you get a DNG back that you
edit like any other raw file in your preferred editor.

## Features

- **Live preview** (almost) instantly
- **Four stacking methods**
- **Raw stacks saved as DNG** in sensor's color mosaic.
- **Alignment** that handles focus breathing and handheld rotation
- **Retouching** with 4 brush tools
- **Exports** to TIFF, PNG and JPEG in 8 or 16 bit with color profile and EXIF
- **Animations** created from stacking process
- **3D view** of the stack as an interactive relief + red-cyan 3d glasses mode
- **Project files** that keep sources, settings, alignment and brush strokes
- **Command line tool** for scripts and batch work
- **AI agents (MCP)** sort and group a memory card, stack and retouch through stackrr's MCP server
- **Quick renders**, about 8 seconds for 30 raw frames from a 20 MP camera on an M5 MacBook. Yes, stackrr really is that fast.

https://github.com/user-attachments/assets/83aadd53-d6b0-4e2b-a9d2-0bb09d8997a9

## Install

### macOS

stackrr runs on macOS 11 Big Sur or newer, on Apple Silicon and Intel Macs.

1. Download `stackrr-macos.zip` from the [latest release](https://github.com/bj4rnee/stackrr/releases/latest)
   and unzip it.
2. Move `stackrr.app` to your Applications directory.
3. Open it. The first time, macOS refuses because stackrr is not notarized by Apple. Click
   **Done**, then open **System Settings > Privacy & Security**, scroll down and click
   **Open Anyway** next to the message about stackrr. Confirm with your password. You only have to do this once per version.

### Windows and Linux

stackrr is developed and tested on macOS. The code is cross-platform Rust, but Windows and Linux
builds have not been tested yet. If you try one, please tell me how it went in an
[issue](https://github.com/bj4rnee/stackrr/issues).

### Build from source

You need [Rust](https://rustup.rs) 1.95 or newer.

```sh
git clone https://github.com/bj4rnee/stackrr
cd stackrr
cargo build --release # builds cli tool
cargo run --release -p stackrr-gui # starts the GUI
```

On macOS:
```sh
sh scripts/bundle-macos.sh # builds target/release/stackrr.app
UNIVERSAL=1 sh scripts/bundle-macos.sh # builds universal binary
```

## Quick start

1. **Open** (<kbd>⌘O</kbd>) a folder with your focus bracket.
2. **Pick a method.** The live preview shows results while you try methods and settings.
3. **Render** the full-resolution stack (<kbd>⌘R</kbd>).
4. **Retouch** (<kbd>⌘2</kbd>) spots where stacking failed by painting from a sharper source frame.
5. **Export** and save (<kbd>⌘S</kbd>).

On Windows and Linux, use <kbd>Ctrl</kbd> for <kbd>⌘</kbd>.

## Which method?

| Method | Works best for |
| ------ | -------------- |
| **A**  Weighted average | Short stacks. Keeps color and contrast |
| **B**  Depth map | Textures on smooth surfaces. Needs the frames in focus order |
| **C**  Pyramid | Crossing details and deep stacks. May add contrast and glare |
| **D**  Pyramid by local energy | Thin hairs over busy backgrounds. Smoothing calms grain in flat areas |

The [user guide](docs/user-guide.md#choosing-a-method) explains the sliders of each method.

## Command line

```sh
# Stack a folder of TIFFs with Method B
stackrr stack photos/ -o stacked.tif -m b -r 8 -s 4

# Raw frames to a DNG
stackrr stack raws/ -o stacked.dng

# Or to a linear DNG, demosaiced by stackrr
stackrr stack raws/ -o stacked.dng --dng linear

# Save the depth map and the alignment too
stackrr stack photos/ -o stacked.tif --depth-out depth.png --transforms-out transforms.json

# Layers for your image editor and an animation of the stack
stackrr stack photos/ -o stacked.tif --layers-out layers/ --layer-alpha regions --animation-out stack.webp

# Relief as a 3D model for Blender or a web viewer
stackrr stack photos/ -o stacked.tif --glb-out stacked.glb

# Compare two results
stackrr compare a.tif b.tif --diff diff.png
```

`stackrr stack --help` lists every option.

## AI agents

`stackrr mcp` lets an AI agent work with stackrr: sort the shots on a memory card into brackets,
flag odd frames, pick a method, render, retouch and export. It works with any
[MCP](https://modelcontextprotocol.io) client, such as Claude Code, Claude Desktop, Codex or LM Studio.

```sh
claude mcp add stackrr -- /path/to/stackrr mcp --allow ~/Pictures/brackets --out ~/Pictures/stacked
```

The agent reads camera cards and the directories you name with `--allow`. It writes only to `--out` and
`--write`. More in the [user guide](docs/user-guide.md#ai-agents-mcp).

## Cameras and files

- **Read** JPEG, PNG, TIFF, HEIC and raw files from cameras with a 2x2 Bayer sensor. For raw decoding your camera needs to be on [this list](https://github.com/dnglab/dnglab#supported-cameras-and-file-formats)
- **Mobile Phones** work with HEIC and JPEG photos and some raw formats (beta!)
- **Adobe DNG Converter (optional)** can be turned on to increase the amount of supported cameras on macOS and Windows. This feature is not available on Linux
- **Not supported (yet)** are Fujifilm X-Trans, Sigma Foveon and monochrome sensors
- **Tested with** the OM System OM-1, Nikon D5000 and Panasonic Lumix G9. Shooting something
  else? A [camera report](https://github.com/bj4rnee/stackrr/issues/new?template=camera_report.yml)
  helps a lot, even when everything works
- **Writes** TIFF (8 and 16 bit), PNG (16 bit), JPEG, DNG (mosaic or linear), 16-bit depth maps,
  aligned layers, WebP, MP4 or GIF animations and 3D as PNG screenshot or GLB model


## Contributing

Bug reports, camera reports and ideas are very welcome in the
[issues](https://github.com/bj4rnee/stackrr/issues). If you'd like to work on the code, start with
[CONTRIBUTING.md](CONTRIBUTING.md).

## Support stackrr

Please consider supporting stackrr by buying me a coffee. stackrr is open-source, free and fast
for everyone. It will never have telemetry, ads or paid features. All money will go back into
stackrr's development and the Apple Developer account charge (thanks, Apple :<).

<a href="https://ko-fi.com/bj4rne"><img src="https://ko-fi.com/img/githubbutton_sm.svg" alt="Support stackrr on Ko-fi"></a>

## Credits

stackrr builds on great open source work:

- RCD demosaicing by Luis Sanz Rodríguez, ported from [darktable](https://www.darktable.org)
  (GPL-3.0-or-later)
- Method D, ported from the pyramid stacking in [shinestacker](https://github.com/lucalista/shinestacker)
  by Luca Lista (LGPL-3.0)
- [rawler](https://github.com/dnglab/dnglab) for raw decoding (LGPL-2.1)
- [heifer](https://github.com/HarpeLm/Heifer) for HEIC decoding (MIT or Apache-2.0)
- [egui](https://github.com/emilk/egui) for the interface (MIT or Apache-2.0)
- [libwebp](https://chromium.googlesource.com/webm/libwebp) (BSD-3-Clause),
  [OpenH264](https://github.com/cisco/openh264) (BSD-2-Clause) and
  [libimagequant](https://pngquant.org/lib) (GPL-3.0-or-later) for animations
- [Lucide](https://lucide.dev) icons (ISC), kamadak-exif (BSD-2-Clause), moxcms (BSD-3-Clause or
  Apache-2.0) and [muda](https://github.com/tauri-apps/muda) for the macOS menu bar (MIT or
  Apache-2.0)

### Honorable mention
- [Helicon Focus](https://www.heliconsoft.com/) by HeliconSoft. It's great software and you should check it out. It also inspired me to create stackrr :)

## License

Copyright (C) 2026 bj4rnee. stackrr is free software under the GNU General Public License,
version 3 or (at your option) any later version. See [LICENSE](LICENSE).

<p align="center">
  <sub>Made with ❤️ and Rust by <a href="https://github.com/bj4rnee">@bj4rnee</a></sub>
</p>
