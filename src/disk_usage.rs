//! WinDirStat-style Disk Usage Analyzer with Squarified Cushion Treemap.
//!
//! Layout:
//! - Top-left: directory tree / largest children with fill bars & drill-down.
//! - Top-right: color-coded file extension legend (click to highlight on map).
//! - Bottom: van Wijk Cushion Treemap rasterized into a GPUI `RenderImage`
//!   with click-to-inspect, drill-down, open in FolderFox, and send to Trash.

use crate::ui::CenteredDialog as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use folderfox_core::treemap::{self, CushionStyle, PlacedLeaf, TreeNode};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, ops};

#[derive(Clone)]
struct FsNode {
    path: PathBuf,
    name: String,
    #[allow(dead_code)]
    ext: String,
    is_dir: bool,
    size: u64,
    file_count: u64,
    parent: Option<usize>,
    children: Vec<usize>,
    color_rgb: u32,
}

#[derive(Clone)]
struct ExtStat {
    ext: String,
    color_rgb: u32,
    bytes: u64,
    #[allow(dead_code)]
    count: u64,
}

#[derive(Default)]
struct ScanState {
    nodes: Vec<FsNode>,
    exts: Vec<ExtStat>,
    done: bool,
    scanned_files: u64,
    scanned_bytes: u64,
}

struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub struct DiskUsageModal {
    root_path: PathBuf,
    state: Arc<Mutex<ScanState>>,
    cancel: Arc<AtomicBool>,
    _stop: StopOnDrop,
    current_node: usize,
    selected_node: Option<usize>,
    highlight_color: Option<u32>,
    leaves: Vec<PlacedLeaf>,
    map_image: Option<Arc<RenderImage>>,
    map_size: (u32, u32),
    map_origin: Rc<std::cell::Cell<Point<Pixels>>>,
    on_reveal: RevealCallback,
    _poll: Task<()>,
}

type RevealCallback = Rc<dyn Fn(PathBuf, &mut Window, &mut App)>;

/// Opens the WinDirStat-style Disk Usage modal for `root`.
pub fn open(
    root: PathBuf,
    on_reveal: RevealCallback,
    window: &mut Window,
    cx: &mut App,
) {
    let title: SharedString = trf("Анализ диска (WinDirStat): {}", &[&root.display()]).into();
    let view = cx.new(|cx| DiskUsageModal::new(root, on_reveal, cx));
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(crate::ui::s(960.)).child(view.clone())
    });
}

impl DiskUsageModal {
    fn new(
        root_path: PathBuf,
        on_reveal: RevealCallback,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = Arc::new(Mutex::new(ScanState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let files_counter = Arc::new(AtomicU64::new(0));
        let bytes_counter = Arc::new(AtomicU64::new(0));

        {
            let root = root_path.clone();
            let st = state.clone();
            let cancel = cancel.clone();
            let fc = files_counter.clone();
            let bc = bytes_counter.clone();
            std::thread::Builder::new()
                .name("folderfox-diskusage".into())
                .spawn(move || {
                    let (nodes, exts) = scan_tree(&root, &cancel, &fc, &bc);
                    let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
                    g.nodes = nodes;
                    g.exts = exts;
                    g.scanned_files = fc.load(Ordering::Relaxed);
                    g.scanned_bytes = bc.load(Ordering::Relaxed);
                    g.done = true;
                })
                .ok();
        }

        let fc_poll = files_counter;
        let bc_poll = bytes_counter;
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(180)).await;
            let Ok(done) = this.update(cx, |view, cx| {
                let is_done = {
                    let mut g = view.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !g.done {
                        g.scanned_files = fc_poll.load(Ordering::Relaxed);
                        g.scanned_bytes = bc_poll.load(Ordering::Relaxed);
                    }
                    g.done
                };
                if is_done && view.map_image.is_none() {
                    view.rebuild_map();
                }
                cx.notify();
                is_done
            }) else {
                return;
            };
            if done {
                return;
            }
        });

        Self {
            root_path,
            state,
            cancel: cancel.clone(),
            _stop: StopOnDrop(cancel),
            current_node: 0,
            selected_node: None,
            highlight_color: None,
            leaves: Vec::new(),
            map_image: None,
            map_size: (900, 260),
            map_origin: Rc::new(std::cell::Cell::new(point(px(0.), px(0.)))),
            on_reveal,
            _poll: poll,
        }
    }

    fn rebuild_map(&mut self) {
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.nodes.is_empty() || self.current_node >= g.nodes.len() {
            self.leaves.clear();
            self.map_image = None;
            return;
        }
        let tree_nodes: Vec<TreeNode> = g
            .nodes
            .iter()
            .map(|n| TreeNode {
                size: n.size,
                is_dir: n.is_dir,
                color_rgb: n.color_rgb,
                children: n.children.clone(),
            })
            .collect();
        let (w, h) = self.map_size;
        let style = CushionStyle::default();
        self.leaves = treemap::layout(&tree_nodes, self.current_node, w as f32, h as f32, style);
        let bgra = treemap::render_bgra(
            &self.leaves,
            w,
            h,
            style,
            self.selected_node,
            self.highlight_color,
        );
        if let Some(img) = image::RgbaImage::from_raw(w, h, bgra) {
            let frame = image::Frame::new(img);
            self.map_image = Some(Arc::new(RenderImage::new(vec![frame])));
        }
    }

    fn drill_into(&mut self, node_id: usize, cx: &mut Context<Self>) {
        let valid = {
            let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.nodes.get(node_id).is_some_and(|n| n.is_dir)
        };
        if valid {
            self.current_node = node_id;
            self.selected_node = None;
            self.rebuild_map();
            cx.notify();
        }
    }
}

impl Render for DiskUsageModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The cushion map is drawn in logical pixels: follow the UI scale.
        let want = (crate::ui::sf(900.).round() as u32, crate::ui::sf(260.).round() as u32);
        if self.map_size != want {
            self.map_size = want;
            self.rebuild_map();
        }
        let theme = cx.theme();
        let (muted, border, panel, accent) = (
            theme.muted_foreground,
            theme.border,
            theme.sidebar,
            theme.accent,
        );
        let g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let done = g.done;
        let scanned_files = g.scanned_files;
        let scanned_bytes = g.scanned_bytes;

        if !done {
            drop(g);
            return v_flex()
                .gap_3()
                .p_2()
                .child(div().text_sm().child(trf(
                    "Сканирование {}… файлов: {}, объём: {}",
                    &[&self.root_path.display(), &scanned_files, &fs::format_size(scanned_bytes)],
                )))
                .child(
                    h_flex().justify_end().child(
                        Button::new("du-cancel")
                            .small()
                            .label(tr("Отмена"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel.store(true, Ordering::Relaxed);
                                window.close_dialog(cx);
                            })),
                    ),
                )
                .into_any_element();
        }

        let cur = g.nodes.get(self.current_node);
        let cur_path = cur.map(|n| n.path.clone()).unwrap_or_else(|| self.root_path.clone());
        let cur_size = cur.map_or(0, |n| n.size);
        let cur_parent = cur.and_then(|n| n.parent);

        let mut children: Vec<(usize, String, u64, u64, bool, u32)> = cur
            .map(|c| {
                c.children
                    .iter()
                    .filter_map(|&cid| {
                        let n = g.nodes.get(cid)?;
                        Some((cid, n.name.clone(), n.size, n.file_count, n.is_dir, n.color_rgb))
                    })
                    .collect()
            })
            .unwrap_or_default();
        children.sort_by_key(|a| std::cmp::Reverse(a.2));

        let exts: Vec<ExtStat> = g.exts.iter().take(16).cloned().collect();
        let sel_info = self
            .selected_node
            .and_then(|id| g.nodes.get(id))
            .map(|n| (n.path.clone(), n.size, n.is_dir));
        drop(g);

        let mut tree_list = v_flex()
            .id("du-tree")
            .flex_1()
            .h(crate::ui::s(230.))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_1()
            .gap_1();

        for (cid, name, sz, fcount, is_dir, color) in children.into_iter().take(120) {
            let pct = if cur_size > 0 {
                (sz as f32 / cur_size as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let is_sel = self.selected_node == Some(cid);
            tree_list = tree_list.child(
                h_flex()
                    .id(("du-row", cid))
                    .gap_2()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(is_sel, |d| d.bg(panel))
                    .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                        if is_dir && ev.click_count() >= 2 {
                            this.drill_into(cid, cx);
                        } else {
                            this.selected_node = Some(cid);
                            this.rebuild_map();
                            cx.notify();
                        }
                    }))
                    .child(div().w(crate::ui::s(10.)).h(crate::ui::s(10.)).rounded_xs().bg(gpui_kit::rgb(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(if is_dir { format!("{name}/") } else { name }),
                    )
                    .child(
                        div()
                            .w(crate::ui::s(76.))
                            .h(crate::ui::s(8.))
                            .bg(panel)
                            .rounded_xs()
                            .overflow_hidden()
                            .child(div().h_full().w(crate::ui::s(76. * pct)).bg(accent)),
                    )
                    .child(
                        div()
                            .w(crate::ui::s(72.))
                            .text_xs()
                            .text_color(muted)
                            .text_right()
                            .child(fs::format_size(sz)),
                    )
                    .child(
                        div()
                            .w(crate::ui::s(44.))
                            .text_xs()
                            .text_color(muted)
                            .text_right()
                            .child(format!("{:.0}%", pct * 100.0)),
                    )
                    .when(is_dir, |d| {
                        d.child(
                            div()
                                .w(crate::ui::s(48.))
                                .text_xs()
                                .text_color(muted)
                                .text_right()
                                .child(format!("{fcount} ф.")),
                        )
                    }),
            );
        }

        let mut ext_list = v_flex()
            .id("du-exts")
            .w(crate::ui::s(230.))
            .h(crate::ui::s(230.))
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_1()
            .gap_1();

        for (i, ex) in exts.into_iter().enumerate() {
            let active = self.highlight_color == Some(ex.color_rgb);
            let col = ex.color_rgb;
            let label = if ex.ext.is_empty() {
                tr("(без расш.)").to_string()
            } else {
                format!(".{}", ex.ext)
            };
            ext_list = ext_list.child(
                h_flex()
                    .id(("du-ext", i))
                    .gap_2()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .when(active, |d| d.bg(panel))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.highlight_color = if this.highlight_color == Some(col) {
                            None
                        } else {
                            Some(col)
                        };
                        this.rebuild_map();
                        cx.notify();
                    }))
                    .child(div().w(crate::ui::s(10.)).h(crate::ui::s(10.)).rounded_xs().bg(gpui_kit::rgb(col)))
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(label))
                    .child(div().text_xs().text_color(muted).child(fs::format_size(ex.bytes))),
            );
        }

        let (mw, mh) = self.map_size;
        let origin_tracker = self.map_origin.clone();
        let map_box = div()
            .id("du-cushion-map")
            .relative()
            .w(px(mw as f32))
            .h(px(mh as f32))
            .border_1()
            .border_color(border)
            .rounded_md()
            .overflow_hidden()
            .cursor_pointer()
            .when_some(self.map_image.clone(), |d, image| {
                d.child(img(image).w(px(mw as f32)).h(px(mh as f32)))
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        origin_tracker.set(bounds.origin);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _window, cx| {
                    let origin = this.map_origin.get();
                    let x = f32::from(ev.position.x - origin.x);
                    let y = f32::from(ev.position.y - origin.y);
                    if let Some(leaf) = treemap::hit_test(&this.leaves, x, y) {
                        this.selected_node = Some(leaf.node_id);
                        this.rebuild_map();
                        cx.notify();
                    }
                }),
            );

        let reveal_cb = self.on_reveal.clone();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .when_some(cur_parent, |d, parent_id| {
                        d.child(
                            Button::new("du-up")
                                .small()
                                .label(tr("↑ Вверх"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.drill_into(parent_id, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(format!(
                                "{} · {} ({} файлов)",
                                cur_path.display(),
                                fs::format_size(cur_size),
                                scanned_files
                            )),
                    )
                    .when(self.highlight_color.is_some(), |d| {
                        d.child(
                            Button::new("du-clear-hl")
                                .small()
                                .label(tr("Сбросить фильтр"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.highlight_color = None;
                                    this.rebuild_map();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(h_flex().gap_2().child(tree_list).child(ext_list))
            .child(map_box)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(
                        match &sel_info {
                            Some((p, sz, _)) => format!("{} — {}", p.display(), fs::format_size(*sz)),
                            None => tr("Двойной клик по папке углубляется в карту; клик по расширению справа подсвечивает тип.").to_string(),
                        },
                    ))
                    .when_some(sel_info.clone(), |d, (p, _, is_dir)| {
                        let open_target = if is_dir { p.clone() } else { p.parent().unwrap_or(&p).to_path_buf() };
                        let rev = reveal_cb.clone();
                        let del_p = p.clone();
                        d.child(
                            Button::new("du-open")
                                .small()
                                .label(tr("Открыть"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    rev(open_target.clone(), window, cx);
                                }),
                        )
                        .child(
                            Button::new("du-trash")
                                .small()
                                .label(tr("В корзину"))
                                .on_click(move |_, window, cx| {
                                    drop(ops::run(ops::FileOp::Recycle, vec![del_p.clone()], None));
                                    window.push_notification(tr("Отправлено в корзину"), cx);
                                }),
                        )
                    })
                    .child(
                        Button::new("du-close")
                            .small()
                            .primary()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .into_any_element()
    }
}

fn scan_tree(
    root: &Path,
    cancel: &AtomicBool,
    files_counter: &AtomicU64,
    bytes_counter: &AtomicU64,
) -> (Vec<FsNode>, Vec<ExtStat>) {
    let mut nodes = vec![FsNode {
        path: root.to_path_buf(),
        name: fs::display_name(root),
        ext: String::new(),
        is_dir: true,
        size: 0,
        file_count: 0,
        parent: None,
        children: Vec::new(),
        color_rgb: 0x64748B,
    }];
    let mut ext_map: HashMap<String, (u64, u64)> = HashMap::new();
    let mut stack = vec![0usize];
    const MAX_NODES: usize = 350_000;

    while let Some(dir_id) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || nodes.len() >= MAX_NODES {
            break;
        }
        let dir_path = nodes[dir_id].path.clone();
        let Ok(entries) = fs::list_dir(&dir_path) else {
            continue;
        };
        let mut child_ids = Vec::with_capacity(entries.len());
        for e in entries {
            if e.link || nodes.len() >= MAX_NODES {
                continue;
            }
            let full = dir_path.join(&e.name);
            let color_rgb = if e.is_dir {
                0x64748B
            } else {
                treemap::extension_color(&e.ext)
            };
            let id = nodes.len();
            nodes.push(FsNode {
                path: full,
                name: e.name,
                ext: e.ext.clone(),
                is_dir: e.is_dir,
                size: if e.is_dir { 0 } else { e.size },
                file_count: if e.is_dir { 0 } else { 1 },
                parent: Some(dir_id),
                children: Vec::new(),
                color_rgb,
            });
            child_ids.push(id);
            if e.is_dir {
                stack.push(id);
            } else {
                files_counter.fetch_add(1, Ordering::Relaxed);
                bytes_counter.fetch_add(e.size, Ordering::Relaxed);
                let stat = ext_map.entry(e.ext).or_insert((0, 0));
                stat.0 = stat.0.saturating_add(e.size);
                stat.1 = stat.1.saturating_add(1);
            }
        }
        nodes[dir_id].children = child_ids;
    }

    // Bottom-up size & file_count accumulation.
    for id in (1..nodes.len()).rev() {
        let (sz, fc, parent) = (nodes[id].size, nodes[id].file_count, nodes[id].parent);
        if let Some(p) = parent {
            nodes[p].size = nodes[p].size.saturating_add(sz);
            nodes[p].file_count = nodes[p].file_count.saturating_add(fc);
        }
    }

    let mut exts: Vec<ExtStat> = ext_map
        .into_iter()
        .map(|(ext, (bytes, count))| ExtStat {
            color_rgb: treemap::extension_color(&ext),
            ext,
            bytes,
            count,
        })
        .collect();
    exts.sort_by_key(|a| std::cmp::Reverse(a.bytes));
    (nodes, exts)
}
