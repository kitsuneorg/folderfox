//! Built-in Speed Test (Settings / Command Palette): measures real on-device
//! FolderFox listing speed, parallel file copying, and ZIP extraction.

use crate::ui::CenteredDialog as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::fs;
use crate::i18n::{tr, trf};

#[derive(Clone, Debug, Default)]
struct BenchResult {
    running: bool,
    step: String,
    rows: Vec<(String, String)>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(SpeedTestModal::new);
    window.open_centered(cx, move |dialog, _, _| {
        dialog.title(tr("Тест скорости FolderFox")).w(crate::ui::s(520.)).child(view.clone())
    });
}

struct SpeedTestModal {
    state: Arc<Mutex<BenchResult>>,
    _poll: Option<Task<()>>,
}

impl SpeedTestModal {
    fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            state: Arc::new(Mutex::new(BenchResult::default())),
            _poll: None,
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if g.running {
                return;
            }
            g.running = true;
            g.step = tr("Подготовка тестовой папки (2 000 файлов)…").into();
            g.rows.clear();
        }
        let st = self.state.clone();
        std::thread::Builder::new()
            .name("folderfox-speedtest".into())
            .spawn(move || run_bench(st))
            .ok();

        self._poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            let Ok(done) = this.update(cx, |m, cx| {
                cx.notify();
                !m.state.lock().unwrap_or_else(|e| e.into_inner()).running
            }) else {
                return;
            };
            if done {
                return;
            }
        }));
    }
}

fn run_bench(st: Arc<Mutex<BenchResult>>) {
    let root = std::env::temp_dir().join(format!("folderfox-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src = root.join("src");
    let dst = root.join("dst");
    let _ = std::fs::create_dir_all(&src);

    const N: usize = 2000;
    let payload = vec![b'F'; 2048];
    for i in 0..N {
        let _ = std::fs::write(src.join(format!("item_{i:04}.dat")), &payload);
    }

    // 1. Directory listing benchmark
    st.lock().unwrap_or_else(|e| e.into_inner()).step = tr("Замер чтения папки (2 000 файлов)…").into();
    let t0 = Instant::now();
    let listed = fs::list_dir(&src).map(|v| v.len()).unwrap_or(0);
    let list_ms = t0.elapsed().as_secs_f64() * 1000.0;
    st.lock().unwrap_or_else(|e| e.into_inner()).rows.push((
        trf("Чтение папки (файлов: {})", &[&listed]),
        trf("{} мс", &[&format!("{list_ms:.2}")]),
    ));

    // 2. Copy engine benchmark
    st.lock().unwrap_or_else(|e| e.into_inner()).step = tr("Замер копирования (2 000 файлов)…").into();
    let t1 = Instant::now();
    #[cfg(windows)]
    {
        use std::sync::Arc as StdArc;
        let jobs: Vec<folderfox_win::fastcopy::CopyJob> = (0..N)
            .map(|i| folderfox_win::fastcopy::CopyJob {
                src: src.join(format!("item_{i:04}.dat")),
                dst: dst.join(format!("b{}/item_{i:04}.dat", i % 16)),
                size: payload.len() as u64,
                is_move: false,
                replace: true,
            })
            .collect();
        let ctrl = StdArc::new(folderfox_win::fastcopy::CopyControl::default());
        let _ = folderfox_win::fastcopy::execute_batch(jobs, folderfox_win::fastcopy::VerifyMode::Off, None, ctrl);
    }
    #[cfg(target_os = "linux")]
    {
        let jobs: Vec<(std::path::PathBuf, std::path::PathBuf)> = (0..N)
            .map(|i| {
                (
                    src.join(format!("item_{i:04}.dat")),
                    dst.join(format!("b{}/item_{i:04}.dat", i % 16)),
                )
            })
            .collect();
        let _ = crate::linux_ext::fast_copy_batch(jobs);
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        let _ = std::fs::create_dir_all(&dst);
        for i in 0..N {
            let _ = std::fs::copy(src.join(format!("item_{i:04}.dat")), dst.join(format!("item_{i:04}.dat")));
        }
    }
    let copy_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let rate = (N as f64 / (copy_ms / 1000.0).max(0.001)) as u64;
    st.lock().unwrap_or_else(|e| e.into_inner()).rows.push((
        trf("Копирование (файлов: {})", &[&N]),
        trf("{} мс ({} ф/с)", &[&format!("{copy_ms:.1}"), &rate]),
    ));

    // 3. Permanent delete benchmark
    st.lock().unwrap_or_else(|e| e.into_inner()).step = tr("Замер параллельного удаления…").into();
    let t2 = Instant::now();
    #[cfg(windows)]
    {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let _ = folderfox_win::fastdelete::delete_many(std::slice::from_ref(&root), &cancel);
    }
    #[cfg(target_os = "linux")]
    {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let _ = crate::linux_ext::fast_delete_many(std::slice::from_ref(&root), &cancel);
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        let _ = std::fs::remove_dir_all(&root);
    }
    let del_ms = t2.elapsed().as_secs_f64() * 1000.0;
    st.lock().unwrap_or_else(|e| e.into_inner()).rows.push((
        trf("Удаление (файлов: {})", &[&(N * 2)]),
        trf("{} мс", &[&format!("{del_ms:.1}")]),
    ));

    let mut g = st.lock().unwrap_or_else(|e| e.into_inner());
    g.step = tr("Готово").into();
    g.running = false;
}

impl Render for SpeedTestModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let snap = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();

        let mut rows_box = v_flex()
            .gap_2()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_3();

        if snap.rows.is_empty() && !snap.running {
            rows_box = rows_box.child(div().text_sm().text_color(muted).child(tr(
                "Нажмите «Запустить», чтобы измерить скорость чтения папок, параллельного копирования и удаления на вашем диске.",
            )));
        } else {
            for (k, v) in snap.rows {
                rows_box = rows_box.child(
                    h_flex()
                        .justify_between()
                        .child(div().text_sm().child(k))
                        .child(div().text_sm().text_color(theme.accent).child(v)),
                );
            }
            if !snap.step.is_empty() {
                rows_box = rows_box.child(div().text_xs().text_color(muted).child(snap.step));
            }
        }

        v_flex()
            .gap_3()
            .child(rows_box)
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("bench-run")
                            .small()
                            .primary()
                            .label(if snap.running { tr("Выполняется…") } else { tr("Запустить") })
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    )
                    .child(
                        Button::new("bench-close")
                            .small()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}
