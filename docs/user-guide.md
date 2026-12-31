# stackrr user guide

Everything you need to go from a folder of focus bracket frames to a finished image. Shortcuts
are written for macOS. On Windows and Linux, use <kbd>Ctrl</kbd> for <kbd>⌘</kbd> and <kbd>Alt</kbd> for <kbd>⌥</kbd>.

- [Shooting for stackrr](#shooting-for-stackrr)
- [Opening a stack](#opening-a-stack)
- [Choosing a method](#choosing-a-method)
- [Alignment](#alignment)
- [Raw stacks](#raw-stacks)
- [Preview and render](#preview-and-render)
- [Retouching](#retouching)
- [Export](#export)
- [Projects](#projects)
- [3D view](#3d-view)
- [Command line](#command-line)
- [AI agents (MCP)](#ai-agents-mcp)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Updates](#updates)
- [Troubleshooting](#troubleshooting)

## Shooting for stackrr

stackrr works with brackets from a focus rail, from your camera's focus bracketing mode and from
careful handheld shooting.

- Let the sharp zones of neighboring frames overlap a little. Gaps show up as soft bands
- Shoot in focus order, near to far or far to near for the best results
- Keep exposure, ISO and white balance fixed. Small changes from flash or flickering light are
  fine. stackrr evens them out
- Shoot raw if you can. You get a DNG back and keep every option in your raw editor
- Handheld stacks are fine. Alignment corrects shift, rotation and the change in magnification
  as the focus moves

## Opening a stack

Open a folder with **File > Open Folder** (<kbd>⌘O</kbd>), pick single files with **File > Open Images** (<kbd>⇧⌘O</kbd>), or
drop a folder or files onto the window.

On Linux with Wayland (KDE Plasma, GNOME), drag and drop [doesn't work](https://github.com/rust-windowing/winit/issues/1881). Start it under
XWayland with `env -u WAYLAND_DISPLAY ./stackrr-gui` to use it, or open the folder from the menu.

stackrr reads JPEG, PNG and TIFF in 8 or 16 bit, HEIC from phones, and raw files from cameras with
a 2x2 Bayer sensor. Linear DNGs, such as Apple ProRAW, are developed like the embedded
preview and stack as 16-bit images. Unfortunately, Linear DNGs *do not support* raw export. stackrr's raw pipeline is built and optimized for [supported raw formats](https://github.com/dnglab/dnglab#supported-cameras-and-file-formats) only.

If you have the *Adobe DNG Converter*
installed, stackrr can use it for raws that are unsupported otherwise. Turn it on under
**Settings** (<kbd>⌘,</kbd>) with **Use Adobe DNG Converter** on macOS and Windows. Linux does not support this feature. stackrr then creates
temporary DNGs for the stacking process and deletes them when you quit.

If a directory holds raw files plus JPEGs or TIFFs with the same names, stackrr takes the raw
files and leaves the others out. Raw and non-raw files you pick by hand can't go into the same
stack.

The **Sources** list on the right shows every frame. Uncheck a frame to leave it out of the
stack. The **Selection** menu has more:

- **Check All** (<kbd>⌘A</kbd>), **Uncheck All** (<kbd>⇧⌘A</kbd>), and checking every second or third frame for a quick
  test with fewer frames
- **Sort by Name**, **Sort by Capture Time** and **Reverse Order**
- **Previous Source** and **Next Source** (<kbd>↑</kbd> and <kbd>↓</kbd>)

The canvas shows the selected source next to the result. **View > Source Beside Result**,
**Source Above Result** and **Result Only** switch the layout. The buttons at the top right do the
same.

## Choosing a method

| Method | Works best for |
| ------ | -------------- |
| **A**  Weighted average | Short stacks. Keeps color and contrast |
| **B**  Depth map | Textures on smooth surfaces. Needs the frames in focus order |
| **C**  Pyramid | Crossing details and deep stacks. May add contrast and glare |
| **D**  Pyramid by local energy | Thin hairs over busy backgrounds. Smoothing calms grain in flat areas |

Each algorithm exposes its own parameters:

| Slider | Methods | Range | What it does |
| ------ | ------- | ----- | ------------ |
| **Radius** | A, B | 1 to 50, default 8 | Area judged for sharpness around each pixel. Lower keeps finer detail. Higher reduces halos |
| **Smoothing** | B, C, D | 1 to 10, default 4 | B smooths the depth map and removes specks taken from the wrong frame. C smooths the weight of each frame for less noise. D blends frames of similar sharpness, so higher values mean less grain in flat areas and slightly softer detail |
| **Feathering** | B | 0 to 10, default 3 | Softens the transitions between frames. 0 takes each pixel from one frame |

A few starting points:

- For halos around edges with A or B, raise **Radius**
- For halos with D, for example along petal edges against a dark background, raise **Smoothing**
  to around 8
- For specks in a B result, raise **Smoothing**
- For grain in smooth backgrounds with D, raise **Smoothing**

**Halo reduction** (C and D, experimental, off by default) takes the broad tones near edges from
the frame where the edge is sharp. It can reduce glows and dark rims along edges, but results vary
between stacks, some get worse, and renders take longer. Compare with and without it.

**B legacy** merges the depth map at full resolution. It's fast but can show artifacts on smooth
backgrounds. Turn it on under **Settings** (<kbd>⌘,</kbd>) with **Show Method B legacy**.

**Reset** at the bottom of the panel brings back the default method and settings.

## Alignment

Open the **Alignment** section to set how far frames may move against their neighbors.

| Setting | Default | What it does |
| ------- | ------- | ------------ |
| **Align frames** | on | Turn it off only for frames that are already registered |
| **Shift X %** and **Shift Y %** | 3 | Largest shift between neighboring frames, in % of the long side |
| **Scale %** | 10 | Largest change in magnification between neighboring frames (focus breathing) |
| **Rotation °** | 1 | Largest rotation between neighboring frames (handheld stacks) |
| **Equalize brightness** | on | Evens out exposure changes from flash or flickering light |
| **Crop to common area** | on | Cuts off the edges that not every frame reaches |

Larger limits let stackrr follow bigger movements and take a little longer. If a handheld stack
comes out misaligned, raise **Shift** or **Rotation**.

## Raw stacks

For raw files stackrr demosaics every frame, then aligns and merges the frames at full resolution.
The result can be saved as DNG, TIFF or JPEG. The **Raw** section has two switches:

- **Fix hot pixels** (on) corrects hot and dead pixels found across the whole stack. Without it,
  each defect turns into a dotted trail once the frames are aligned
- **Fast merge (Bayer channels)** (off) stacks the color channels without demosaicing. It's about
  twice as fast (really, really fast!), but thin detail can break up

### Which DNG?

| | DNG (mosaic) | DNG (linear) |
| - | ------------ | ------------ |
| Edits like | a raw from your camera | a demosaiced raw |
| Demosaicing | your raw editor | stackrr |
| Raw noise reduction | your raw editor | has no effect |
| White balance and exposure | fully editable | fully editable |
| Fine detail | great | a little more |

Pick the mosaic DNG if you like your raw editor's demosaicing and noise reduction. Pick the linear
DNG for the most detail.

TIFF and JPEG files from a raw stack are developed by stackrr with the camera's white balance and
tone curve. They get no noise reduction and no lens corrections. 16-bit TIFF is in sRGB, ready for
further editing.

## Preview and render

The **live preview** restacks a smaller version of your frames after every change. Choose its
size next to the checkbox. **Small** is 800 px on the long side, **Large** 1800 px and **Huge**
2600 px. Larger previews show more detail and update slower.

**Render** (<kbd>⌘R</kbd>) stacks the frames at full resolution in the background. While it runs, the sharp
detail of each frame lights up in the order it's found, then the finished result fills in. <kbd>⌘.</kbd>
cancels a render.

Every render lands in the strip at the bottom of the window. Select
one to view, retouch or export it. Press <kbd>D</kbd> to see its depth map.

Opening another folder adds a stack card and keeps the ones before. Each stack keeps its
sources, checks, settings and renders with their retouching. stackrr keeps only the stack you work on in memory: the others load their
previews again, and their renders render again with the same alignment and retouching. Right-click a stack's card to close it.

Cards are numbered by stack, so 2.1 is the first render of stack 2. A star marks a render that is
neither exported nor saved in a project.

Zoom with <kbd>⌘+</kbd> and <kbd>⌘-</kbd>, pinch or the scroll wheel. <kbd>⌘0</kbd> fits the image to the window and <kbd>⌥⌘0</kbd> shows
actual pixels. A double-click switches between the two. Scroll or drag with the right mouse
button to pan.

## Retouching

Even the best method sometimes picks the wrong frame for a spot, typically where a hair crosses a
blurry background. Retouching fixes that by hand. Select a render in the strip and switch to
**Retouch** (<kbd>⌘2</kbd>). Raw results can be retouched too.

| Tool | What it does |
| ---- | ------------ |
| **Copy** | Paints from the selected source frame into the result |
| **Clone** | Copies from another spot of the result. <kbd>⌥</kbd>-click sets the source spot |
| **Erase** | Brings back the result as rendered |
| **Detail** | Adds fine detail from the selected source frame where it's sharper. Keeps the result's tones |

`Copy` with a small brush size is the best fix for smears, ghost edges and halos! Start with this brush type first.

- **Size** is the brush diameter, 4 to 600 px
- **Hardness** goes from a soft edge (0) to a hard one (100)
- **Tolerance** below 100 only changes pixels close in color to the one under the brush center
- **Keep tone** takes the frame's detail and keeps the result's brightness
  and color, so strokes leave no light or dark patches. Halos remain, so turn it off to retouch one
- **Clear glows** (Copy with Keep tone) also takes the frame's tone
  where it is darker than the result. Light halos around subjects can be erased with this option. Between two subjects at different depths, paint with the frame sharp on each side in turn. Keep brushes off the subjects themselves, tolerance helps.
- **Brightness** brightens or darkens the copied pixels
- <kbd>F9</kbd> selects the sharpest frame under the cursor. <kbd>↑</kbd> and <kbd>↓</kbd> step through the sources
- **Source map** highlights where the selected source is used in the result
- Hold <kbd>Space</kbd> and drag to pan

Undo (<kbd>⌘Z</kbd>) and redo (<kbd>⇧⌘Z</kbd>) work stroke by stroke. **Revert** removes all strokes and can't be
undone.

## Export

Switch to **Export** (<kbd>⌘3</kbd>), pick a format and click **Save** (<kbd>⌘S</kbd>).

| Format | Good for |
| ------ | -------- |
| **TIFF 16-bit** | Further editing. Keeps full precision of 16-bit sources |
| **TIFF 8-bit** | Lossless files for editors that prefer 8 bit |
| **PNG 16-bit** | Lossless 16 bit |
| **JPEG** | Sharing. Quality 95 |
| **DNG (mosaic)** and **DNG (linear)** | Raw stacks, see [Which DNG?](#which-dng) |

Images from TIFF, PNG, JPEG and HEIC sources keep the color profile and EXIF data of the first
frame. HDR information is stripped from images.

Below the format you can also save:

- **Depth map**, a 16-bit grayscale TIFF or PNG. Black is the first frame, white the last
- **Transforms**, the alignment of each frame as JSON. The command line tool can reuse it with
  `--transforms-in`
- **Layers**: one 16-bit TIFF per frame into a folder, aligned and cropped like the output.
  **Blend masks** stacks up to the result in frame order, **Used areas** shows each frame only
  where it's used, **No masks** gives the aligned frames as they are

### Animation

The **Animation** section saves an animation that steps through the frames and ends on the
result.

- **WebP** loops and keeps files small, for the web
- **MP4** is 25fps H.264 video that plays everywhere, for video editors and YouTube
- **GIF** with 256 colors as a legacy sharing option

**Aligned frames** is on by default. Turn it off to show the frames as shot.

## Projects

**File > Save Project** (<kbd>⌥⌘S</kbd>) saves the stack you work on as a `.stackrr` file: including references to its
sources, its settings and every render with its alignment and retouch strokes. **Open Project** (<kbd>⌥⌘O</kbd>) brings it all back and renders the outputs again.

Projects point to your source files, relative to the project file where possible. Keep the project
next to its frames and you can move the whole folder.

## 3D view

The **3D** tab (<kbd>⌘4</kbd>) shows your stack as a relief you can interact with. stackrr measures how far each spot
is from the camera by finding where it's sharpest along the stack.

- **Depth** sets the height of the relief, in % of the image width
- **Shading** sets the strength of the light from the upper left
- **Swap near and far** flips a relief that looks inside out. stackrr takes the near end from the
  focus distance in your files or it guesses from magnification changes through the images.
- **Anaglyph** shows red-cyan 3D for glasses with the red filter on the left eye
- **Rock the view** turns the view slowly back and forth

Drag or scroll to turn, pinch or use the wheel to zoom, right-drag to move. A double-click or <kbd>⌘0</kbd>
resets the view.

**Save PNG** saves the view as shown. With Anaglyph on you get
the red-cyan image. **Save GLB** saves the relief with the image baked in as a 3D model at the current settings. GLB opens nicely in Blender, macOS Preview, Sketchfab and web viewers like the [Babylon.js Sandbox](https://www.babylonjs.com/).

The relief is rendered from a single viewpoint, so the texture stretches over big depth jumps like legs
or petal edges. Depth is relative, in frames, not in millimeters.

## Command line

```sh
stackrr stack <inputs>... -o <output> [options]
stackrr compare <a> <b> [--diff <image>]
```

Inputs are images or folders, stacked in file name order. The output's extension sets the format:
`.tif`, `.png` or `.jpg`, and `.dng` for raw stacks.

| Option | Default | What it does |
| ------ | ------- | ------------ |
| `-m`, `--method` | `b` | `a`, `b`, `bl` (B legacy), `c` or `d` |
| `-r`, `--radius` | 8 | 1 to 50 |
| `-s`, `--smoothing` | 4 | 1 to 10 |
| `-f`, `--feathering` | 3 | 0 to 10 |
| `--bits` | 16 | Output bit depth, 8 or 16 |
| `--align` | `standard` | `standard` (shift 3 %, scale 10 %, rotation 1°), `gui` (shift 3 %, scale 5 %, no rotation), `cli` (shift 5 %, scale 3 %, no rotation) or `none` |
| `--align-limits` | | Your own limits as `horizontal,vertical,rotation,scale,brightness`, for example `3,3,0,5,1` |
| `--no-autocrop` | | Keep the edges not covered by all frames |
| `--dng` | `mosaic` | `mosaic` or `linear` |
| `--raw-merge` | `demosaiced` | `planes` is the fast merge of the Bayer channels |
| `--no-hot-pixels` | | Keep hot and dead pixels in raw stacks |
| `--halo-reduction` | | Methods C and D, experimental. Can reduce halos, results vary |
| `--warp-kernel` | `cubic`, `lanczos3` for raws | Interpolation used to move the frames |
| `--depth-out <file>` | | Write the depth map, 16-bit `.tif` or `.png` (half resolution for raw stacks) |
| `--transforms-out <file>` | | Write the alignment as JSON |
| `--transforms-in <file>` | | Reuse a saved alignment |
| `--layers-out <folder>` | | Write the aligned frames as layers |
| `--layer-alpha` | `pyramid` | `pyramid` (blend masks), `regions` (used areas) or `opaque` |
| `--layer-format` | `tif` | `tif` or `png` |
| `--animation-out <file>` | | Write an animation, `.webp`, `.mp4` or `.gif` |
| `--animation-unaligned` | | Show the animation's frames as shot |
| `--animation-side` | 1080 | Long side of the animation in pixels |
| `--glb-out <file>` | | Write the relief with result image baken on it as a 3D model, `.glb` |
| `--glb-depth` | 30 | Height of the model's relief in % of the image width, 0 to 100 |
| `--glb-near` | `auto` | The end of the stack focused nearest: `first`, `last`, or `auto` to read it from the focus distance in the files, else guess it from the magnification change |
| `--adobe-dng-converter[=<path>]` | | Use the installed Adobe DNG Converter for raws stackrr can't read, on macOS and Windows. Add the path if it is not in its standard location |
| `--threads` | all cores | Worker threads |

`--preset reference` turns off stackrr's corrections and rotation, for regression tests. You
won't need it for your photos.

`stackrr compare` prints MAE, RMSE and PSNR between two images and can write a difference image.

## AI agents (MCP)

`stackrr mcp` serves stackrr's tools to AI agents over [MCP](https://modelcontextprotocol.io). An
agent can sort shots on a memory card into brackets, flag odd frames (e.g. flash didn't fire, focus
didn't move, a frame unlike its neighbors), try methods on previews, render, retouch, export and
copy brackets into an archive.

Use the command line tool to invoke the MCP,
`stackrr.exe` or `stackrr` next to the app on Windows and Linux. On macOS run it once in Terminal
(`/path/to/stackrr --version`) and allow it under **System Settings > Privacy & Security**, as for
the app.

Claude Code:

```sh
claude mcp add stackrr -- /path/to/stackrr mcp --allow ~/Pictures/brackets --out ~/Pictures/stacked
```

Claude Desktop, Codex, LM Studio and other clients take the same command in their config. Use full
paths there, `~` is not expanded:

```json
{
  "mcpServers": {
    "stackrr": {
      "command": "/Users/you/bin/stackrr",
      "args": ["mcp", "--allow", "/Users/you/Pictures/brackets", "--out", "/Users/you/Pictures/stacked"]
    }
  }
}
```

| Option | Default | What it does |
| ------ | ------- | ------------ |
| `--allow <dir>` | | Lets the agent read this directory. Repeat for more |
| `--out <dir>` | `Pictures/stackrr` in your home | Where results go unless the agent names a directory |
| `--write <dir>` | | Also lets the agent write here, for example into your archive. Repeat for more |
| `--adobe-dng-converter[=<path>]` | | Use the installed Adobe DNG Converter for raws stackrr can't read, on macOS and Windows. The app's setting has no effect here, and an agent can't turn it on |
| `--threads` | all cores | Worker threads |

The agent reads only camera cards and the `--allow`, `--out` and `--write` dirs. It writes only
to `--out` and `--write`, never to a camera card. Hidden files and, on macOS, your Library directory
stay unread, also inside an allowed location.

Three prompts get an agent started: `sort_card` finds the brackets and odd frames without stacking,
`stack_card` stacks every bracket on a card, `archive_card` copies the brackets into an archive with
notes and a project per bracket. With [exiftool](https://exiftool.org) installed, the agent can also
read every tag of a file.

## Keyboard shortcuts

**Help > Keyboard Shortcuts** (<kbd>⌘/</kbd>) shows this list in the app.

| Files | |
| ----- | - |
| <kbd>⌘O</kbd> | Open folder |
| <kbd>⇧⌘O</kbd> | Open images |
| <kbd>⌥⌘O</kbd> <kbd>⌥⌘S</kbd> | Open, save project |
| <kbd>⌘R</kbd> | Render |
| <kbd>⌘.</kbd> | Cancel render |
| <kbd>⌘S</kbd> | Save output |

| Sources | |
| ------- | - |
| <kbd>⌘A</kbd> <kbd>⇧⌘A</kbd> | Check, uncheck all |
| <kbd>↑</kbd> <kbd>↓</kbd> | Previous, next source |

| View | |
| ---- | - |
| <kbd>⌘1</kbd> to <kbd>⌘4</kbd> | Stack, Retouch, Export, 3D |
| <kbd>D</kbd> | Depth map |
| <kbd>⌘+</kbd> <kbd>⌘-</kbd> | Zoom in, out |
| <kbd>⌘0</kbd> | Fit to window |
| <kbd>⌥⌘0</kbd> | Actual pixels |
| Double-click | Fit or actual pixels |
| Pinch, wheel | Zoom at the pointer |
| Scroll, right-drag | Pan |

| Retouch | |
| ------- | - |
| <kbd>[</kbd> <kbd>]</kbd> | Brush size |
| <kbd>Space</kbd>-drag | Pan |
| <kbd>⌥</kbd>-click | Set the clone source |
| <kbd>F9</kbd> | Select the sharpest frame here |
| <kbd>⌘Z</kbd> <kbd>⇧⌘Z</kbd> | Undo, redo stroke |

| 3D | |
| -- | - |
| Drag, scroll | Turn |
| Pinch, wheel | Zoom |
| Right-drag | Move |
| Double-click, <kbd>⌘0</kbd> | Reset the view |

| App | |
| --- | - |
| <kbd>⌘,</kbd> | Settings |
| <kbd>⌘/</kbd> | Keyboard shortcuts |

On Windows and Linux, <kbd>Ctrl+Y</kbd> redoes as well.

## Updates

**Check for Updates** asks GitHub for the latest release. You can check in the **Help > Check for updates...** menu. If there is a newer version, download it from the
release page in your browser. Replace your old stackrr with the new one. On macOS, allow it under
**System Settings > Privacy & Security** again, as after the first install.

stackrr does not check for updates on its own. It only goes online when you choose.

## Troubleshooting

**macOS won't open the app.** See step 3 of the [install steps](../README.md#macos).

**A raw file isn't supported.** stackrr stacks raws from cameras with a 2x2 Bayer sensor that
[rawler](https://github.com/dnglab/dnglab) can read. Fujifilm X-Trans, Sigma Foveon and monochrome
sensors aren't supported yet. Nikon High Efficiency raws need
[Adobe DNG Converter](https://helpx.adobe.com/camera-raw/using/adobe-dng-converter.html) and its setting
turned on, or convert them to DNG yourself. Please send a
[camera report](https://github.com/bj4rnee/stackrr/issues/new?template=camera_report.yml) if your
camera should work but doesn't.

**A Samsung raw can't be read.** The Galaxy S21 to S23 save raws in a lossless JPEG that the raw
decoder can't read yet. Stack the phone's HEIC or JPEG photos instead.

**Method B looks patchy.** Check that the frames are in focus order. Sort by name or capture time
in the **Selection** menu.

**Halos around the subject.** Try Method D with higher smoothing, raise the radius with A or B, try
**Halo reduction** with C or D, or paint the area from a single frame in **Retouch**.

**Dotted lines in a raw stack.** Make sure **Fix hot pixels** is on.

**Very long stacks.** Stacks of well over 100 frames work. stackrr keeps the frames it needs in
memory, so very long stacks of high-resolution raws can use a lot of RAM. If your computer struggles,
please open an issue with your camera and frame count.
