//! WinDirStat-style Squarified Cushion Treemap layout and renderer.
//!
//! - Squarified layout (Bruls, Huizing, van Wijk) keeps item rectangles as close
//!   to squares as possible.
//! - Cushion shading (van Wijk & van de Wetering, 1999) accumulates a parabolic
//!   ridge surface per nesting level so directory hierarchy is immediately
//!   readable visually, just like WinDirStat.
//! - Pure Rust, zero UI/OS dependencies: renders directly into an RGBA/BGRA
//!   pixel buffer and supports O(log N) / linear hit-testing.

/// Input node for treemap layout (flat arena indexed by `usize`).
#[derive(Clone, Debug)]
pub struct TreeNode {
    pub size: u64,
    pub is_dir: bool,
    /// Color index (e.g. derived from file extension) for leaves.
    pub color_rgb: u32,
    pub children: Vec<usize>,
}

/// Parabolic ridge coefficients on x and y:
/// `z(x, y) = ax * x^2 + bx * x + ay * y^2 + by * y`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cushion {
    pub ax: f32,
    pub bx: f32,
    pub ay: f32,
    pub by: f32,
}

impl Cushion {
    /// Adds a cushion ridge over `[x0, x1] x [y0, y1]` with height `h`.
    pub fn add_ridge(&mut self, x0: f32, x1: f32, y0: f32, y1: f32, h: f32) {
        let dx = (x1 - x0).max(1.0);
        let dy = (y1 - y0).max(1.0);
        let kx = 4.0 * h / dx;
        let ky = 4.0 * h / dy;
        self.ax -= kx;
        self.bx += kx * (x0 + x1);
        self.ay -= ky;
        self.by += ky * (y0 + y1);
    }
}

/// One placed leaf rectangle ready for rendering and hit-testing.
#[derive(Clone, Copy, Debug)]
pub struct PlacedLeaf {
    pub node_id: usize,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub color_rgb: u32,
    pub cushion: Cushion,
}

impl PlacedLeaf {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// Cushion rendering parameters (tuned to classic WinDirStat defaults).
#[derive(Clone, Copy, Debug)]
pub struct CushionStyle {
    /// Initial ridge height (WinDirStat default ~0.5).
    pub height: f32,
    /// Scale factor per nesting level (WinDirStat default ~0.85).
    pub scale: f32,
    /// Ambient illumination [0..1].
    pub ambient: f32,
    /// Light vector (lx, ly, lz), normalized internally.
    pub light: [f32; 3],
}

impl Default for CushionStyle {
    fn default() -> Self {
        Self {
            height: 0.5,
            scale: 0.85,
            ambient: 0.16,
            light: [-0.35, -0.35, 0.87],
        }
    }
}

/// Computes a WinDirStat cushion treemap for `root` inside `[0..width] x [0..height]`.
pub fn layout(
    nodes: &[TreeNode],
    root: usize,
    width: f32,
    height: f32,
    style: CushionStyle,
) -> Vec<PlacedLeaf> {
    let mut out = Vec::new();
    if width < 1.0 || height < 1.0 || root >= nodes.len() || nodes[root].size == 0 {
        return out;
    }
    layout_node(
        nodes,
        root,
        0.0,
        0.0,
        width,
        height,
        Cushion::default(),
        style.height,
        style.scale,
        &mut out,
    );
    out
}

#[allow(clippy::too_many_arguments)]
fn layout_node(
    nodes: &[TreeNode],
    id: usize,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    mut cushion: Cushion,
    h: f32,
    scale: f32,
    out: &mut Vec<PlacedLeaf>,
) {
    let w = x1 - x0;
    let ht = y1 - y0;
    if w < 1.0 || ht < 1.0 {
        return;
    }
    let node = &nodes[id];
    cushion.add_ridge(x0, x1, y0, y1, h);

    if !node.is_dir || node.children.is_empty() {
        out.push(PlacedLeaf {
            node_id: id,
            x0,
            y0,
            x1,
            y1,
            color_rgb: node.color_rgb,
            cushion,
        });
        return;
    }

    // Collect non-empty children sorted largest first (required for squarification).
    let mut kids: Vec<(usize, f64)> = node
        .children
        .iter()
        .copied()
        .filter_map(|cid| {
            let s = nodes.get(cid)?.size;
            (s > 0).then_some((cid, s as f64))
        })
        .collect();
    if kids.is_empty() {
        return;
    }
    kids.sort_by(|a, b| b.1.total_cmp(&a.1));

    let total: f64 = kids.iter().map(|(_, s)| *s).sum();
    let rects = squarify(&kids, total, x0, y0, x1, y1);
    let next_h = h * scale;
    for (cid, rx0, ry0, rx1, ry1) in rects {
        layout_node(nodes, cid, rx0, ry0, rx1, ry1, cushion, next_h, scale, out);
    }
}

/// Squarified treemap strip subdivision over `items` (already sorted descending).
fn squarify(
    items: &[(usize, f64)],
    total: f64,
    mut x0: f32,
    mut y0: f32,
    x1: f32,
    y1: f32,
) -> Vec<(usize, f32, f32, f32, f32)> {
    let mut out = Vec::with_capacity(items.len());
    if items.is_empty() || total <= 0.0 {
        return out;
    }
    let total_area = ((x1 - x0) as f64) * ((y1 - y0) as f64);
    if total_area <= 0.0 {
        return out;
    }
    let scale = total_area / total;
    let mut i = 0usize;

    while i < items.len() {
        let rem_w = (x1 - x0) as f64;
        let rem_h = (y1 - y0) as f64;
        if rem_w < 0.5 || rem_h < 0.5 {
            break;
        }
        let horizontal = rem_w >= rem_h;
        let side = if horizontal { rem_h } else { rem_w };

        let mut row_end = i + 1;
        let mut row_sum = items[i].1 * scale;
        let mut best_worst = worst_ratio(items, i, row_end, row_sum, side, scale);

        while row_end < items.len() {
            let next_sum = row_sum + items[row_end].1 * scale;
            let next_worst = worst_ratio(items, i, row_end + 1, next_sum, side, scale);
            if next_worst <= best_worst {
                row_sum = next_sum;
                best_worst = next_worst;
                row_end += 1;
            } else {
                break;
            }
        }

        let strip = if side > 0.0 { (row_sum / side) as f32 } else { 0.0 };
        if horizontal {
            let mut cy = y0;
            let nx0 = (x0 + strip).min(x1);
            for &(cid, sz) in &items[i..row_end] {
                let frac = if row_sum > 0.0 { (sz * scale) / row_sum } else { 0.0 };
                let ny = (cy + (rem_h * frac) as f32).min(y1);
                out.push((cid, x0, cy, nx0, ny));
                cy = ny;
            }
            x0 = nx0;
        } else {
            let mut cx = x0;
            let ny0 = (y0 + strip).min(y1);
            for &(cid, sz) in &items[i..row_end] {
                let frac = if row_sum > 0.0 { (sz * scale) / row_sum } else { 0.0 };
                let nx = (cx + (rem_w * frac) as f32).min(x1);
                out.push((cid, cx, y0, nx, ny0));
                cx = nx;
            }
            y0 = ny0;
        }
        i = row_end;
    }
    out
}

fn worst_ratio(
    items: &[(usize, f64)],
    start: usize,
    end: usize,
    row_sum: f64,
    side: f64,
    scale: f64,
) -> f64 {
    if row_sum <= 0.0 || side <= 0.0 || start >= end {
        return f64::INFINITY;
    }
    let s2 = row_sum * row_sum;
    let w2 = side * side;
    let r_max = items[start].1 * scale;
    let r_min = items[end - 1].1 * scale;
    if r_min <= 0.0 {
        return f64::INFINITY;
    }
    (w2 * r_max / s2).max(s2 / (w2 * r_min))
}

/// Renders placed leaves into a tightly packed BGRA pixel buffer (`width * height * 4` bytes)
/// using WinDirStat cushion shading. Optionally highlights a `selected_node` or `highlight_color`.
pub fn render_bgra(
    leaves: &[PlacedLeaf],
    width: u32,
    height: u32,
    style: CushionStyle,
    selected_node: Option<usize>,
    highlight_color: Option<u32>,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut buf = vec![0u8; w * h * 4];
    // Fill dark background (#141518).
    for px in buf.as_chunks_mut::<4>().0 {
        px[0] = 0x18;
        px[1] = 0x15;
        px[2] = 0x14;
        px[3] = 0xFF;
    }

    let l_len = (style.light[0].powi(2) + style.light[1].powi(2) + style.light[2].powi(2))
        .sqrt()
        .max(1e-6);
    let (lx, ly, lz) = (
        style.light[0] / l_len,
        style.light[1] / l_len,
        style.light[2] / l_len,
    );
    let ia = style.ambient.clamp(0.0, 1.0);
    let is_diffuse = (1.0 - ia).max(0.0);

    for leaf in leaves {
        let ix0 = (leaf.x0.floor() as isize).clamp(0, w as isize) as usize;
        let iy0 = (leaf.y0.floor() as isize).clamp(0, h as isize) as usize;
        let ix1 = (leaf.x1.ceil() as isize).clamp(0, w as isize) as usize;
        let iy1 = (leaf.y1.ceil() as isize).clamp(0, h as isize) as usize;
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }

        let r_base = ((leaf.color_rgb >> 16) & 0xFF) as f32;
        let g_base = ((leaf.color_rgb >> 8) & 0xFF) as f32;
        let b_base = (leaf.color_rgb & 0xFF) as f32;

        let dim = match highlight_color {
            Some(c) if c != leaf.color_rgb => 0.35,
            _ => 1.0,
        };
        let is_sel = selected_node == Some(leaf.node_id);

        let c = leaf.cushion;
        for py in iy0..iy1 {
            let y = py as f32 + 0.5;
            let ny = -(2.0 * c.ay * y + c.by);
            let row_off = py * w * 4;
            for px in ix0..ix1 {
                let border = is_sel
                    && (px == ix0 || px + 1 == ix1 || py == iy0 || py + 1 == iy1);
                let off = row_off + px * 4;
                if border {
                    buf[off] = 0xFF;
                    buf[off + 1] = 0xFF;
                    buf[off + 2] = 0xFF;
                    buf[off + 3] = 0xFF;
                    continue;
                }
                let x = px as f32 + 0.5;
                let nx = -(2.0 * c.ax * x + c.bx);
                let inv_norm = (nx * nx + ny * ny + 1.0).sqrt().recip();
                let cos_a = ((nx * lx + ny * ly + lz) * inv_norm).max(0.0);
                let shade = ((ia + is_diffuse * cos_a) * dim).clamp(0.0, 1.35);

                buf[off] = (b_base * shade).clamp(0.0, 255.0) as u8;
                buf[off + 1] = (g_base * shade).clamp(0.0, 255.0) as u8;
                buf[off + 2] = (r_base * shade).clamp(0.0, 255.0) as u8;
                buf[off + 3] = 0xFF;
            }
        }
    }
    buf
}

/// Finds the leaf under `(x, y)`.
pub fn hit_test(leaves: &[PlacedLeaf], x: f32, y: f32) -> Option<PlacedLeaf> {
    leaves.iter().copied().find(|l| l.contains(x, y))
}

/// Deterministic WinDirStat-like vivid palette for file extensions.
pub fn extension_color(ext: &str) -> u32 {
    const PALETTE: &[u32] = &[
        0x3B82F6, // blue
        0xEF4444, // red
        0x22C55E, // green
        0xF59E0B, // amber
        0xA855F7, // purple
        0x06B6D4, // cyan
        0xEC4899, // pink
        0x84CC16, // lime
        0xF97316, // orange
        0x14B8A6, // teal
        0x6366F1, // indigo
        0xEAB308, // yellow
    ];
    if ext.is_empty() {
        return 0x64748B; // slate for extensionless
    }
    let mut h: u32 = 2166136261;
    for b in ext.bytes() {
        h = (h ^ b.to_ascii_lowercase() as u32).wrapping_mul(16777619);
    }
    PALETTE[(h as usize) % PALETTE.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cushion_treemap_layouts_and_renders() {
        let nodes = vec![
            TreeNode { size: 1000, is_dir: true, color_rgb: 0, children: vec![1, 2, 3] },
            TreeNode { size: 600, is_dir: false, color_rgb: 0x3B82F6, children: vec![] },
            TreeNode { size: 300, is_dir: false, color_rgb: 0xEF4444, children: vec![] },
            TreeNode { size: 100, is_dir: false, color_rgb: 0x22C55E, children: vec![] },
        ];
        let leaves = layout(&nodes, 0, 200.0, 100.0, CushionStyle::default());
        assert_eq!(leaves.len(), 3);
        let area: f32 = leaves.iter().map(|l| (l.x1 - l.x0) * (l.y1 - l.y0)).sum();
        assert!((area - 20_000.0).abs() < 10.0, "area={area}");
        assert!(hit_test(&leaves, 10.0, 10.0).is_some());

        let px = render_bgra(&leaves, 200, 100, CushionStyle::default(), Some(1), None);
        assert_eq!(px.len(), 200 * 100 * 4);
    }
}
