//! Relief as a 3D surface: grid mesh drawn by 3D View and triangles of a saved model.

use crate::align::Rect;
use crate::relief::Relief;

/// Longer side of grid in a saved model.
pub const MODEL_SIDE: usize = 640;

/// The relief as a grid mesh: per vertex the grid position in `0..=1`, the depth in `0..=1`
/// (0 at the first frame) and its slope along both grid axes.
pub struct Mesh {
    pub vertices: Vec<[f32; 5]>,
    /// Grid size.
    pub w: usize,
    pub h: usize,
    pub indices: Vec<u32>,
    pub frames: usize,
    /// Height over width of the covered area.
    pub aspect: f32,
    /// Covered area in frame pixels.
    pub area: Rect,
    pub near_first: bool,
}

/// Triangles of a saved model in glTF axes: y up, z toward the viewer.
pub struct Model {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
}

impl Mesh {
    pub fn new(r: &Relief) -> Self {
        let (w, h) = (r.w, r.h);
        let last = (r.frames.max(2) - 1) as f32;
        let d = |x: usize, y: usize| r.depth[y.min(h - 1) * w + x.min(w - 1)] / last;
        let vertices = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let sx = (d(x + 1, y) - d(x.saturating_sub(1), y)) / ((x + 1).min(w - 1) - x.saturating_sub(1)).max(1) as f32 * (w - 1) as f32;
                let sy = (d(x, y + 1) - d(x, y.saturating_sub(1))) / ((y + 1).min(h - 1) - y.saturating_sub(1)).max(1) as f32 * (h - 1) as f32;
                [x as f32 / (w - 1).max(1) as f32, y as f32 / (h - 1).max(1) as f32, d(x, y), sx, sy]
            })
            .collect();
        let mut indices = Vec::with_capacity((w - 1) * (h - 1) * 6);
        for y in 0..h.saturating_sub(1) {
            for x in 0..w.saturating_sub(1) {
                let i = (y * w + x) as u32;
                let (r, b) = (i + 1, i + w as u32);
                indices.extend_from_slice(&[i, b, r, r, b, b + 1]);
            }
        }
        let aspect = (r.area.y2 - r.area.y1) as f32 / (r.area.x2 - r.area.x1).max(1) as f32;
        Self { vertices, w, h, indices, frames: r.frames, aspect, area: r.area, near_first: r.near_first }
    }

    /// The surface as the 3D view draws it, on a grid of at most [`MODEL_SIDE`] points a side.
    /// Grid position `g` gets texture coordinates `g * uv[0..2] + uv[2..4]`. `relief` is the height
    /// over the width, `swap` puts the last frame in front.
    pub fn model(&self, uv: [f32; 4], relief: f32, swap: bool) -> Model {
        let step = self.w.max(self.h).div_ceil(MODEL_SIDE).max(1);
        let axis = |n: usize| {
            let mut v: Vec<usize> = (0..n).step_by(step).collect();
            if v.last() != Some(&(n - 1)) {
                v.push(n - 1);
            }
            v
        };
        let (xs, ys) = (axis(self.w), axis(self.h));
        let (sign, a) = (if swap { -1.0 } else { 1.0 }, self.aspect);
        let count = xs.len() * ys.len();
        let mut m =
            Model { positions: Vec::with_capacity(count), normals: Vec::with_capacity(count), uvs: Vec::with_capacity(count), indices: Vec::new() };
        for &y in &ys {
            for &x in &xs {
                let [gx, gy, d, sx, sy] = self.vertices[y * self.w + x];
                let near = if swap { 1.0 - d } else { d };
                m.positions.push([gx - 0.5, (0.5 - gy) * a, (0.5 - near) * relief]);
                let n = [relief * sign * sx, -relief * sign * sy / a, 1.0];
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                m.normals.push(n.map(|c| c / len));
                m.uvs.push([gx * uv[0] + uv[2], gy * uv[1] + uv[3]]);
            }
        }
        let nx = xs.len() as u32;
        for j in 0..ys.len().saturating_sub(1) as u32 {
            for i in 0..nx.saturating_sub(1) {
                let k = j * nx + i;
                let (r, b) = (k + 1, k + nx);
                m.indices.extend_from_slice(&[k, b, r, r, b, b + 1]);
            }
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ramp from near on the left to far on the right, `w` by `h` grid points.
    fn ramp(w: usize, h: usize) -> Mesh {
        let depth = (0..w * h).map(|i| (i % w) as f32 / (w - 1) as f32 * 4.0).collect();
        let r = Relief { depth, w, h, frames: 5, area: Rect { x1: 0, y1: 0, x2: 2 * w as i32, y2: 2 * h as i32 }, near_first: true };
        Mesh::new(&r)
    }

    #[test]
    fn model_follows_the_view() {
        let m = ramp(5, 3).model([1.0, 1.0, 0.0, 0.0], 0.3, false);
        assert_eq!((m.positions.len(), m.indices.len()), (15, 4 * 2 * 6));
        // corners: left edge nearest, right edge farthest, y up, height over width 0.6
        assert_eq!(m.positions[0], [-0.5, 0.3, 0.15]);
        let last = m.positions[14];
        assert!((last[0] - 0.5).abs() < 1e-6 && (last[1] + 0.3).abs() < 1e-6 && (last[2] + 0.15).abs() < 1e-6, "{last:?}");
        // the surface falls away to the right, so normals lean right, and triangles face them
        for (t, n) in m.indices.chunks(3).zip(m.indices.chunks(3).map(|t| m.normals[t[0] as usize])) {
            let [a, b, c] = [0, 1, 2].map(|k| m.positions[t[k] as usize]);
            let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let face = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            assert!(face[0] * n[0] + face[1] * n[1] + face[2] * n[2] > 0.0);
            assert!(n[0] > 0.0);
        }
        assert_eq!((m.uvs[0], m.uvs[14]), ([0.0, 0.0], [1.0, 1.0]));
    }

    #[test]
    fn model_grid_keeps_the_edges() {
        let m = ramp(MODEL_SIDE + 3, 4).model([1.0; 4], 0.3, true);
        // every second column and the last one
        let cols = MODEL_SIDE.div_ceil(2) + 2;
        assert_eq!(m.positions.len(), cols * 3);
        assert_eq!(m.positions[cols - 1][0], 0.5);
        // swapped: the left edge is now the far one
        assert!(m.positions[0][2] < 0.0);
    }
}
