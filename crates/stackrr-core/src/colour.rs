//! Integer colour model of the retouching colour tolerance: RGB to YUV to a brightness, hue and
//! saturation triple, and a weighted difference between two such colours.

use std::sync::OnceLock;

const SIDE: usize = 1024;

struct Tables {
    hue: Vec<u16>,
    sat: Vec<u16>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut hue = vec![0u16; SIDE * SIDE];
        let mut sat = vec![0u16; SIDE * SIDE];
        let deg_per_rad = f32::from_bits(0x4265_2ee1);
        for i in 0..SIDE {
            let v = i as i64 * 64 - 32768;
            let vf = v as i32 as f32;
            let v2 = ((v >> 1) * (v >> 1)) as u32;
            for j in 0..SIDE {
                let u = j as i32 * 64 - 32768;
                let mut deg = (u as f32).atan2(vf) * deg_per_rad;
                if deg < 0.0 {
                    deg += 360.0;
                }
                let w = (deg as i32).wrapping_shl(16);
                let hi = ((w.wrapping_add(0x12c_0000) as i64 * 0x49f4_9f49) as u64 >> 32) as u32 as i32;
                let r = hi.wrapping_sub(w).wrapping_sub(0x12c_0000) as u32;
                hue[j * SIDE + i] = (r >> 8).wrapping_add(r >> 31).wrapping_sub(1) as u16;
                let uh = u / 2;
                let s = ((uh.wrapping_mul(uh) as u32).wrapping_add(v2) as f32).sqrt();
                sat[j * SIDE + i] = ((s + s) as i32) as u16;
            }
        }
        Tables { hue, sat }
    })
}

/// Brightness (luma), hue and saturation relative to brightness of a 16-bit RGB colour.
pub fn hsb(r: i32, g: i32, b: i32) -> [i32; 3] {
    let t = tables();
    let y = (r.wrapping_mul(1225) + g.wrapping_mul(2404) + b.wrapping_mul(467)) >> 12;
    let v = (r.wrapping_mul(2048) + g.wrapping_mul(-1716) + b.wrapping_mul(-332)) >> 12;
    let u = (r.wrapping_mul(-692) + g.wrapping_mul(-1356) + (b << 11)) >> 12;
    let index = |u: i32, v: i32| (((u + 0x8000) >> 6) as usize) * SIDE + ((v + 0x8000) >> 6) as usize;
    let s = t.sat[index(u, v)] as i32;
    let k = (0x4000_0000u32 / (v.unsigned_abs().max(u.unsigned_abs()) + 1)) as i32;
    let h = t.hue[index(k.wrapping_mul(u) >> 15, k.wrapping_mul(v) >> 15)] as i32;
    [y, h, (s << 13) / y.max(1)]
}

/// Weighted distance of two [`hsb`] colours. Hue counts only for saturated colours, hue and
/// saturation less for dark ones.
pub fn hsb_difference(a: [i32; 3], b: [i32; 3]) -> i32 {
    const BRIGHTNESS: i32 = 113;
    const HUE: i32 = 568;
    const SATURATION: i32 = 341;
    let min_s = a[2].min(b[2]);
    let hue_w = if min_s > 999 { HUE } else { min_s.wrapping_mul(HUE) / 1000 };
    let min_b = a[0].min(b[0]);
    let (hue_w, sat_w) = if min_b > 3999 { (hue_w, SATURATION) } else { (min_b.wrapping_mul(hue_w) / 4000, min_b.wrapping_mul(SATURATION) / 4000) };
    let bright_w = BRIGHTNESS + HUE + SATURATION - hue_w - sat_w;
    let mut dh = a[1].wrapping_sub(b[1]).wrapping_abs();
    if dh as u32 > 0x8000 {
        dh = 0x10000 - dh;
    }
    let db = a[0].wrapping_sub(b[0]).wrapping_abs();
    let ds = a[2].wrapping_sub(b[2]).wrapping_abs();
    dh.wrapping_mul(hue_w).wrapping_add(ds.wrapping_mul(sat_w).wrapping_add(db.wrapping_mul(bright_w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_has_no_saturation_and_equal_colours_no_difference() {
        let g = hsb(30000, 30000, 30000);
        assert_eq!(g[0], 30000);
        assert!(g[2] < 100, "{g:?}");
        let c = hsb(40000, 20000, 10000);
        assert_eq!(hsb_difference(c, c), 0);
    }

    #[test]
    fn hue_separates_red_from_blue() {
        let red = hsb(50000, 5000, 5000);
        let blue = hsb(5000, 5000, 50000);
        let red2 = hsb(48000, 6000, 5000);
        assert!(hsb_difference(red, blue) > 20 * hsb_difference(red, red2));
    }
}
