//! 3D model preview: loaders for STL, OBJ, PLY, 3MF and glTF/GLB, and a small
//! software rasterizer (orthographic, z-buffer, Lambert shading) that turns a
//! mesh into a BGRA image for GPUI. The preview drags to rotate and scrolls
//! to zoom.

use crate::i18n::{tr, trf};
use std::path::{Path, PathBuf};

type V3 = [f32; 3];

pub struct Mesh {
    pub tris: Vec<[V3; 3]>,
    pub min: V3,
    pub max: V3,
}

pub const EXTS: &[&str] = &["stl", "obj", "ply", "3mf", "gltf", "glb"];

/// Meshes larger than this are not previewed (memory and render time).
const MAX_TRIS: usize = 6_000_000;
const MAX_MODEL_BYTES: u64 = 256 << 20;
const MAX_3MF_XML: u64 = 32 << 20;

impl Mesh {
    pub fn new(tris: Vec<[V3; 3]>) -> Result<Self, String> {
        let tris: Vec<[V3; 3]> = tris
            .into_iter()
            .filter(|t| t.iter().flatten().all(|c| c.is_finite()))
            .collect();
        if tris.is_empty() {
            return Err(tr("в файле нет треугольников").into());
        }
        if tris.len() > MAX_TRIS {
            return Err(trf("слишком большая модель: {} треугольников", &[&tris.len()]));
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for t in &tris {
            for v in t {
                for k in 0..3 {
                    min[k] = min[k].min(v[k]);
                    max[k] = max[k].max(v[k]);
                }
            }
        }
        Ok(Self { tris, min, max })
    }

    pub fn size(&self) -> V3 {
        [self.max[0] - self.min[0], self.max[1] - self.min[1], self.max[2] - self.min[2]]
    }
}

pub fn load(path: &Path, ext: &str) -> Result<Mesh, String> {
    let tris = match ext {
        "stl" => load_stl(path)?,
        "obj" => load_obj(path)?,
        "ply" => load_ply(path)?,
        "3mf" => load_3mf(path)?,
        "gltf" | "glb" => load_gltf(path)?,
        _ => return Err(tr("формат не поддерживается").into()),
    };
    Mesh::new(tris)
}

fn load_stl(path: &Path) -> Result<Vec<[V3; 3]>, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mesh = stl_io::read_stl(&mut file).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(mesh.faces.len().min(MAX_TRIS));
    for f in &mesh.faces {
        let (Some(&a), Some(&b), Some(&c)) = (
            mesh.vertices.get(f.vertices[0]),
            mesh.vertices.get(f.vertices[1]),
            mesh.vertices.get(f.vertices[2]),
        ) else {
            return Err(tr("повреждённый STL").into());
        };
        out.push([[a[0], a[1], a[2]], [b[0], b[1], b[2]], [c[0], c[1], c[2]]]);
        if out.len() > MAX_TRIS {
            break;
        }
    }
    Ok(out)
}

fn load_obj(path: &Path) -> Result<Vec<[V3; 3]>, String> {
    let data = crate::util::read_limited(path, MAX_MODEL_BYTES)?;
    let opts = tobj::LoadOptions { triangulate: true, single_index: true, ..Default::default() };
    let mut cur = std::io::Cursor::new(data);
    let (models, _) = tobj::load_obj_buf(&mut cur, &opts, |_| Ok((Vec::new(), Default::default())))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for m in models {
        let p = &m.mesh.positions;
        let v = |i: u32| -> Option<V3> {
            let base = (i as usize).checked_mul(3)?;
            Some([*p.get(base)?, *p.get(base + 1)?, *p.get(base + 2)?])
        };
        for f in m.mesh.indices.as_chunks::<3>().0 {
            if let (Some(a), Some(b), Some(c)) = (v(f[0]), v(f[1]), v(f[2])) {
                out.push([a, b, c]);
                if out.len() > MAX_TRIS {
                    return Ok(out);
                }
            }
        }
    }
    Ok(out)
}

/// PLY: ascii or binary little-endian; vertex x/y/z and face vertex lists.
fn load_ply(path: &Path) -> Result<Vec<[V3; 3]>, String> {
    let data = crate::util::read_limited(path, MAX_MODEL_BYTES)?;
    let end = data.windows(10).position(|w| w == b"end_header").ok_or(tr("нет заголовка PLY"))?;
    let header = String::from_utf8_lossy(&data[..end]);
    let mut body = &data[end + 10..];
    // PLY spec has a single line ending (\r\n or \n) after `end_header`.
    if let Some(rest) = body.strip_prefix(b"\r\n") {
        body = rest;
    } else if let Some(rest) = body.strip_prefix(b"\n") {
        body = rest;
    } else if let Some(rest) = body.strip_prefix(b"\r") {
        body = rest;
    }
    let ascii = header.contains("format ascii");
    if !ascii && !header.contains("binary_little_endian") {
        return Err(tr("PLY: поддерживается ascii и binary_little_endian").into());
    }
    // Elements with their properties: (name, count, [(type, name, list count type)]).
    type PlyProp = (String, String, Option<String>);
    let mut elements: Vec<(String, usize, Vec<PlyProp>)> = Vec::new();
    for line in header.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["element", name, count] => {
                let cnt: usize = count.parse().map_err(|_| tr("PLY обрывается"))?;
                if cnt > MAX_TRIS.saturating_mul(3) {
                    return Err(trf("слишком большая модель: {} треугольников", &[&cnt]));
                }
                elements.push((name.to_string(), cnt, Vec::new()));
            }
            ["property", "list", count_t, item_t, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((item_t.to_string(), name.to_string(), Some(count_t.to_string())));
                }
            }
            ["property", t, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((t.to_string(), name.to_string(), None));
                }
            }
            _ => {}
        }
    }
    let size_of = |t: &str| match t {
        "char" | "uchar" | "int8" | "uint8" => 1,
        "short" | "ushort" | "int16" | "uint16" => 2,
        "int" | "uint" | "float" | "int32" | "uint32" | "float32" => 4,
        "double" | "float64" => 8,
        _ => 4,
    };
    let read_bin = |buf: &[u8], t: &str| -> f64 {
        match t {
            "char" | "int8" => buf[0] as i8 as f64,
            "uchar" | "uint8" => buf[0] as f64,
            "short" | "int16" => i16::from_le_bytes([buf[0], buf[1]]) as f64,
            "ushort" | "uint16" => u16::from_le_bytes([buf[0], buf[1]]) as f64,
            "int" | "int32" => i32::from_le_bytes(buf[..4].try_into().unwrap()) as f64,
            "uint" | "uint32" => u32::from_le_bytes(buf[..4].try_into().unwrap()) as f64,
            "double" | "float64" => f64::from_le_bytes(buf[..8].try_into().unwrap()),
            _ => f32::from_le_bytes(buf[..4].try_into().unwrap()) as f64,
        }
    };
    let mut verts: Vec<V3> = Vec::new();
    let mut tris = Vec::new();
    let mut tokens = if ascii { Some(std::str::from_utf8(body).map_err(|e| e.to_string())?.split_whitespace()) } else { None };
    let mut pos = 0usize;
    // One value of type `t`, from the ascii tokens or the binary body.
    let mut next = |t: &str| -> Result<f64, String> {
        if let Some(tok) = tokens.as_mut() {
            tok.next().ok_or(tr("PLY обрывается"))?.parse::<f64>().map_err(|e| e.to_string())
        } else {
            let n = size_of(t);
            let end_pos = pos.checked_add(n).ok_or(tr("PLY обрывается"))?;
            let b = body.get(pos..end_pos).ok_or(tr("PLY обрывается"))?;
            pos = end_pos;
            Ok(read_bin(b, t))
        }
    };
    for (name, count, props) in &elements {
        if props.is_empty() && *count > 0 {
            continue;
        }
        for _ in 0..*count {
            let mut xyz = [0f32; 3];
            for (t, pname, list) in props {
                match list {
                    Some(count_t) => {
                        let raw_n = next(count_t)?;
                        if !raw_n.is_finite() || raw_n < 0.0 || raw_n > 65536.0 {
                            return Err(tr("PLY обрывается").into());
                        }
                        let n = raw_n as usize;
                        let mut idx = Vec::with_capacity(n.min(4096));
                        for _ in 0..n {
                            let iv = next(t)?;
                            if !iv.is_finite() || iv < 0.0 {
                                return Err(tr("PLY обрывается").into());
                            }
                            idx.push(iv as usize);
                        }
                        if name == "face" {
                            // Fan triangulation of polygons.
                            for k in 1..idx.len().saturating_sub(1) {
                                if let (Some(a), Some(b), Some(c)) =
                                    (verts.get(idx[0]), verts.get(idx[k]), verts.get(idx[k + 1]))
                                {
                                    tris.push([*a, *b, *c]);
                                    if tris.len() > MAX_TRIS {
                                        return Ok(tris);
                                    }
                                }
                            }
                        }
                    }
                    None => {
                        let v = next(t)? as f32;
                        match pname.as_str() {
                            "x" => xyz[0] = v,
                            "y" => xyz[1] = v,
                            "z" => xyz[2] = v,
                            _ => {}
                        }
                    }
                }
            }
            if name == "vertex" {
                verts.push(xyz);
            }
        }
    }
    Ok(tris)
}

/// 3MF: a zip with 3D/3dmodel.model; vertices and triangles of all objects.
fn load_3mf(path: &Path) -> Result<Vec<[V3; 3]>, String> {
    use quick_xml::events::Event;
    let mut zip = folderfox_archive::zip_arc::ZipReader::open(path)?;
    let name = zip
        .entry_names()
        .into_iter()
        .find(|n| n.to_lowercase().ends_with(".model"))
        .ok_or(tr("в 3MF нет модели"))?;
    let xml = zip.read_entry_string_strict(&name, MAX_3MF_XML).map_err(|e| {
        if e == "LIMIT_EXCEEDED" {
            tr("Файл слишком большой для предпросмотра").to_string()
        } else {
            e
        }
    })?;
    let mut reader = quick_xml::Reader::from_str(&xml);
    let (mut verts, mut tris): (Vec<V3>, Vec<[V3; 3]>) = (Vec::new(), Vec::new());
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => {
                let local = e.local_name();
                let attr = |key: &str| -> Option<String> {
                    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == key).map(|a| {
                        a.value.to_string()
                    })
                };
                match local.as_ref() {
                    // A new mesh starts a new vertex list.
                    "mesh" => verts.clear(),
                    "vertex" => {
                        let f = |k: &str| attr(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.);
                        verts.push([f("x"), f("y"), f("z")]);
                    }
                    "triangle" => {
                        let i = |k: &str| attr(k).and_then(|v| v.parse::<usize>().ok());
                        if let (Some(a), Some(b), Some(c)) = (i("v1"), i("v2"), i("v3"))
                            && let (Some(a), Some(b), Some(c)) = (verts.get(a), verts.get(b), verts.get(c))
                        {
                            tris.push([*a, *b, *c]);
                            if tris.len() > MAX_TRIS {
                                return Ok(tris);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(tris)
}

/// The file a glTF names with `uri`: only one in the folder of the model, or
/// below it. A crafted model could otherwise make the preview read any file,
/// a device without an end, or a server that then gets the user's login.
fn gltf_file(dir: &Path, uri: &str) -> Result<PathBuf, String> {
    let refused = || {
        let shown: String = uri.chars().take(80).collect();
        trf("glTF ссылается на файл вне своей папки: {}", &[&shown.escape_debug()])
    };
    let name = crate::portable_props::percent_decode(uri);
    // `:` is part of schemes, drive letters and NTFS streams. Checked before
    // the disk is touched: only looking at `\\server` already connects to it.
    if name.is_empty()
        || name.starts_with(['/', '\\'])
        || name.contains([':', '\0'])
        || name.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(refused());
    }
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let dir = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    // Links are followed here, and may not lead out either.
    let file = std::fs::canonicalize(dir.join(&name)).map_err(|e| format!("{}: {e}", name.escape_debug()))?;
    if file.starts_with(&dir) { Ok(file) } else { Err(refused()) }
}

/// The buffers of a glTF. `gltf::import_buffers` would open whatever path the
/// model names, and read it to the end.
fn gltf_buffers(doc: &gltf::Document, dir: &Path, mut blob: Option<Vec<u8>>) -> Result<Vec<gltf::buffer::Data>, String> {
    let mut out = Vec::new();
    let mut left = MAX_MODEL_BYTES;
    for buffer in doc.buffers() {
        let data = match buffer.source() {
            gltf::buffer::Source::Uri(uri) if !uri.starts_with("data:") => {
                // Refuses all but regular files.
                let mut bytes = crate::util::read_limited(&gltf_file(dir, uri)?, left)?;
                left -= bytes.len() as u64;
                bytes.resize(bytes.len().next_multiple_of(4), 0);
                gltf::buffer::Data(bytes)
            }
            // In the model itself.
            source => gltf::buffer::Data::from_source_and_blob(source, None, &mut blob).map_err(|e| e.to_string())?,
        };
        if data.len() < buffer.length() {
            let e = gltf::Error::BufferLength { buffer: buffer.index(), expected: buffer.length(), actual: data.len() };
            return Err(e.to_string());
        }
        out.push(data);
    }
    Ok(out)
}

fn load_gltf(path: &Path) -> Result<Vec<[V3; 3]>, String> {
    const MAX_DEPTH: usize = 64;
    const MAX_NODES: usize = 65_536;
    let gltf::Gltf { document: doc, blob } = gltf::Gltf::open(path).map_err(|e| e.to_string())?;
    let buffers = gltf_buffers(&doc, path.parent().unwrap_or(Path::new("")), blob)?;
    let mut out = Vec::new();
    let scene = doc.default_scene().or_else(|| doc.scenes().next()).ok_or(tr("нет сцены"))?;
    let mut stack: Vec<(gltf::Node, [[f32; 4]; 4], usize, Vec<usize>)> =
        scene.nodes().map(|n| (n, IDENTITY, 0, Vec::new())).collect();
    let mut visited_nodes = 0usize;
    while let Some((node, parent, depth, ancestors)) = stack.pop() {
        if depth > MAX_DEPTH || ancestors.contains(&node.index()) {
            continue;
        }
        visited_nodes += 1;
        if visited_nodes > MAX_NODES {
            return Err(tr("слишком сложная сцена glTF").into());
        }
        let world = mat_mul(parent, node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d[..]));
                let Some(pos) = reader.read_positions() else { continue };
                let pos: Vec<V3> = pos.map(|p| transform(world, p)).collect();
                match reader.read_indices() {
                    Some(idx) => {
                        let idx: Vec<u32> = idx.into_u32().collect();
                        for f in idx.as_chunks::<3>().0 {
                            if let (Some(a), Some(b), Some(c)) =
                                (pos.get(f[0] as usize), pos.get(f[1] as usize), pos.get(f[2] as usize))
                            {
                                out.push([*a, *b, *c]);
                                if out.len() > MAX_TRIS {
                                    return Ok(out);
                                }
                            }
                        }
                    }
                    None => {
                        for f in pos.as_chunks::<3>().0 {
                            out.push([f[0], f[1], f[2]]);
                            if out.len() > MAX_TRIS {
                                return Ok(out);
                            }
                        }
                    }
                }
            }
        }
        let mut next_anc = ancestors;
        next_anc.push(node.index());
        for c in node.children() {
            stack.push((c, world, depth + 1, next_anc.clone()));
        }
    }
    Ok(out)
}

const IDENTITY: [[f32; 4]; 4] = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]];

/// Column-major 4x4 product a·b (glTF's layout).
fn mat_mul(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut r = [[0f32; 4]; 4];
    for (c, col) in r.iter_mut().enumerate() {
        for (row, cell) in col.iter_mut().enumerate() {
            *cell = (0..4).map(|k| a[k][row] * b[c][k]).sum();
        }
    }
    r
}

fn transform(m: [[f32; 4]; 4], p: V3) -> V3 {
    let mut r = [0f32; 3];
    for (row, out) in r.iter_mut().enumerate() {
        *out = m[0][row] * p[0] + m[1][row] * p[1] + m[2][row] * p[2] + m[3][row];
    }
    r
}

/// View of the model: rotation in radians and zoom factor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        Self { yaw: 0.6, pitch: -0.45, zoom: 1.0 }
    }
}

/// Renders the mesh to a `size`×`size` BGRA image with a transparent
/// background, shaded in `color` (RGB).
pub fn render(mesh: &Mesh, view: View, size: u32, color: [u8; 3]) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }
    let n = size as usize;
    let mut px = vec![0u8; n * n * 4];
    let mut zbuf = vec![f32::NEG_INFINITY; n * n];
    let center = [
        (mesh.min[0] + mesh.max[0]) / 2.,
        (mesh.min[1] + mesh.max[1]) / 2.,
        (mesh.min[2] + mesh.max[2]) / 2.,
    ];
    let ext = mesh.size();
    let radius = (ext[0] * ext[0] + ext[1] * ext[1] + ext[2] * ext[2]).sqrt().max(1e-6) / 2.;
    let scale = size as f32 / (2. * radius) * 0.95 * view.zoom;
    let (sy, cy, sp, cp) = (view.yaw.sin(), view.yaw.cos(), view.pitch.sin(), view.pitch.cos());
    // Models are usually Z-up (STL, 3MF); turn Z-up into screen Y-up.
    let project = |v: &V3| -> V3 {
        let (x, y, z) = (v[0] - center[0], v[2] - center[2], -(v[1] - center[1]));
        let (x, z) = (x * cy + z * sy, -x * sy + z * cy);
        let (y, z) = (y * cp - z * sp, y * sp + z * cp);
        [x * scale + size as f32 / 2., -y * scale + size as f32 / 2., z]
    };
    let light = {
        let l = [0.35f32, 0.55, 0.75];
        let len = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
        [l[0] / len, l[1] / len, l[2] / len]
    };
    for t in &mesh.tris {
        let (a, b, c) = (project(&t[0]), project(&t[1]), project(&t[2]));
        // Face normal in view space; both sides are lit.
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let nrm = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
        let len = (nrm[0] * nrm[0] + nrm[1] * nrm[1] + nrm[2] * nrm[2]).sqrt();
        if len <= f32::EPSILON {
            continue;
        }
        // Screen Y points down: flip it for the light.
        let lambert = ((nrm[0] * light[0] - nrm[1] * light[1] + nrm[2] * light[2]) / len).abs();
        let shade = 0.28 + 0.72 * lambert;
        let rgb = [
            (color[2] as f32 * shade) as u8,
            (color[1] as f32 * shade) as u8,
            (color[0] as f32 * shade) as u8,
        ];
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() < 1e-9 {
            continue;
        }
        let x0 = a[0].min(b[0]).min(c[0]).floor().max(0.) as usize;
        let x1 = (a[0].max(b[0]).max(c[0]).ceil() as usize).min(n.saturating_sub(1));
        let y0 = a[1].min(b[1]).min(c[1]).floor().max(0.) as usize;
        let y1 = (a[1].max(b[1]).max(c[1]).ceil() as usize).min(n.saturating_sub(1));
        if x0 > x1 || y0 > y1 {
            continue;
        }
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            for x in x0..=x1 {
                let pxf = x as f32 + 0.5;
                let w0 = ((b[0] - pxf) * (c[1] - py) - (b[1] - py) * (c[0] - pxf)) / area;
                let w1 = ((c[0] - pxf) * (a[1] - py) - (c[1] - py) * (a[0] - pxf)) / area;
                let w2 = 1. - w0 - w1;
                if w0 < 0. || w1 < 0. || w2 < 0. {
                    continue;
                }
                let z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                let i = y * n + x;
                if z > zbuf[i] {
                    zbuf[i] = z;
                    px[i * 4..i * 4 + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_triangle() {
        let mesh = Mesh::new(vec![[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]]).unwrap();
        let img = render(&mesh, View { yaw: 0., pitch: -1.5, zoom: 1. }, 64, [200, 200, 200]);
        assert!(img.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
    }

    /// A model of one triangle whose points are in the buffer `uri`.
    fn gltf_with(uri: &str) -> String {
        serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "mesh": 0 }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
            "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0] }],
            "bufferViews": [{ "buffer": 0, "byteLength": 36 }],
            "buffers": [{ "uri": uri, "byteLength": 36 }],
        })
        .to_string()
    }

    fn triangle_bytes() -> Vec<u8> {
        [0f32, 0., 0., 1., 0., 0., 0., 1., 0.].iter().flat_map(|c| c.to_le_bytes()).collect()
    }

    #[test]
    fn gltf_reads_buffers_next_to_it() {
        use base64::Engine as _;
        let d = tempfile::tempdir().unwrap();
        let model = d.path().join("m.gltf");
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("my mesh.bin"), triangle_bytes()).unwrap();
        std::fs::write(d.path().join("sub/x..y.bin"), triangle_bytes()).unwrap();
        let inline = format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(triangle_bytes()));
        for uri in ["my%20mesh.bin", "./my mesh.bin", "sub/x..y.bin", inline.as_str()] {
            std::fs::write(&model, gltf_with(uri)).unwrap();
            assert_eq!(load(&model, "gltf").unwrap().tris.len(), 1, "{uri}");
        }
        // Shorter than the model says.
        std::fs::write(d.path().join("short.bin"), [0; 8]).unwrap();
        std::fs::write(&model, gltf_with("short.bin")).unwrap();
        assert!(load(&model, "gltf").is_err());
    }

    #[test]
    fn gltf_reads_nothing_from_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("model");
        std::fs::create_dir(&dir).unwrap();
        // It would load if it were read.
        let secret = d.path().join("secret.bin");
        std::fs::write(&secret, triangle_bytes()).unwrap();
        let (absolute, file_uri) = (secret.to_string_lossy().into_owned(), format!("file://{}", secret.display()));
        let refused = [
            "../secret.bin",
            "%2e%2e/secret.bin",
            "..%2Fsecret.bin",
            "..\\secret.bin",
            "a/../../secret.bin",
            "/dev/zero",
            "%2Fdev%2Fzero",
            "\\\\server\\share\\x.bin",
            "%5C%5Cserver%5Cshare%5Cx.bin",
            "//server/share/x.bin",
            "C:\\x.bin",
            "C:x.bin",
            "x.bin:stream",
            "file:///etc/passwd",
            "file:/etc/passwd",
            "FILE:///etc/passwd",
            "http://host/x.bin",
            "",
            absolute.as_str(),
            file_uri.as_str(),
        ];
        let model = dir.join("m.gltf");
        for uri in refused {
            let e = gltf_file(&dir, uri).unwrap_err();
            assert!(e.contains("glTF"), "{uri}: {e}");
            std::fs::write(&model, gltf_with(uri)).unwrap();
            assert!(load(&model, "gltf").is_err(), "{uri}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn gltf_links_do_not_lead_out() {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("model");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(d.path().join("secret.bin"), triangle_bytes()).unwrap();
        std::fs::write(dir.join("real.bin"), triangle_bytes()).unwrap();
        symlink("../secret.bin", dir.join("out.bin")).unwrap();
        symlink("..", dir.join("up")).unwrap();
        symlink("/dev/zero", dir.join("zero.bin")).unwrap();
        symlink("real.bin", dir.join("in.bin")).unwrap();
        for uri in ["out.bin", "up/secret.bin", "zero.bin"] {
            assert!(gltf_file(&dir, uri).unwrap_err().contains("glTF"), "{uri}");
        }
        assert!(gltf_file(&dir, "in.bin").is_ok());
        // Nor is anything but a regular file read.
        std::fs::write(dir.join("m.gltf"), gltf_with("sub")).unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        assert!(load(&dir.join("m.gltf"), "gltf").is_err());
    }

    #[test]
    fn ascii_ply() {
        let dir = std::env::temp_dir().join("folderfox-ply-test.ply");
        std::fs::write(
            &dir,
            "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
             element face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n1 1 0\n0 1 0\n4 0 1 2 3\n",
        )
        .unwrap();
        let mesh = load(&dir, "ply").unwrap();
        assert_eq!(mesh.tris.len(), 2);
        let _ = std::fs::remove_file(dir);
    }

    #[test]
    fn binary_ply_keeps_leading_newline_bytes() {
        let dir = std::env::temp_dir().join(format!("folderfox-ply-bin-{}.ply", std::process::id()));
        let mut bytes = Vec::from(
            "ply\nformat binary_little_endian 1.0\nelement vertex 3\n\
             property float x\nproperty float y\nproperty float z\n\
             element face 1\nproperty list uchar int vertex_indices\nend_header\n",
        );
        // First vertex x begins with 0x0A ('\n') and y begins with 0x0D ('\r') — must NOT be stripped.
        let v0 = [[0x0A, 0x00, 0x00, 0x00], [0x0D, 0x00, 0x00, 0x00], 0.0f32.to_le_bytes()];
        let v1 = [1.0f32.to_le_bytes(), 0.0f32.to_le_bytes(), 0.0f32.to_le_bytes()];
        let v2 = [0.0f32.to_le_bytes(), 1.0f32.to_le_bytes(), 0.0f32.to_le_bytes()];
        for v in [v0, v1, v2] {
            for coord in v {
                bytes.extend_from_slice(&coord);
            }
        }
        bytes.push(3u8);
        for idx in [0i32, 1, 2] {
            bytes.extend_from_slice(&idx.to_le_bytes());
        }
        std::fs::write(&dir, bytes).unwrap();
        let mesh = load(&dir, "ply").unwrap();
        assert_eq!(mesh.tris.len(), 1);
        let _ = std::fs::remove_file(dir);
    }
}
