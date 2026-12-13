//! The window in which git and ssh ask for a name, a password, the passphrase
//! of a key, or whether to trust a new server.
//!
//! Both run the program named in `GIT_ASKPASS` / `SSH_ASKPASS` with the
//! question as its argument and read the answer from its output. FolderFox
//! names itself there, for commands the user started. The answer goes to that
//! output only: it is not stored or logged. Remembering it is the job of git's
//! own credential helper and of the ssh agent.

use crate::i18n::{tr, trf};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::cell::Cell;
use std::process::Command;
use std::rc::Rc;

/// Set for the programs git starts, so FolderFox knows why it was run.
const ENV: &str = "FOLDERFOX_ASKPASS";

/// This program, as it was started: an update renames the running file.
static ME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Lets `cmd` (git) ask the user. A program the user chose for this stays.
pub fn offer(cmd: &mut Command) {
    let Some(me) = ME.get() else { return };
    cmd.env(ENV, "1");
    for name in ["GIT_ASKPASS", "SSH_ASKPASS"] {
        if std::env::var_os(name).is_none_or(|v| v.is_empty()) {
            cmd.env(name, me);
        }
    }
    // Without this ssh wants a terminal, and nobody sees the one it would get.
    cmd.env("SSH_ASKPASS_REQUIRE", "force");
    // The question comes from another process, which may otherwise open its
    // window behind this one.
    #[cfg(windows)]
    // SAFETY: plain call without pointers.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
    }
}

/// Called first in `main`: the question, when git or ssh started this process to ask it.
pub fn question() -> Option<String> {
    if let Ok(me) = std::env::current_exe() {
        let _ = ME.set(me);
    }
    std::env::var_os(ENV)?;
    let mut args = std::env::args_os().skip(1);
    let question = args.next()?.into_string().ok()?;
    // A hook may open a folder in FolderFox: that is no question.
    (args.next().is_none() && !question.starts_with("--") && !std::path::Path::new(&question).exists()).then_some(question)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    Secret,
    /// Yes or no.
    Trust,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    kind: Kind,
    title: String,
    /// What is worth knowing before answering.
    note: String,
}

/// The part of `s` between two marks.
fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &s[s.find(start)? + start.len()..];
    Some(&rest[..rest.find(end)?])
}

/// The server of a URL, without the name and the port in it.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let server = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    server.rsplit('@').next().unwrap_or_default().split(':').next().unwrap_or_default()
}

/// Only questions git and ssh ask themselves are put into words of our own.
/// The rest may come from the server and is shown as such.
fn understand(question: &str) -> Asked {
    let q = question.trim();
    let quoted = between(q, "'", "'").unwrap_or_default();
    if q.starts_with("The authenticity of host ") && q.contains("(yes/no") {
        return Asked { kind: Kind::Trust, title: tr("Новый сервер. Подключиться?").into(), note: q.to_string() };
    }
    if q.starts_with("Username for ") && !quoted.is_empty() {
        return Asked { kind: Kind::Text, title: trf("Имя пользователя для {}", &[&quoted]), note: String::new() };
    }
    if q.starts_with("Password for ") && !quoted.is_empty() {
        let host = host(quoted);
        let token = ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"].contains(&host);
        let note = if token { trf("{} принимает здесь токен доступа, а не пароль от сайта.", &[&host]) } else { String::new() };
        return Asked { kind: Kind::Secret, title: trf("Пароль или токен для {}", &[&quoted]), note };
    }
    if let Some(rest) = q.strip_prefix("Enter passphrase for ") {
        let key = if quoted.is_empty() { rest.trim_start_matches("key ").trim_end_matches(':') } else { quoted };
        if std::path::Path::new(key).is_file() {
            return Asked { kind: Kind::Secret, title: tr("Пароль ключа SSH").into(), note: key.to_string() };
        }
    }
    let from = tr("Этот вопрос мог прислать сервер. Не вводите здесь пароль ключа SSH и пароли от других сайтов.");
    Asked { kind: Kind::Secret, title: tr("Git спрашивает").into(), note: format!("{q}\n\n{from}") }
}

struct Ask {
    asked: Asked,
    input: Entity<InputState>,
    focus: FocusHandle,
    /// Set once an answer was printed: closing the window means "no answer".
    done: Rc<Cell<bool>>,
    _sub: Subscription,
}

impl Ask {
    fn new(asked: Asked, done: Rc<Cell<bool>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let secret = asked.kind == Kind::Secret;
        let input = cx.new(|cx| InputState::new(window, cx).masked(secret));
        let focus = cx.focus_handle();
        if asked.kind == Kind::Trust {
            focus.focus(window, cx);
        } else {
            input.update(cx, |i, cx| i.focus(window, cx));
        }
        let _sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.accept(cx);
            }
        });
        Self { asked, input, focus, done, _sub }
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        let answer = if self.asked.kind == Kind::Trust { "yes".to_string() } else { self.input.read(cx).value().to_string() };
        use std::io::Write as _;
        let mut out = std::io::stdout();
        let sent = writeln!(out, "{answer}").and_then(|_| out.flush()).is_ok();
        self.done.set(sent);
        cx.quit();
    }
}

impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, muted) = (theme.background, theme.foreground, theme.muted_foreground);
        let Asked { kind, title, note } = self.asked.clone();
        let ok = if kind == Kind::Trust { tr("Подключиться") } else { tr("Продолжить") };
        v_flex()
            .track_focus(&self.focus)
            // No answer: git says that it could not log in.
            .capture_key_down(|ev, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.quit();
                }
            })
            .size_full()
            .bg(bg)
            .text_color(fg)
            .child(TitleBar::new().child(div().text_sm().child("Git")))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .when(!note.is_empty(), |d| {
                        d.child(div().id("ask-note").max_h(crate::ui::s(150.)).overflow_y_scroll().text_sm().text_color(muted).child(note))
                    })
                    .when(kind == Kind::Trust, |d| {
                        d.child(div().text_sm().child(tr("Сверьте отпечаток с тем, что указан на сайте сервера.")))
                    })
                    .when(kind == Kind::Text, |d| d.child(Input::new(&self.input)))
                    .when(kind == Kind::Secret, |d| d.child(Input::new(&self.input).mask_toggle()))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(Button::new("ask-cancel").label(tr("Отмена")).on_click(|_, _, cx| cx.quit()))
                            .child(Button::new("ask-ok").primary().label(ok).on_click(cx.listener(|this, _, _, cx| this.accept(cx)))),
                    ),
            )
    }
}

/// Asks and prints the answer; the exit code tells git whether there is one.
pub fn run(question: String) -> i32 {
    let done = Rc::new(Cell::new(false));
    let answered = done.clone();
    crate::run_app(move |cx| {
        let asked = understand(&question);
        let height = if asked.kind == Kind::Trust { 360. } else { 240. };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(480.), px(height)), cx))),
            app_id: Some("folderfox-askpass".into()),
            titlebar: Some(TitlebarOptions { title: Some("FolderFox — Git".into()), ..TitleBar::title_bar_options() }),
            window_decorations: Some(WindowDecorations::Client),
            ..TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| Ask::new(asked, done, window, cx)));
        cx.spawn(async move |cx| {
            if let Err(e) = opened.await {
                eprintln!("folderfox: cannot ask for the password: {e}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    i32::from(!answered.get())
}

#[cfg(test)]
mod tests {
    use super::{Kind, understand};
    use crate::i18n::tr;
    use core::prelude::v1::test;

    #[test]
    fn knows_the_questions_of_git_and_ssh() {
        let kind = |q: &str| understand(q).kind;
        assert_eq!(kind("Username for 'https://github.com': "), Kind::Text);
        let password = understand("Password for 'https://ann@github.com': ");
        assert!(password.kind == Kind::Secret && password.title.contains("https://ann@github.com") && password.note.contains("github.com"));
        assert!(understand("Password for 'https://git.example.org': ").note.is_empty());
        assert!(understand("Password for 'https://evil.example/github.com': ").note.is_empty());
        assert!(understand("Password for 'https://evil.example/x@github.com': ").note.is_empty());
        // A key that is here, and one a server made up.
        let key = std::env::current_exe().unwrap();
        let asked = understand(&format!("Enter passphrase for key '{}': ", key.display()));
        assert_eq!((asked.kind, asked.note), (Kind::Secret, key.display().to_string()));
        assert_eq!(understand("Enter passphrase for key '/no/such/key': ").title, tr("Git спрашивает"));
        assert_eq!(kind("Give me your token (yes/no)? "), Kind::Secret);
        let host = understand("The authenticity of host 'h (1.2.3.4)' can't be established.\nED25519 key fingerprint is SHA256:abc.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ");
        assert!(host.kind == Kind::Trust && host.note.contains("SHA256:abc"));
        // Anything unknown is shown as it is, and typed unseen.
        assert!(understand("Token code: ").note.starts_with("Token code:"));
        assert_eq!(kind("Token code: "), Kind::Secret);
    }
}
