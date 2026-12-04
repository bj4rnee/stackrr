//! Comparison sheets: crops enlarged without smoothing, in a labeled grid, and crops with a pixel
//! ruler. Labels use a built-in 5x7 pixel font, upper case and ASCII only.

use stackrr_core::Image;

const BACKGROUND: [f32; 3] = [0.11, 0.11, 0.12];
const INK: [f32; 3] = [0.92, 0.92, 0.92];
const MUTED: [f32; 3] = [0.55, 0.55, 0.58];
const GAP: usize = 6;
/// Pixel size of the font's dots.
const DOT: usize = 2;

/// Rows of a glyph, 5 bits each, top first.
fn glyph(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x11, 0x0A, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ' ' => [0; 7],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        ',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        '+' => [0, 0x04, 0x04, 0x1F, 0x04, 0x04, 0],
        '/' => [0, 0x01, 0x02, 0x04, 0x08, 0x10, 0],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '_' => [0, 0, 0, 0, 0, 0, 0x1F],
        '=' => [0, 0, 0x1F, 0, 0x1F, 0, 0],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0, 0x04],
    }
}

/// Width of `s` in pixels.
pub fn text_width(s: &str) -> usize {
    s.chars().count() * 6 * DOT
}

/// Height of a line of text in pixels.
pub const LINE: usize = 7 * DOT;

/// Draw `s` with its top-left corner at `(x, y)`, clipped to the image.
pub fn text(img: &mut Image, x: usize, y: usize, s: &str, color: [f32; 3]) {
    for (i, c) in s.chars().enumerate() {
        let rows = glyph(c);
        for (gy, bits) in rows.iter().enumerate() {
            for gx in 0..5 {
                if bits & (0x10 >> gx) == 0 {
                    continue;
                }
                for dy in 0..DOT {
                    for dx in 0..DOT {
                        let (px, py) = (x + (i * 6 + gx) * DOT + dx, y + gy * DOT + dy);
                        if px < img.w && py < img.h {
                            img.data[(py * img.w + px) * 3..][..3].copy_from_slice(&color);
                        }
                    }
                }
            }
        }
    }
}

/// Distance between the tops of two lines of text.
const LINE_STEP: usize = LINE + 2 * DOT;

/// `s` broken at spaces into lines at most `width` pixels wide. A word longer than a line is cut.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let max = (width / (6 * DOT)).max(1);
    let mut lines: Vec<String> = Vec::new();
    for word in s.split(' ').filter(|w| !w.is_empty()) {
        let word: String = word.chars().take(max).collect();
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= max => {
                line.push(' ');
                line.push_str(&word);
            }
            _ => lines.push(word),
        }
    }
    lines
}

fn filled(w: usize, h: usize, color: [f32; 3]) -> Image {
    let mut img = Image::new(w, h, 3);
    img.data.chunks_mut(3).for_each(|p| p.copy_from_slice(&color));
    img
}

/// Copy `src` enlarged `zoom` times without smoothing to `(x, y)` of `dst`.
fn blit(dst: &mut Image, src: &Image, x: usize, y: usize, zoom: usize) {
    for sy in 0..src.h {
        for sx in 0..src.w {
            let p = src.px(sx, sy);
            let c = if src.c >= 3 { [p[0], p[1], p[2]] } else { [p[0]; 3] };
            for dy in 0..zoom {
                for dx in 0..zoom {
                    let (px, py) = (x + sx * zoom + dx, y + sy * zoom + dy);
                    if px < dst.w && py < dst.h {
                        dst.data[(py * dst.w + px) * 3..][..3].copy_from_slice(&c);
                    }
                }
            }
        }
    }
}

/// A grid of crops: one row per region, one column per result. Cells are `cell` pixels before
/// the zoom, smaller crops (at an output's edge) sit at their top-left. `None` cells stay empty.
/// Column labels wider than a cell wrap onto more lines.
pub fn grid(columns: &[String], rows: &[String], cells: &[Vec<Option<Image>>], cell: (usize, usize), zoom: usize) -> Image {
    let (cw, ch) = (cell.0 * zoom, cell.1 * zoom);
    let left = rows.iter().map(|r| text_width(r)).max().unwrap_or(0) + 2 * GAP;
    let heads: Vec<Vec<String>> = columns.iter().map(|c| wrap(c, cw)).collect();
    let lines = heads.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let top = LINE + (lines - 1) * LINE_STEP + 2 * GAP;
    let w = left + columns.len() * (cw + GAP);
    let h = top + rows.len() * (ch + GAP);
    let mut img = filled(w, h, BACKGROUND);
    for (j, head) in heads.iter().enumerate() {
        for (k, line) in head.iter().enumerate() {
            let x = left + j * (cw + GAP) + cw.saturating_sub(text_width(line)) / 2;
            text(&mut img, x, GAP + k * LINE_STEP, line, INK);
        }
    }
    for (i, label) in rows.iter().enumerate() {
        let y = top + i * (ch + GAP);
        text(&mut img, GAP, y + ch.saturating_sub(LINE) / 2, label, INK);
        for (j, c) in cells.get(i).into_iter().flatten().enumerate() {
            if let Some(c) = c {
                blit(&mut img, c, left + j * (cw + GAP), y, zoom);
            }
        }
    }
    img
}

/// `crop` enlarged `zoom` times with a ruler: canvas coordinates every `step` pixels on the top and
/// left edges, or a multiple of `step` where the numbers would touch. `origin` is the canvas
/// position of the crop's top-left pixel.
pub fn ruled(crop: &Image, origin: (i32, i32), zoom: usize, step: i32) -> Image {
    let label = |v: i32| v.to_string();
    let left = text_width(&label(origin.1 + crop.h as i32)) + 2 * GAP;
    let top = LINE + 2 * GAP;
    let (w, h) = (left + crop.w * zoom, top + crop.h * zoom);
    let mut img = filled(w, h, BACKGROUND);
    blit(&mut img, crop, left, top, zoom);
    // a longer step where the numbers would touch at this zoom
    let room = text_width(&label(origin.0.max(origin.1) + crop.w.max(crop.h) as i32)) + GAP;
    let step = [1, 2, 5, 10, 20, 50].iter().map(|m| step * m).find(|s| *s as usize * zoom >= room).unwrap_or(step * 100);
    let first = |o: i32| (o + step - 1).div_euclid(step) * step;
    let mut v = first(origin.0);
    while v < origin.0 + crop.w as i32 {
        let x = left + ((v - origin.0) as usize) * zoom;
        for y in top - GAP / 2..top {
            img.data[(y * w + x) * 3..][..3].copy_from_slice(&MUTED);
        }
        text(&mut img, x, GAP / 2, &label(v), MUTED);
        v += step;
    }
    let mut v = first(origin.1);
    while v < origin.1 + crop.h as i32 {
        let y = top + ((v - origin.1) as usize) * zoom;
        for x in left - GAP / 2..left {
            img.data[(y * w + x) * 3..][..3].copy_from_slice(&MUTED);
        }
        text(&mut img, GAP / 2, y, &label(v), MUTED);
        v += step;
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_places_crops_and_labels() {
        let mut red = Image::new(4, 3, 3);
        red.data.chunks_mut(3).for_each(|p| p.copy_from_slice(&[1.0, 0.0, 0.0]));
        let g = grid(&["D 4".into(), "B 8 4".into()], &["1".into()], &[vec![Some(red), None]], (4, 3), 3);
        let left = text_width("1") + 2 * GAP;
        // cells 12 pixels wide hold one character per line, so "B 8 4" takes three lines
        let top = LINE + 2 * LINE_STEP + 2 * GAP;
        assert_eq!(g.px(left, top), &[1.0, 0.0, 0.0]);
        assert_eq!(g.px(left + 11, top + 8), &[1.0, 0.0, 0.0]);
        assert_eq!(g.px(left + 12 + GAP, top), &BACKGROUND);
        assert_eq!(g.h, top + 9 + GAP);
    }

    #[test]
    fn labels_wrap_at_spaces_to_the_cell_width() {
        let w = text_width("AFTER THE");
        assert_eq!(wrap("AFTER THE STROKE", w), ["AFTER THE", "STROKE"]);
        assert_eq!(wrap("O3 C 4 HALO", w), ["O3 C 4", "HALO"]);
        assert_eq!(wrap("SHARPEST", text_width("SHARP")), ["SHARP"]);
        assert_eq!(wrap("B 8 4", 1000), ["B 8 4"]);
    }
}
