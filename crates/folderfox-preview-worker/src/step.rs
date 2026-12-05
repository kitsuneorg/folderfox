//! Truck STEP tessellation inside `folderfox-preview-worker`.

use std::io::Read as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use truck_meshalgo::prelude::*;
use truck_stepio::r#in::{Table, ruststep};

const MAX_MESH_BYTES: u64 = 60 << 20;
const MAX_TRIS: usize = 3_000_000;

thread_local! {
    static QUIET_PANIC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn install_quiet_hook_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if !QUIET_PANIC.with(|q| q.get()) {
                prev(info);
            }
        }));
    });
}

fn mesh_from(src: &str) -> Result<Vec<[[f32; 3]; 3]>, String> {
    let exchange = ruststep::parser::parse(src).map_err(|e| format!("не удалось разобрать STEP: {e}"))?;
    let data = exchange.data.first().ok_or("в файле нет секции DATA")?;
    let table = Table::from_data_section(data);
    let mut tris: Vec<[[f32; 3]; 3]> = Vec::new();
    let mut tried = 0usize;
    let mut last_err = String::new();
    for shell in table.shell.values() {
        if tris.len() >= MAX_TRIS {
            break;
        }
        tried += 1;
        let r = catch_unwind(AssertUnwindSafe(|| -> Result<Vec<[[f32; 3]; 3]>, String> {
            let cs = table.to_compressed_shell(shell).map_err(|e| e.to_string())?;
            let mut lo = [f64::MAX; 3];
            let mut hi = [f64::MIN; 3];
            for v in &cs.vertices {
                for (k, c) in [v.x, v.y, v.z].into_iter().enumerate() {
                    lo[k] = lo[k].min(c);
                    hi[k] = hi[k].max(c);
                }
            }
            let diag = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt();
            let tol = if diag.is_finite() && diag > 1e-6 { (diag * 0.004).max(1e-4) } else { 0.01 };
            let poly = cs.robust_triangulation(tol).to_polygon();
            let pos = poly.positions();
            let mut out = Vec::new();
            for t in poly.faces().triangle_iter() {
                let mut tri = [[0f32; 3]; 3];
                for (k, v) in t.iter().enumerate() {
                    let p = pos.get(v.pos).ok_or("битая сетка")?;
                    tri[k] = [p.x as f32, p.y as f32, p.z as f32];
                }
                if tri.iter().flatten().all(|c| c.is_finite()) {
                    out.push(tri);
                }
            }
            Ok(out)
        }));
        match r {
            Ok(Ok(t)) => tris.extend(t),
            Ok(Err(e)) => last_err = e,
            Err(_) => last_err = "неподдерживаемая геометрия".into(),
        }
    }
    if tris.is_empty() {
        return Err(if tried == 0 {
            "в файле нет оболочек (shell)".to_string()
        } else {
            last_err
        });
    }
    tris.truncate(MAX_TRIS);
    Ok(tris)
}

/// Tessellates a STEP file and packs the resulting triangles into raw little-endian `f32` bytes
/// (9 floats = 36 bytes per triangle).
pub fn tessellate_packed(path: &Path) -> Result<(usize, Vec<u8>), String> {
    let f = std::fs::File::open(path).map_err(|e| format!("Не удалось открыть файл: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > MAX_MESH_BYTES {
        return Err("файл слишком большой".into());
    }
    let mut buf = Vec::new();
    f.take(MAX_MESH_BYTES).read_to_end(&mut buf).map_err(|e| format!("Ошибка чтения: {e}"))?;
    let src = String::from_utf8_lossy(&buf);
    if !src.trim_start().starts_with("ISO-10303-21") {
        return Err("это не STEP-файл".into());
    }
    install_quiet_hook_once();
    struct QuietGuard;
    impl Drop for QuietGuard {
        fn drop(&mut self) {
            QUIET_PANIC.with(|q| q.set(false));
        }
    }
    QUIET_PANIC.with(|q| q.set(true));
    let _guard = QuietGuard;
    let tris = match catch_unwind(AssertUnwindSafe(|| mesh_from(&src))) {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("неподдерживаемая геометрия".into()),
    };
    let tri_count = tris.len();
    let mut packed = Vec::with_capacity(tri_count * 36);
    for tri in &tris {
        for v in tri {
            for c in v {
                packed.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    Ok((tri_count, packed))
}
