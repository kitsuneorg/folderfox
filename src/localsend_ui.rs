//! LocalSend Protocol v2 UI & background node inside FolderFox.
//!
//! Interoperates directly with official LocalSend apps on Android, iOS,
//! Windows, macOS, and Linux on the same Wi-Fi/LAN.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use folderfox_localsend::LocalSendNode;
use folderfox_localsend::proto::Peer;
use folderfox_localsend::session::Limits;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};

static NODE: OnceLock<Mutex<Option<Arc<LocalSendNode>>>> = OnceLock::new();
static RECEIVED_LOG: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn node_cell() -> &'static Mutex<Option<Arc<LocalSendNode>>> {
    NODE.get_or_init(|| Mutex::new(None))
}

fn received_log() -> &'static Mutex<Vec<String>> {
    RECEIVED_LOG.get_or_init(|| Mutex::new(Vec::new()))
}

/// How long an incoming offer waits for the user before it is declined.
const OFFER_TIMEOUT: Duration = Duration::from_secs(60);

/// An incoming offer waiting for the user's Accept/Decline. The HTTP worker
/// thread blocks on `reply`; the UI poller shows the dialog.
struct PendingOffer {
    id: u64,
    alias: String,
    files: usize,
    bytes: u64,
    reply: mpsc::Sender<bool>,
    shown: bool,
}

static PENDING: Mutex<Option<PendingOffer>> = Mutex::new(None);
static OFFER_SEQ: AtomicU64 = AtomicU64::new(1);
static POLLER_STARTED: AtomicBool = AtomicBool::new(false);

/// Strips control characters and caps the length of a peer-supplied alias.
fn clean_alias(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(48).collect()
}

/// Called on a worker thread: waits for the user's decision (declines on
/// timeout, or when another offer is already waiting).
fn ask_user(alias: String, files: usize, bytes: u64) -> bool {
    let (tx, rx) = mpsc::channel();
    let id = OFFER_SEQ.fetch_add(1, Ordering::Relaxed);
    {
        let mut g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            return false;
        }
        *g = Some(PendingOffer { id, alias, files, bytes, reply: tx, shown: false });
    }
    let answer = rx.recv_timeout(OFFER_TIMEOUT).unwrap_or(false);
    let mut g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|p| p.id == id) {
        *g = None;
    }
    answer
}

fn take_unshown() -> Option<PendingOffer> {
    let mut g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let p = g.as_mut().filter(|p| !p.shown)?;
    p.shown = true;
    Some(PendingOffer {
        id: p.id,
        alias: p.alias.clone(),
        files: p.files,
        bytes: p.bytes,
        reply: p.reply.clone(),
        shown: true,
    })
}

/// Answers an offer once and drops it from `PENDING` right away, so a
/// dismissed dialog cannot leave the sender waiting for the timeout.
fn answer_offer(id: u64, reply: &mpsc::Sender<bool>, accept: bool) {
    let _ = reply.send(accept);
    let mut g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().is_some_and(|p| p.id == id) {
        *g = None;
    }
}

/// Shows the Accept/Decline dialog in the active (or first) window.
fn show_offer(p: PendingOffer, cx: &mut App) {
    let PendingOffer { id, alias, files, bytes, reply, .. } = p;
    let Some(handle) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
        answer_offer(id, &reply, false);
        return;
    };
    let msg = trf(
        "{} хочет отправить вам файлов: {} ({}). Принять в папку Загрузки?",
        &[&alias, &files, &crate::fs::format_size(bytes)],
    );
    let tx = reply.clone();
    let settled = Rc::new(Cell::new(false));
    let settled_handle = settled.clone();
    let shown = handle.update(cx, move |_, window, cx| {
        window.activate_window();
        window.open_centered(cx, move |dialog, _, _| {
            let (tx_ok, tx_no, tx_cancel, tx_close) = (tx.clone(), tx.clone(), tx.clone(), tx.clone());
            let (ok_settled, no_settled, cancel_settled, close_settled) =
                (settled_handle.clone(), settled_handle.clone(), settled_handle.clone(), settled_handle.clone());
            dialog
                .title(tr("Входящая передача LocalSend"))
                .w(crate::ui::s(460.))
                // The dialog comes up while the user may be typing elsewhere:
                // Enter must not answer for them.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, _| {
                    if !cancel_settled.replace(true) {
                        answer_offer(id, &tx_cancel, false);
                    }
                    true
                })
                .on_close(move |_, _, _| {
                    if !close_settled.replace(true) {
                        answer_offer(id, &tx_close, false);
                    }
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(div().text_sm().child(msg.clone()))
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(Button::new("ls-decline").small().label(tr("Отклонить")).on_click(
                                    move |_, window, cx| {
                                        if !no_settled.replace(true) {
                                            answer_offer(id, &tx_no, false);
                                        }
                                        window.close_dialog(cx);
                                    },
                                ))
                                .child(Button::new("ls-accept").small().primary().label(tr("Принять")).on_click(
                                    move |_, window, cx| {
                                        if !ok_settled.replace(true) {
                                            answer_offer(id, &tx_ok, true);
                                        }
                                        window.close_dialog(cx);
                                    },
                                )),
                        ),
                )
        });
    });
    if shown.is_err() {
        if !settled.replace(true) {
            answer_offer(id, &reply, false);
        }
    }
}

/// App-wide task that turns pending offers into dialogs, whether or not the
/// LocalSend window is open.
fn start_offer_poller(cx: &mut App) {
    if POLLER_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_millis(250)).await;
        if let Some(p) = take_unshown() {
            let _ = cx.update(|cx| show_offer(p, cx));
        }
    })
    .detach();
}

/// Ensures the LocalSend v2 listener/announcer is running. Receiving needs a
/// random PIN from the sender and a per-offer confirmation from the user.
pub fn ensure_started(cx: &mut App) -> Result<Arc<LocalSendNode>, String> {
    let mut guard = node_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = guard.as_ref() {
        return Ok(n.clone());
    }
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "FolderFox".into());
    let alias = format!("FolderFox ({host})");
    let recv_dir = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
    let offer_cb = Arc::new(move |offer: folderfox_localsend::http::IncomingOffer| {
        let alias = clean_alias(&offer.sender.alias);
        let bytes: u64 = offer.files.iter().fold(0u64, |a, f| a.saturating_add(f.size));
        if !ask_user(alias.clone(), offer.files.len(), bytes) {
            return None;
        }
        if let Ok(mut log) = received_log().lock() {
            log.push(trf("← {} ({} ф.)", &[&alias, &offer.files.len()]));
            if log.len() > 20 {
                log.remove(0);
            }
        }
        Some(recv_dir.clone())
    });
    let limits = Limits {
        free_space: Some(Arc::new(|p| crate::fs::space_of(p).map(|(free, _)| free))),
        ..Limits::default()
    };
    let pin = folderfox_localsend::tls::random_pin(6);
    let node = Arc::new(LocalSendNode::start(alias, Some(pin), offer_cb, None, limits)?);
    *guard = Some(node.clone());
    drop(guard);
    start_offer_poller(cx);
    Ok(node)
}

pub fn open(files_to_send: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| LocalSendModal::new(files_to_send, window, cx));
    window.open_resizable_centered(cx, ResizableSpec::design(560., 520., 420., 340.), move |dialog, _, _| {
        dialog
            .title(tr("LocalSend — обмен файлами в локальной сети"))
            .child(view.clone())
    });
}

struct LocalSendModal {
    files: Vec<PathBuf>,
    node: Result<Arc<LocalSendNode>, String>,
    pin_input: Entity<InputState>,
    status: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    _poll: Task<()>,
}

impl LocalSendModal {
    fn new(files: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let node = ensure_started(cx);
        let pin_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("PIN (если требуется)")));
        let status = Arc::new(Mutex::new(String::new()));
        let cancel = Arc::new(AtomicBool::new(false));
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(800)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        });
        Self { files, node, pin_input, status, cancel, _poll: poll }
    }

    fn send_to(&self, peer: Peer, cx: &mut Context<Self>) {
        let Ok(node) = self.node.as_ref().cloned() else {
            return;
        };
        if self.files.is_empty() {
            *self.status.lock().unwrap_or_else(|e| e.into_inner()) = tr("Сначала выделите файлы для отправки.").into();
            return;
        }
        let files = self.files.clone();
        let pin = self.pin_input.read(cx).value().trim().to_string();
        let status = self.status.clone();
        let cancel = self.cancel.clone();
        cancel.store(false, Ordering::Relaxed);
        *status.lock().unwrap_or_else(|e| e.into_inner()) = trf("Отправка на {}…", &[&peer.info.alias]);
        std::thread::Builder::new()
            .name("folderfox-localsend-send".into())
            .spawn(move || {
                let st_prog = status.clone();
                let pin_opt = (!pin.is_empty()).then_some(pin.as_str());
                let res = node.send(&peer, &files, pin_opt, &cancel, move |p| {
                    let pct = (p.done_bytes * 100)
                        .checked_div(p.total_bytes)
                        .map_or(100, |v| v.min(100));
                    *st_prog.lock().unwrap_or_else(|e| e.into_inner()) = format!("{} — {pct}%", p.file_name);
                });
                *status.lock().unwrap_or_else(|e| e.into_inner()) = match res {
                    Ok(()) => trf("Отправлено на {}", &[&peer.info.alias]),
                    Err(e) => e,
                };
            })
            .ok();
    }
}

impl Render for LocalSendModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let recent_in = received_log().lock().unwrap_or_else(|e| e.into_inner()).clone();

        let (header, peers) = match &self.node {
            Ok(n) => (
                trf(
                    "Это устройство: {} (порт {}, протокол LocalSend v2)",
                    &[&n.me.alias, &n.me.port],
                ),
                n.peers(),
            ),
            Err(e) => (trf("Не удалось запустить LocalSend: {}", &[&crate::i18n::say(e)]), Vec::new()),
        };
        let recv_pin = self.node.as_ref().ok().and_then(|n| n.pin.clone());

        let mut list = v_flex()
            .id("ls-peers")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_2();

        if peers.is_empty() {
            list = list.child(div().text_sm().text_color(muted).child(tr(
                "Поиск устройств LocalSend в локальной сети… Откройте LocalSend на телефоне или другом ПК.",
            )));
        } else {
            for (i, peer) in peers.into_iter().enumerate() {
                let p_send = peer.clone();
                let sub = format!(
                    "{} · {}:{}",
                    peer.info.device_model.as_deref().unwrap_or("LocalSend"),
                    peer.ip,
                    peer.info.port
                );
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            v_flex()
                                .flex_1()
                                .child(div().text_sm().child(peer.info.alias))
                                .child(div().text_xs().text_color(muted).child(sub)),
                        )
                        .child(
                            Button::new(("ls-send", i))
                                .small()
                                .primary()
                                .label(trf("Отправить ({})", &[&self.files.len()]))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.send_to(p_send.clone(), cx);
                                    cx.notify();
                                })),
                        ),
                );
            }
        }

        v_flex()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(header))
            .when_some(recv_pin, |d, pin| {
                d.child(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_sm().child(trf("PIN для приёма: {}", &[&pin])))
                        .child(div().text_xs().text_color(muted).child(tr(
                            "Отправитель должен ввести этот PIN. Каждую входящую передачу нужно подтвердить.",
                        ))),
                )
            })
            .child(Input::new(&self.pin_input).small())
            .child(list)
            .when(!recent_in.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(trf("Принято (в Загрузки): {}", &[&recent_in.join(" · ")])),
                )
            })
            .when(!status.is_empty(), |d| d.child(div().text_xs().child(status)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("ls-close")
                            .small()
                            .label(tr("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // gpui_kit's glob re-exports its own `test` attribute.
    use core::prelude::v1::test;

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    #[gpui_kit::test]
    fn enter_does_not_reject_an_incoming_transfer(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Host);
            gpui_kit::component::Root::new(view, window, cx)
        });
        let (reply, answer) = mpsc::channel();
        let offer = PendingOffer { id: u64::MAX, alias: "Phone".into(), files: 1, bytes: 1, reply, shown: true };
        // Not inside an update of the window: `show_offer` does that itself.
        cx.cx.update(|cx| show_offer(offer, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(answer.try_recv(), Err(mpsc::TryRecvError::Empty));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(answer.try_recv(), Ok(false));
    }
}
