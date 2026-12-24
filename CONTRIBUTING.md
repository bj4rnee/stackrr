# Contributing to stackrr

Thanks for helping! Bug reports, camera reports, ideas and code are all welcome.

## Reporting bugs and cameras

Open an [issue](https://github.com/bj4rnee/stackrr/issues/new/choose) and pick a template. The
most useful reports come with a few frames that show the problem. Three frames from the stack are
usually enough. Upload them to a file host of your choice and paste the link.

Camera reports help even when everything works. They tell other photographers which cameras are
known to be fine.

## Building

You need [Rust](https://rustup.rs) 1.95 or newer.

```sh
cargo build --release                   # command line tool in target/release/stackrr
cargo run --release -p stackrr-gui      # the app
cargo run --profile fast -p stackrr-gui # fast build time, for debugging
sh scripts/bundle-macos.sh              # target/release/stackrr.app on macOS
```

`UNIVERSAL=1 sh scripts/bundle-macos.sh` builds one app for Apple Silicon and Intel. It needs both
Rust targets:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

The app icon is compiled from `assets/stackrr.icon` with Xcode 26 or newer. Without Xcode the
bundle uses the flat `assets/stackrr.icns`. After changing `assets/stackrr-icon.svg`, run
`sh scripts/render-icons.sh` (needs `rsvg-convert` from librsvg) to render the PNG and icns
versions again.

## Tests

```sh
cargo test --release
```

`stackrr-core/tests/golden.rs` stacks a synthetic scene with every method and compares the
results with recorded hashes. If you change the output on purpose, record new hashes with
`STACKRR_BLESS=1 cargo test -p stackrr-core --test golden` and explain the change in your pull
request.

The corpus tests in `stackrr-cli/tests/corpus.rs` need a private data set. They are skipped unless
`STACKRR_CORPUS` points to it.

## Code layout

| Crate | Contents |
| ----- | -------- |
| `stackrr-core` | Alignment, focus measures, depth maps, stacking methods and retouching. No file I/O |
| `stackrr-io` | Image files, ICC profiles, EXIF, transform files and layer export |
| `stackrr-raw` | Raw decoding, stacking of the color mosaic, DNG output and raw development |
| `stackrr-cli` | The `stackrr` command |
| `stackrr-gui` | The desktop app, built with egui |

## Pull requests

- Run `cargo fmt` and `cargo test --release` before you push
- Keep a pull request to one topic
- American spelling in code, comments and docs, like 'color' and 'gray'
- For changes to the stacking result, show a before and after crop of a real stack

### Text in the app

- American English
- Short sentences. No semicolons or em-dashes please.
- Separators in status lines are a pipe with two spaces on each side, like `1  |  5184×3888  |  16-bit`
- Hide or gray out controls that do nothing in the current state

## License

stackrr is licensed under the GNU General Public License, version 3 or later. By contributing you
agree that your contribution is licensed the same way.
