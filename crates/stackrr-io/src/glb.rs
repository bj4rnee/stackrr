//! Textured triangle meshes as binary glTF 2.0 (.glb): one file with the geometry and a JPEG
//! texture, which Blender and web viewers open.

use crate::save::write_atomic;
use anyhow::{Result, ensure};
use serde_json::json;
use std::io::Write;
use std::path::Path;

/// JPEG quality of the texture.
const QUALITY: u8 = 92;

/// A mesh with one texture. Positions in glTF axes (y up, z toward the viewer), texture
/// coordinates from the top left corner, triangles counterclockwise from the front.
pub struct TexturedMesh<'a> {
    pub positions: &'a [[f32; 3]],
    pub normals: &'a [[f32; 3]],
    pub uvs: &'a [[f32; 2]],
    pub indices: &'a [u32],
    /// 8-bit sRGB, `w x h` pixels.
    pub rgb: &'a [u8],
    pub w: usize,
    pub h: usize,
    pub name: &'a str,
}

pub fn save_glb(mesh: &TexturedMesh, path: &Path) -> Result<()> {
    let bytes = encode_glb(mesh)?;
    write_atomic(path, |f| Ok(f.write_all(&bytes)?))
}

fn encode_glb(m: &TexturedMesh) -> Result<Vec<u8>> {
    let n = m.positions.len();
    ensure!(n > 0 && m.normals.len() == n && m.uvs.len() == n, "mesh attributes differ in length");
    ensure!(!m.indices.is_empty() && m.indices.len().is_multiple_of(3) && m.indices.iter().all(|&i| (i as usize) < n), "bad triangle indices");
    ensure!(m.rgb.len() == m.w * m.h * 3, "texture size");
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, QUALITY).encode(m.rgb, m.w as u32, m.h as u32, image::ExtendedColorType::Rgb8)?;

    // Binary chunk: positions, normals, texture coordinates, indices, then the JPEG, each 4-byte aligned
    let mut bin = Vec::new();
    let mut views = Vec::new();
    let mut add = |bytes: &[u8], target: Option<u32>| {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut v = json!({ "buffer": 0, "byteOffset": bin.len(), "byteLength": bytes.len() });
        if let Some(t) = target {
            v["target"] = json!(t);
        }
        views.push(v);
        bin.extend_from_slice(bytes);
    };
    const ARRAY_BUFFER: u32 = 34962;
    const ELEMENT_ARRAY_BUFFER: u32 = 34963;
    add(&le_bytes(m.positions.as_flattened()), Some(ARRAY_BUFFER));
    add(&le_bytes(m.normals.as_flattened()), Some(ARRAY_BUFFER));
    add(&le_bytes(m.uvs.as_flattened()), Some(ARRAY_BUFFER));
    let indices: Vec<u8> = m.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
    add(&indices, Some(ELEMENT_ARRAY_BUFFER));
    add(&jpeg, None);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let (min, max) = m
        .positions
        .iter()
        .fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), p| ([0, 1, 2].map(|k| lo[k].min(p[k])), [0, 1, 2].map(|k| hi[k].max(p[k]))));
    const FLOAT: u32 = 5126;
    const UNSIGNED_INT: u32 = 5125;
    let doc = json!({
        "asset": { "version": "2.0", "generator": format!("stackrr {}", env!("CARGO_PKG_VERSION")) },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0, "name": m.name }],
        "meshes": [{ "name": m.name, "primitives": [{
            "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 },
            "indices": 3,
            "material": 0,
        }] }],
        "materials": [{
            "name": m.name,
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 }, "metallicFactor": 0.0, "roughnessFactor": 1.0 },
            "doubleSided": true,
        }],
        "textures": [{ "sampler": 0, "source": 0 }],
        // linear, mipmapped, clamped at the edges
        "samplers": [{ "magFilter": 9729, "minFilter": 9987, "wrapS": 33071, "wrapT": 33071 }],
        "images": [{ "bufferView": 4, "mimeType": "image/jpeg" }],
        "accessors": [
            { "bufferView": 0, "componentType": FLOAT, "count": n, "type": "VEC3", "min": min, "max": max },
            { "bufferView": 1, "componentType": FLOAT, "count": n, "type": "VEC3" },
            { "bufferView": 2, "componentType": FLOAT, "count": n, "type": "VEC2" },
            { "bufferView": 3, "componentType": UNSIGNED_INT, "count": m.indices.len(), "type": "SCALAR" },
        ],
        "bufferViews": views,
        "buffers": [{ "byteLength": bin.len() }],
    });
    let mut json = serde_json::to_vec(&doc)?;
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let total = 12 + 8 + json.len() + 8 + bin.len();
    ensure!(total < u32::MAX as usize, "model larger than 4 GB");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    Ok(out)
}

fn le_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quad_round_trip() {
        let positions = [[-0.5, 0.5, 0.0], [0.5, 0.5, 0.1], [-0.5, -0.5, 0.0], [0.5, -0.5, 0.0]];
        let normals = [[0.0, 0.0, 1.0]; 4];
        let uvs = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let indices = [0, 2, 1, 1, 2, 3];
        let rgb: Vec<u8> = (0..8 * 6 * 3).map(|i| (i * 5 % 256) as u8).collect();
        let mesh = TexturedMesh { positions: &positions, normals: &normals, uvs: &uvs, indices: &indices, rgb: &rgb, w: 8, h: 6, name: "relief" };
        let glb = encode_glb(&mesh).unwrap();
        let u32_at = |i: usize| u32::from_le_bytes(glb[i..i + 4].try_into().unwrap()) as usize;
        assert_eq!((&glb[..4], u32_at(4), u32_at(8)), (b"glTF".as_slice(), 2, glb.len()));
        let json_len = u32_at(12);
        assert_eq!(&glb[16..20], b"JSON");
        assert_eq!(json_len % 4, 0);
        let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        let bin_at = 20 + json_len;
        assert_eq!(&glb[bin_at + 4..bin_at + 8], b"BIN\0");
        let bin = &glb[bin_at + 8..];
        assert_eq!(bin.len(), u32_at(bin_at));
        assert_eq!(doc["buffers"][0]["byteLength"], bin.len());
        assert_eq!(doc["accessors"][0]["count"], 4);
        assert_eq!(doc["accessors"][0]["max"], json!([0.5, 0.5, 0.1f32]));
        assert_eq!(doc["accessors"][3]["count"], 6);
        let view = |k: usize| {
            let v = &doc["bufferViews"][k];
            let off = v["byteOffset"].as_u64().unwrap() as usize;
            assert_eq!(off % 4, 0);
            &bin[off..off + v["byteLength"].as_u64().unwrap() as usize]
        };
        assert_eq!(view(3), indices.iter().flat_map(|i: &u32| i.to_le_bytes()).collect::<Vec<_>>());
        assert_eq!(f32::from_le_bytes(view(0)[20..24].try_into().unwrap()), 0.1);
        assert_eq!(&view(4)[..2], &[0xff, 0xd8], "JPEG");
        let tex = image::load_from_memory(view(4)).unwrap();
        assert_eq!((tex.width(), tex.height()), (8, 6));
    }

    #[test]
    fn rejects_bad_indices() {
        let p = [[0.0; 3]; 3];
        let mesh = TexturedMesh { positions: &p, normals: &p, uvs: &[[0.0; 2]; 3], indices: &[0, 1, 3], rgb: &[0; 3], w: 1, h: 1, name: "x" };
        assert!(encode_glb(&mesh).is_err());
    }
}
