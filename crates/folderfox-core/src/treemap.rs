//! Pictures of a size tree: a squarified cushion treemap and rings.
//!
//! - Squarified layout (Bruls, Huizing, van Wijk) keeps item rectangles as
//!   close to squares as possible; folders near the top get a strip for their
//!   name.
//! - Cushion shading (van Wijk & van de Wetering, 1999) adds a parabolic
//!   ridge per nesting level, so the hierarchy can be seen.
//! - Rings show one level of folders per ring.
//! - No UI or OS dependencies: draws into a BGRA pixel buffer.

use std::ops::Range;

/// The tree to draw, by node number.
pub trait Source {
    fn size(&self, id: usize) -> u64;
    /// The biggest first.
    fn children(&self, id: usize) -> Range<usize>;
}

/// Parabolic ridge coefficients on x and y:
/// `z(x, y) = ax * x^2 + bx * x + ay * y^2 + by * y`.
#[derive(Clone, Copy, Debug, Default)]
struct Cushion {
    ax: f32,
    bx: f32,
    ay: f32,
    by: f32,
}

impl Cushion {
    /// Adds a ridge of height `h` over `[x0, x1] x [y0, y1]`.
    fn add_ridge(&mut self, x0: f32, x1: f32, y0: f32, y1: f32, h: f32) {
        let kx = 4.0 * h / (x1 - x0).max(1.0);
        let ky = 4.0 * h / (y1 - y0).max(1.0);
        self.ax -= kx;
        self.bx += kx * (x0 + x1);
        self.ay -= ky;
        self.by += ky * (y0 + y1);
    }
}

/// A file, or a folder too small to look into.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub id: usize,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    cushion: Cushion,
}

impl Block {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }
}

/// A folder with a strip for its name on top.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub id: usize,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub strip: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Map {
    pub blocks: Vec<Block>,
    pub frames: Vec<Frame>,
}

impl Map {
    /// The block under a point, else the folder whose strip is there.
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let block = self.blocks.iter().find(|b| b.contains(x, y)).map(|b| b.id);
        block.or_else(|| {
            let inside = |f: &&Frame| x >= f.x0 && x < f.x1 && y >= f.y0 && y < f.y1;
            self.frames.iter().rev().find(inside).map(|f| f.id)
        })
    }
}

/// Blocks with a side shorter than this are not divided further (px).
const TOO_SMALL: f32 = 3.0;
/// Levels of folders that get a strip.
const FRAME_LEVELS: usize = 3;
const LIGHT: [f32; 3] = [-0.35, -0.35, 0.87];
const AMBIENT: f32 = 0.5;
const RIDGE: f32 = 0.16;
const RIDGE_SCALE: f32 = 0.9;

/// Places what is inside `root` into `width` x `height` pixels. `strip` is
/// the height of the folder names.
pub fn layout(src: &impl Source, root: usize, width: f32, height: f32, strip: f32) -> Map {
    let mut map = Map::default();
    if width >= 1.0 && height >= 1.0 && src.size(root) > 0 {
        let area = [0.0, 0.0, width, height];
        place(src, root, area, Cushion::default(), RIDGE, 0, strip, &mut map);
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn place(
    src: &impl Source,
    id: usize,
    [x0, y0, x1, y1]: [f32; 4],
    mut cushion: Cushion,
    ridge: f32,
    level: usize,
    strip: f32,
    map: &mut Map,
) {
    if x1 - x0 < 0.5 || y1 - y0 < 0.5 {
        return;
    }
    cushion.add_ridge(x0, x1, y0, y1, ridge);
    let kids = src.children(id);
    let small = (x1 - x0).min(y1 - y0) < TOO_SMALL;
    if level > 0 && (kids.is_empty() || small) {
        map.blocks.push(Block { id, x0, y0, x1, y1, cushion });
        return;
    }
    let mut top = y0;
    if level > 0 && level <= FRAME_LEVELS && x1 - x0 > strip * 3.0 && y1 - y0 > strip * 2.5 {
        map.frames.push(Frame { id, x0, y0, x1, y1, strip });
        top += strip;
    }
    let items: Vec<(usize, f64)> =
        kids.map(|k| (k, src.size(k) as f64)).take_while(|k| k.1 > 0.0).collect();
    let total: f64 = items.iter().map(|i| i.1).sum();
    for (k, a, b, c, d) in squarify(&items, total, x0, top, x1, y1) {
        place(src, k, [a, b, c, d], cushion, ridge * RIDGE_SCALE, level + 1, strip, map);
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

/// How a node is painted: its colour, and whether it stands back because
/// something else is highlighted.
pub type Paint<'a> = &'a dyn Fn(usize) -> (u32, bool);

fn filled(width: u32, height: u32, ground: u32) -> Vec<u8> {
    let [b, g, r, _] = ground.to_le_bytes();
    [b, g, r, 0xFF].repeat(width as usize * height as usize)
}

fn put(buf: &mut [u8], at: usize, rgb: [f32; 3], shade: f32) {
    buf[at] = (rgb[2] * shade).clamp(0.0, 255.0) as u8;
    buf[at + 1] = (rgb[1] * shade).clamp(0.0, 255.0) as u8;
    buf[at + 2] = (rgb[0] * shade).clamp(0.0, 255.0) as u8;
}

/// The colour mixed into the ground when it stands back.
fn tone(color: u32, back: bool, ground: u32) -> [f32; 3] {
    let part = |shift: u32| {
        let (c, g) = (((color >> shift) & 0xFF) as f32, ((ground >> shift) & 0xFF) as f32);
        if back { g + (c - g) * 0.18 } else { c }
    };
    [part(16), part(8), part(0)]
}

/// Draws a map into BGRA pixels on the colour `ground`.
pub fn paint_map(map: &Map, width: u32, height: u32, ground: u32, paint: Paint) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let mut buf = filled(width, height, ground);
    let len = LIGHT.iter().map(|v| v * v).sum::<f32>().sqrt();
    let [lx, ly, lz] = LIGHT.map(|v| v / len);
    for b in &map.blocks {
        let (px0, px1) = ((b.x0.round() as usize).min(w), (b.x1.round() as usize).min(w));
        let (py0, py1) = ((b.y0.round() as usize).min(h), (b.y1.round() as usize).min(h));
        let (color, back) = paint(b.id);
        let rgb = tone(color, back, ground);
        let c = b.cushion;
        for py in py0..py1 {
            let ny = -(2.0 * c.ay * (py as f32 + 0.5) + c.by);
            for px in px0..px1 {
                let nx = -(2.0 * c.ax * (px as f32 + 0.5) + c.bx);
                let cos = ((nx * lx + ny * ly + lz) / (nx * nx + ny * ny + 1.0).sqrt()).max(0.0);
                let shade = if back { 1.0 } else { AMBIENT + (1.0 - AMBIENT) * cos * 1.1 };
                put(&mut buf, (py * w + px) * 4, rgb, shade);
            }
        }
    }
    buf
}

/// A folder or file in the rings, angles in turns clockwise from the top.
#[derive(Clone, Copy, Debug)]
pub struct Arc {
    pub id: usize,
    pub ring: usize,
    pub from: f32,
    pub to: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Rings {
    /// Arcs of each ring in the order of their angle.
    pub rings: Vec<Vec<Arc>>,
    pub size: f32,
}

/// The hole in the middle, measured in rings.
const HOLE: f32 = 1.3;

impl Rings {
    /// Ring (with its fraction) and angle of a point; the hole is below 0.
    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.size / 2.0, y - self.size / 2.0);
        let wide = self.size / 2.0 / (self.rings.len() as f32 + HOLE);
        let turn = dx.atan2(-dy) / std::f32::consts::TAU;
        (dx.hypot(dy) / wide - HOLE, turn.rem_euclid(1.0))
    }

    fn find(&self, ring: f32, turn: f32) -> Option<&Arc> {
        let arcs = self.rings.get(Some(ring).filter(|r| *r >= 0.0)? as usize)?;
        let i = arcs.partition_point(|a| a.to <= turn);
        arcs.get(i).filter(|a| a.from <= turn)
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (ring, turn) = self.at(x, y);
        self.find(ring, turn).map(|a| a.id)
    }

    /// Radius of the hole.
    pub fn hole(&self) -> f32 {
        self.size / 2.0 / (self.rings.len() as f32 + HOLE) * HOLE
    }
}

/// Rings of what is inside `root` for a square of `size` pixels.
pub fn rings(src: &impl Source, root: usize, size: f32, levels: usize) -> Rings {
    let mut out = Rings { rings: Vec::new(), size };
    let total = src.size(root) as f64;
    if total <= 0.0 {
        return out;
    }
    // An arc narrower than a pixel and a half on the rim cannot be seen.
    let least = 1.5 / (size * std::f32::consts::PI).max(1.0);
    let mut level = vec![Arc { id: root, ring: 0, from: 0.0, to: 1.0 }];
    for ring in 0..levels {
        let mut next = Vec::new();
        for a in &level {
            let mut at = a.from as f64;
            for k in src.children(a.id) {
                let part = src.size(k) as f64 / total;
                if (part as f32) < least {
                    break;
                }
                next.push(Arc { id: k, ring, from: at as f32, to: (at + part) as f32 });
                at += part;
            }
        }
        if next.is_empty() {
            break;
        }
        out.rings.push(next.clone());
        level = next;
    }
    out
}

/// Draws rings into a BGRA square on the colour `ground`.
pub fn paint_rings(rings: &Rings, ground: u32, paint: Paint) -> Vec<u8> {
    let side = rings.size as u32;
    let mut buf = filled(side, side, ground);
    let wide = rings.size / 2.0 / (rings.rings.len() as f32 + HOLE);
    for py in 0..side {
        for px in 0..side {
            let (ring, turn) = rings.at(px as f32 + 0.5, py as f32 + 0.5);
            let Some(a) = rings.find(ring, turn) else { continue };
            // Distance to the edges of the arc: a thin gap between arcs.
            let radius = (ring + HOLE) * wide;
            let side_gap = ((turn - a.from).min(a.to - turn) * std::f32::consts::TAU * radius).min(1.5);
            let rim_gap = (ring.fract().min(1.0 - ring.fract()) * wide).min(1.5);
            let cover = if a.to - a.from > 0.999 { rim_gap } else { side_gap.min(rim_gap) } - 0.5;
            let (color, back) = paint(a.id);
            let (rgb, base) = (tone(color, back, ground), tone(ground, false, ground));
            // Deeper levels are a little lighter in weight.
            let shade = if back { 1.0 } else { 1.0 - 0.07 * a.ring as f32 };
            let cover = cover.clamp(0.0, 1.0);
            let mixed = std::array::from_fn(|i| base[i] + (rgb[i] * shade - base[i]) * cover);
            put(&mut buf, (py * side + px) as usize * 4, mixed, 1.0);
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (size, children)
    struct T(Vec<(u64, Range<usize>)>);
    impl Source for T {
        fn size(&self, id: usize) -> u64 {
            self.0[id].0
        }
        fn children(&self, id: usize) -> Range<usize> {
            self.0[id].1.clone()
        }
    }

    fn sample() -> T {
        T(vec![(1000, 1..4), (600, 4..6), (300, 0..0), (100, 0..0), (400, 0..0), (200, 0..0)])
    }

    #[test]
    fn map_fills_its_area_and_finds_blocks() {
        let map = layout(&sample(), 0, 200.0, 100.0, 0.0);
        let ids: Vec<usize> = map.blocks.iter().map(|b| b.id).collect();
        assert_eq!(ids, [4, 5, 2, 3]);
        let area: f32 = map.blocks.iter().map(|b| (b.x1 - b.x0) * (b.y1 - b.y0)).sum();
        assert!((area - 20_000.0).abs() < 10.0, "area={area}");
        assert_eq!(map.hit(1.0, 1.0), Some(4));
        assert_eq!(map.hit(500.0, 1.0), None);
        let px = paint_map(&map, 200, 100, 0x101010, &|id| (0x808080, id != 2));
        assert_eq!(px.len(), 200 * 100 * 4);
    }

    #[test]
    fn folders_get_a_strip_that_can_be_hit() {
        let map = layout(&sample(), 0, 400.0, 300.0, 18.0);
        assert!(map.frames.iter().any(|f| f.id == 1 && f.strip == 18.0));
        assert_eq!(map.hit(5.0, 5.0), Some(1));
        assert!(layout(&sample(), 0, 0.0, 300.0, 18.0).blocks.is_empty());
    }

    #[test]
    fn rings_by_angle_and_level() {
        let r = rings(&sample(), 0, 400.0, 5);
        assert_eq!(r.rings.len(), 2);
        let mid = 200.0;
        assert_eq!(r.hit(mid, mid), None);
        // Right of the middle is a quarter of a turn: the biggest folder.
        let ring = 200.0 / (2.0 + HOLE);
        assert_eq!(r.hit(mid + ring * (HOLE + 0.5), mid), Some(1));
        assert_eq!(r.hit(mid + ring * (HOLE + 1.5), mid), Some(4));
        // 95 % of a turn: the smallest one, with nothing inside.
        assert_eq!(r.hit(mid - 0.3 * ring * (HOLE + 0.5), mid - 0.95 * ring * (HOLE + 0.5)), Some(3));
        assert_eq!(r.hit(1.0, 1.0), None);
        assert_eq!(paint_rings(&r, 0, &|_| (0xFFFFFF, false)).len(), 400 * 400 * 4);
    }
}
