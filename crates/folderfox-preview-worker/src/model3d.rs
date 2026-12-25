//! Isolated 3D model parsing (`stl`, `obj`, `ply`, `3mf`, `gltf`, `glb`)
//! inside `folderfox-preview-worker`.
//!
//! All file reads are bounded, glTF external buffers may not escape the model's
//! folder, and packed output is capped to fit a single protocol frame.

use std::io::{Cursor, Read as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use folderfox_preview_protocol::{ErrorCode, MAX_PAYLOAD_BYTES};

type V3 = [f32; 3];

/// Meshes larger than this are not previewed (memory and render time).
const MAX_TRIS: usize = 6_000_000;
const MAX_MODEL_BYTES: u64 = 256 << 20;
const MAX_3MF_XML: u64 = 32 << 20;
/// Largest triangle count whose packed 36-bytes-per-triangle payload fits in one frame.
pub const MAX_IPC_TRIS: usize = MAX_PAYLOAD_BYTES / 36;

/// Why a model could not be loaded, with the wire error code to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelError {
    pub code: ErrorCode,
    pub message: String,
}

impl ModelError {
    fn corrupt(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Corrupt, message: message.into() }
    }

    fn limit(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::LimitExceeded, message: message.into() }
    }

    fn unsupported(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Unsupported, message: message.into() }
    }
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ModelError {}

fn too_many(n: usize) -> ModelError {
    ModelError::limit(format!("слишком большая модель: {n} треугольников"))
}

fn read_limited(path: &Path, cap: u64) -> Result<Vec<u8>, ModelError> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Never block on a FIFO or device node if pointed to by a path or symlink.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let f = opts.open(path).map_err(|e| ModelError::corrupt(e.to_string()))?;
    let meta = f.metadata().map_err(|e| ModelError::corrupt(e.to_string()))?;
    if !meta.is_file() {
        return Err(ModelError::corrupt("not a regular file"));
    }
    if meta.len() > cap {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    let mut out = Vec::with_capacity((meta.len() as usize).min(1 << 20));
    f.take(cap + 1).read_to_end(&mut out).map_err(|e| ModelError::corrupt(e.to_string()))?;
    if out.len() as u64 > cap {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    Ok(out)
}

/// Loads all triangles of the model, filtering non-finite coordinates and
/// enforcing the in-memory mesh cap.
fn load_triangles(path: &Path, ext: &str) -> Result<Vec<[V3; 3]>, ModelError> {
    let ext = ext.to_ascii_lowercase();
    let loaded = catch_unwind(AssertUnwindSafe(|| -> Result<Vec<[V3; 3]>, ModelError> {
        match ext.as_str() {
            "stl" => load_stl(path),
            "obj" => load_obj(path),
            "ply" => load_ply(path),
            "3mf" => load_3mf(path),
            "gltf" | "glb" => load_gltf(path),
            _ => Err(ModelError::unsupported("формат не поддерживается")),
        }
    }));
    let tris = match loaded {
        Ok(r) => r?,
        Err(_) => return Err(ModelError::corrupt("файл повреждён или не поддерживается")),
    };
    let tris: Vec<[V3; 3]> =
        tris.into_iter().filter(|t| t.iter().flatten().all(|c| c.is_finite())).collect();
    if tris.is_empty() {
        return Err(ModelError::corrupt("в файле нет треугольников"));
    }
    if tris.len() > MAX_TRIS {
        return Err(too_many(tris.len()));
    }
    Ok(tris)
}

/// Loads and packs all triangles into little-endian `f32` bytes (9 floats = 36 bytes per triangle).
pub fn load_packed(path: &Path, ext: &str) -> Result<(usize, Vec<u8>), ModelError> {
    let tris = load_triangles(path, ext)?;
    let tri_count = tris.len();
    if tri_count > MAX_IPC_TRIS {
        return Err(too_many(tri_count));
    }
    let byte_len = tri_count.checked_mul(36).ok_or_else(|| too_many(tri_count))?;
    if byte_len > MAX_PAYLOAD_BYTES {
        return Err(too_many(tri_count));
    }
    let mut packed = Vec::with_capacity(byte_len);
    for tri in &tris {
        for v in tri {
            for c in v {
                packed.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    Ok((tri_count, packed))
}

fn load_stl(path: &Path) -> Result<Vec<[V3; 3]>, ModelError> {
    let data = read_limited(path, MAX_MODEL_BYTES)?;
    let mut cursor = Cursor::new(data);
    let mesh = stl_io::read_stl(&mut cursor).map_err(|e| ModelError::corrupt(e.to_string()))?;
    if mesh.faces.len() > MAX_TRIS {
        return Err(too_many(mesh.faces.len()));
    }
    let mut out = Vec::with_capacity(mesh.faces.len());
    for f in &mesh.faces {
        let (Some(&a), Some(&b), Some(&c)) = (
            mesh.vertices.get(f.vertices[0]),
            mesh.vertices.get(f.vertices[1]),
            mesh.vertices.get(f.vertices[2]),
        ) else {
            return Err(ModelError::corrupt("повреждённый STL"));
        };
        out.push([[a[0], a[1], a[2]], [b[0], b[1], b[2]], [c[0], c[1], c[2]]]);
    }
    Ok(out)
}

fn load_obj(path: &Path) -> Result<Vec<[V3; 3]>, ModelError> {
    let data = read_limited(path, MAX_MODEL_BYTES)?;
    let opts = tobj::LoadOptions { triangulate: true, single_index: true, ..Default::default() };
    let mut cur = Cursor::new(data);
    let (models, _) = tobj::load_obj_buf(&mut cur, &opts, |_| Ok((Vec::new(), Default::default())))
        .map_err(|e| ModelError::corrupt(e.to_string()))?;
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
                    return Err(too_many(out.len()));
                }
            }
        }
    }
    Ok(out)
}

/// PLY: ascii or binary little-endian; vertex x/y/z and face vertex lists.
fn load_ply(path: &Path) -> Result<Vec<[V3; 3]>, ModelError> {
    let data = read_limited(path, MAX_MODEL_BYTES)?;
    let end = data
        .windows(10)
        .position(|w| w == b"end_header")
        .ok_or_else(|| ModelError::corrupt("нет заголовка PLY"))?;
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
        return Err(ModelError::corrupt("PLY: поддерживается ascii и binary_little_endian"));
    }
    // Elements with their properties: (name, count, [(type, name, list count type)]).
    type PlyProp = (String, String, Option<String>);
    let mut elements: Vec<(String, usize, Vec<PlyProp>)> = Vec::new();
    for line in header.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["element", name, count] => {
                let cnt: usize = count.parse().map_err(|_| ModelError::corrupt("PLY обрывается"))?;
                if cnt > MAX_TRIS.saturating_mul(3) {
                    return Err(too_many(cnt));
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
    let mut tokens = if ascii {
        Some(
            std::str::from_utf8(body)
                .map_err(|e| ModelError::corrupt(e.to_string()))?
                .split_whitespace(),
        )
    } else {
        None
    };
    let mut pos = 0usize;
    // One value of type `t`, from the ascii tokens or the binary body.
    let mut next = |t: &str| -> Result<f64, ModelError> {
        if let Some(tok) = tokens.as_mut() {
            tok.next()
                .ok_or_else(|| ModelError::corrupt("PLY обрывается"))?
                .parse::<f64>()
                .map_err(|e| ModelError::corrupt(e.to_string()))
        } else {
            let n = size_of(t);
            let end_pos = pos.checked_add(n).ok_or_else(|| ModelError::corrupt("PLY обрывается"))?;
            let b = body.get(pos..end_pos).ok_or_else(|| ModelError::corrupt("PLY обрывается"))?;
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
                            return Err(ModelError::corrupt("PLY обрывается"));
                        }
                        let n = raw_n as usize;
                        let mut idx = Vec::with_capacity(n.min(4096));
                        for _ in 0..n {
                            let iv = next(t)?;
                            if !iv.is_finite() || iv < 0.0 {
                                return Err(ModelError::corrupt("PLY обрывается"));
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
                                        return Err(too_many(tris.len()));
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
fn load_3mf(path: &Path) -> Result<Vec<[V3; 3]>, ModelError> {
    use quick_xml::events::Event;
    let file = std::fs::File::open(path).map_err(|e| ModelError::corrupt(e.to_string()))?;
    let meta = file.metadata().map_err(|e| ModelError::corrupt(e.to_string()))?;
    if !meta.is_file() {
        return Err(ModelError::corrupt("not a regular file"));
    }
    if meta.len() > MAX_MODEL_BYTES {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    let mut zip = zip::ZipArchive::new(file).map_err(|e| ModelError::corrupt(e.to_string()))?;
    if zip.len() > 100_000 {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    let mut found = None;
    for i in 0..zip.len() {
        if let Some(name) = zip.name_for_index(i).and_then(Result::ok)
            && name.to_lowercase().ends_with(".model")
        {
            found = Some(i);
            break;
        }
    }
    let idx = found.ok_or_else(|| ModelError::corrupt("в 3MF нет модели"))?;
    let entry = zip.by_index(idx).map_err(|e| ModelError::corrupt(e.to_string()))?;
    if entry.size() > MAX_3MF_XML {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    let mut xml_bytes = Vec::new();
    entry
        .take(MAX_3MF_XML + 1)
        .read_to_end(&mut xml_bytes)
        .map_err(|e| ModelError::corrupt(e.to_string()))?;
    if xml_bytes.len() as u64 > MAX_3MF_XML {
        return Err(ModelError::limit("Файл слишком большой для предпросмотра"));
    }
    let xml = String::from_utf8(xml_bytes).map_err(|e| ModelError::corrupt(e.to_string()))?;
    let mut reader = quick_xml::Reader::from_str(&xml);
    let (mut verts, mut tris): (Vec<V3>, Vec<[V3; 3]>) = (Vec::new(), Vec::new());
    loop {
        match reader.read_event().map_err(|e| ModelError::corrupt(e.to_string()))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => {
                let local = e.local_name();
                let attr = |key: &str| -> Option<String> {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.local_name().as_ref() == key)
                        .map(|a| a.value.to_string())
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
                                return Err(too_many(tris.len()));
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

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The file a glTF names with `uri`: only one in the folder of the model, or
/// below it. A crafted model could otherwise make the preview read any file,
/// a device without an end, or a server that then gets the user's login.
fn gltf_file(dir: &Path, uri: &str) -> Result<PathBuf, ModelError> {
    let refused = || {
        let shown: String = uri.chars().take(80).collect();
        ModelError::corrupt(format!("glTF ссылается на файл вне своей папки: {}", shown.escape_debug()))
    };
    let name = percent_decode(uri);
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
    let dir = std::fs::canonicalize(dir).map_err(|e| ModelError::corrupt(e.to_string()))?;
    // Links are followed here, and may not lead out either.
    let file =
        std::fs::canonicalize(dir.join(&name)).map_err(|e| ModelError::corrupt(format!("{}: {e}", name.escape_debug())))?;
    if file.starts_with(&dir) { Ok(file) } else { Err(refused()) }
}

/// The buffers of a glTF. `gltf::import_buffers` would open whatever path the
/// model names, and read it to the end.
fn gltf_buffers(
    doc: &gltf::Document,
    dir: &Path,
    mut blob: Option<Vec<u8>>,
) -> Result<Vec<gltf::buffer::Data>, ModelError> {
    let mut out = Vec::new();
    let mut left = MAX_MODEL_BYTES;
    for buffer in doc.buffers() {
        let data = match buffer.source() {
            gltf::buffer::Source::Uri(uri) if !uri.starts_with("data:") => {
                // Refuses all but regular files.
                let mut bytes = read_limited(&gltf_file(dir, uri)?, left)?;
                left -= bytes.len() as u64;
                bytes.resize(bytes.len().next_multiple_of(4), 0);
                gltf::buffer::Data(bytes)
            }
            // In the model itself.
            source => gltf::buffer::Data::from_source_and_blob(source, None, &mut blob)
                .map_err(|e| ModelError::corrupt(e.to_string()))?,
        };
        if data.len() < buffer.length() {
            let e = gltf::Error::BufferLength {
                buffer: buffer.index(),
                expected: buffer.length(),
                actual: data.len(),
            };
            return Err(ModelError::corrupt(e.to_string()));
        }
        out.push(data);
    }
    Ok(out)
}

fn load_gltf(path: &Path) -> Result<Vec<[V3; 3]>, ModelError> {
    const MAX_DEPTH: usize = 64;
    const MAX_NODES: usize = 65_536;
    let data = read_limited(path, MAX_MODEL_BYTES)?;
    let gltf::Gltf { document: doc, blob } = gltf::Gltf::from_reader(Cursor::new(data))
        .map_err(|e| ModelError::corrupt(e.to_string()))?;
    let buffers = gltf_buffers(&doc, path.parent().unwrap_or(Path::new("")), blob)?;
    let mut out = Vec::new();
    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .ok_or_else(|| ModelError::corrupt("нет сцены"))?;
    let mut stack: Vec<(gltf::Node, [[f32; 4]; 4], usize, Vec<usize>)> =
        scene.nodes().map(|n| (n, IDENTITY, 0, Vec::new())).collect();
    let mut visited_nodes = 0usize;
    while let Some((node, parent, depth, ancestors)) = stack.pop() {
        if depth > MAX_DEPTH || ancestors.contains(&node.index()) {
            continue;
        }
        visited_nodes += 1;
        if visited_nodes > MAX_NODES {
            return Err(ModelError::corrupt("слишком сложная сцена glTF"));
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
                                    return Err(too_many(out.len()));
                                }
                            }
                        }
                    }
                    None => {
                        for f in pos.as_chunks::<3>().0 {
                            out.push([f[0], f[1], f[2]]);
                            if out.len() > MAX_TRIS {
                                return Err(too_many(out.len()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stl_and_obj_smoke() {
        let d = tempfile::tempdir().unwrap();
        let stl = d.path().join("tri.stl");
        let ascii = b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        std::fs::write(&stl, ascii).unwrap();
        let (count, packed) = load_packed(&stl, "stl").unwrap();
        assert_eq!(count, 1);
        assert_eq!(packed.len(), 36);

        let obj = d.path().join("tri.obj");
        std::fs::write(&obj, "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let (count, packed) = load_packed(&obj, "obj").unwrap();
        assert_eq!(count, 1);
        assert_eq!(packed.len(), 36);
        let f = |i: usize| f32::from_le_bytes(packed[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((f(0), f(1), f(2)), (0., 0., 0.));
        assert_eq!((f(3), f(4), f(5)), (1., 0., 0.));
        assert_eq!((f(6), f(7), f(8)), (0., 1., 0.));
    }

    #[test]
    fn ascii_ply() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("square.ply");
        std::fs::write(
            &path,
            "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
             element face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n1 1 0\n0 1 0\n4 0 1 2 3\n",
        )
        .unwrap();
        let (count, _) = load_packed(&path, "ply").unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn three_mf_smoke() {
        use std::io::Write as _;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("tri.3mf");
        let xml = r#"<?xml version="1.0"?><model><resources><object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources></model>"#;
        let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        w.start_file("3D/3dmodel.model", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(xml.as_bytes()).unwrap();
        w.finish().unwrap();
        let (count, packed) = load_packed(&path, "3mf").unwrap();
        assert_eq!(count, 1);
        assert_eq!(packed.len(), 36);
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
        let inline =
            format!("data:application/octet-stream;base64,{}", base64::engine::general_purpose::STANDARD.encode(triangle_bytes()));
        for uri in ["my%20mesh.bin", "./my mesh.bin", "sub/x..y.bin", inline.as_str()] {
            std::fs::write(&model, gltf_with(uri)).unwrap();
            assert_eq!(load_packed(&model, "gltf").unwrap().0, 1, "{uri}");
        }
        // Shorter than the model says.
        std::fs::write(d.path().join("short.bin"), [0; 8]).unwrap();
        std::fs::write(&model, gltf_with("short.bin")).unwrap();
        assert!(load_packed(&model, "gltf").is_err());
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
            assert!(e.to_string().contains("glTF"), "{uri}: {e}");
            std::fs::write(&model, gltf_with(uri)).unwrap();
            assert!(load_packed(&model, "gltf").is_err(), "{uri}");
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
            assert!(gltf_file(&dir, uri).unwrap_err().to_string().contains("glTF"), "{uri}");
        }
        assert!(gltf_file(&dir, "in.bin").is_ok());
        // Nor is anything but a regular file read.
        std::fs::write(dir.join("m.gltf"), gltf_with("sub")).unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        assert!(load_packed(&dir.join("m.gltf"), "gltf").is_err());
    }
}
