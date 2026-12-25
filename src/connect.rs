//! Dialogs for GVfs connections (Linux): the login a server asks for, and
//! "Подключиться к серверу…": a form with protocol, server, port, folder, user,
//! domain and password, a URI preview and recent servers.

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::gvfs::{self, Login};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;
use crate::sshconfig::{self, SshHost};
use serde::{Deserialize, Serialize};

/// Asks for the login of `uri`, then connects `pane` to it.
pub fn ask_login(uri: PathBuf, pane: Entity<FilePane>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| LoginView::new(uri, pane, window, cx));
    let focus = view.read(cx).user.clone();
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            focus.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog.title(tr("Вход на сервер")).w(crate::ui::s(440.)).child(view.clone())
    });
}

/// Shows the connect-to-server form and opens the result in `pane`.
pub fn ask_server(pane: Entity<FilePane>, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ServerView::new(pane, window, cx));
    let focus = view.read(cx).host.clone();
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            focus.update(cx, |i, cx| i.focus(window, cx));
        }
        dialog.title(tr("Подключиться к серверу")).w(crate::ui::s(560.)).child(view.clone())
    });
}

pub struct LoginView {
    uri: PathBuf,
    pane: Entity<FilePane>,
    user: Entity<InputState>,
    domain: Entity<InputState>,
    password: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl LoginView {
    fn new(uri: PathBuf, pane: Entity<FilePane>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let smb = gvfs::wants_domain(&uri);
        let uri_str = uri.to_string_lossy();
        let auth_user = uri_str
            .split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .and_then(|a| a.rsplit_once('@').map(|(u, _)| u));
        let (prefill_domain, prefill_user) = match auth_user {
            Some(u) if smb && let Some((domain, name)) = u.split_once(';') => (domain.to_string(), name.to_string()),
            Some(u) if !u.is_empty() => ("WORKGROUP".to_string(), u.to_string()),
            _ => ("WORKGROUP".to_string(), std::env::var("USER").unwrap_or_default()),
        };
        let user = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(tr("Пользователь"));
            s.set_value(prefill_user, window, cx);
            s
        });
        let domain = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(tr("Домен"));
            s.set_value(prefill_domain, window, cx);
            s
        });
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль")).masked(true));
        let subs = [&user, &domain, &password]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.submit(window, cx);
                    }
                })
            })
            .collect();
        Self { uri, pane, user, domain, password, _subs: subs }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clean = |s: &str| s.replace(['\r', '\n', '\0'], "");
        let login = Login {
            user: clean(&self.user.read(cx).value()),
            domain: clean(&self.domain.read(cx).value()),
            password: clean(&self.password.read(cx).value()),
        };
        let uri = self.uri.clone();
        window.close_dialog(cx);
        self.pane.update(cx, |pane, cx| pane.connect(uri, Some(login), window, cx));
    }
}

impl Render for LoginView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let smb = gvfs::wants_domain(&self.uri);
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(trf("{} просит логин и пароль", &[&self.uri.display()])))
            .child(Input::new(&self.user))
            .when(smb, |d| d.child(Input::new(&self.domain)))
            .child(Input::new(&self.password))
            .child(
                Button::new("login-connect")
                    .primary()
                    .label(tr("Подключить"))
                    .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
            )
    }
}

const RECENT_MAX: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Smb,
    Sftp,
    Ftp,
    Ftps,
    Dav,
    Davs,
    Nfs,
    Afp,
}

impl Proto {
    const ALL: [Proto; 8] =
        [Proto::Smb, Proto::Sftp, Proto::Ftp, Proto::Ftps, Proto::Dav, Proto::Davs, Proto::Nfs, Proto::Afp];

    fn scheme(self) -> &'static str {
        match self {
            Proto::Smb => "smb",
            Proto::Sftp => "sftp",
            Proto::Ftp => "ftp",
            Proto::Ftps => "ftps",
            Proto::Dav => "dav",
            Proto::Davs => "davs",
            Proto::Nfs => "nfs",
            Proto::Afp => "afp",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Proto::Smb => "SMB",
            Proto::Sftp => "SFTP",
            Proto::Ftp => "FTP",
            Proto::Ftps => "FTPS",
            Proto::Dav => "WebDAV",
            Proto::Davs => "WebDAV (HTTPS)",
            Proto::Nfs => "NFS",
            Proto::Afp => "AFP",
        }
    }

    fn from_scheme(s: &str) -> Option<Proto> {
        Proto::ALL.into_iter().find(|p| p.scheme() == s)
    }
}

/// What the form holds, without the password: also the recent-servers record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSpec {
    pub scheme: String,
    pub host: String,
    pub port: String,
    pub path: String,
    pub user: String,
    pub domain: String,
}

/// The URI of a spec: percent-encoded user and path, IPv6 in brackets,
/// `domain;user@` for SMB. None while the server or port is not valid.
pub fn build_uri(spec: &ServerSpec) -> Option<String> {
    let proto = Proto::from_scheme(&spec.scheme)?;
    let host = spec.host.trim();
    if host.is_empty()
        || host.starts_with('-')
        || host.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '/' | '@' | '\\'))
    {
        return None;
    }
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
    let port = spec.port.trim();
    if !port.is_empty() && !port.parse::<u16>().is_ok_and(|p| p > 0) {
        return None;
    }
    let user = spec.user.trim();
    let domain = spec.domain.trim();
    let mut out = format!("{}://", proto.scheme());
    if !user.is_empty() {
        if proto == Proto::Smb && !domain.is_empty() {
            out.push_str(&sshconfig::encode_userinfo(domain));
            out.push(';');
        }
        out.push_str(&sshconfig::encode_userinfo(user));
        out.push('@');
    }
    out.push_str(&host);
    if !port.is_empty() {
        out.push(':');
        out.push_str(port);
    }
    out.push('/');
    out.push_str(&sshconfig::encode_path(spec.path.trim().trim_matches('/')));
    Some(out)
}

fn recent_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("servers.json"))
}

fn load_recent() -> Vec<ServerSpec> {
    let mut list: Vec<ServerSpec> = recent_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    list.retain(|s| build_uri(s).is_some());
    list.truncate(RECENT_MAX);
    list
}

/// Puts `spec` first in the recent list (no passwords are ever stored).
fn remember(spec: &ServerSpec) {
    let mut list = load_recent();
    list.retain(|s| s != spec);
    list.insert(0, spec.clone());
    list.truncate(RECENT_MAX);
    if let Some(path) = recent_file()
        && let Ok(json) = serde_json::to_vec_pretty(&list)
    {
        let _ = crate::util::write_bytes_atomic(&path, &json, true);
    }
}

pub struct ServerView {
    pane: Entity<FilePane>,
    proto: Proto,
    host: Entity<InputState>,
    port: Entity<InputState>,
    path: Entity<InputState>,
    user: Entity<InputState>,
    domain: Entity<InputState>,
    password: Entity<InputState>,
    recent: Vec<ServerSpec>,
    ssh_hosts: Vec<SshHost>,
    _subs: Vec<Subscription>,
}

impl ServerView {
    fn new(pane: Entity<FilePane>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Сервер")));
        let port = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Порт")));
        let path = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Папка или общий ресурс")));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пользователь")));
        let domain = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Домен")));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль")).masked(true));
        let subs = [&host, &port, &path, &user, &domain, &password]
            .into_iter()
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.submit(window, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                })
            })
            .collect();
        let ssh_hosts = if cfg!(windows) { Vec::new() } else { sshconfig::hosts() };
        Self {
            pane,
            proto: Proto::Smb,
            host,
            port,
            path,
            user,
            domain,
            password,
            recent: load_recent(),
            ssh_hosts,
            _subs: subs,
        }
    }

    fn spec(&self, cx: &App) -> ServerSpec {
        let get = |i: &Entity<InputState>| i.read(cx).value().to_string();
        ServerSpec {
            scheme: self.proto.scheme().into(),
            host: get(&self.host),
            port: get(&self.port),
            path: get(&self.path),
            user: get(&self.user),
            domain: if self.proto == Proto::Smb { get(&self.domain) } else { String::new() },
        }
    }

    fn fill(&mut self, spec: &ServerSpec, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = Proto::from_scheme(&spec.scheme) {
            self.proto = p;
        }
        for (input, value) in [
            (&self.host, &spec.host),
            (&self.port, &spec.port),
            (&self.path, &spec.path),
            (&self.user, &spec.user),
            (&self.domain, &spec.domain),
        ] {
            input.update(cx, |i, cx| i.set_value(value.clone(), window, cx));
        }
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let spec = self.spec(cx);
        let Some(text) = build_uri(&spec) else {
            window.push_notification(tr("Укажите сервер и корректный порт"), cx);
            return;
        };
        let uri = PathBuf::from(&text);
        if !matches!(crate::location::Location::parse(&uri), crate::location::Location::Gvfs { .. }) {
            window.push_notification(trf("Не адрес сервера: {}", &[&text]), cx);
            return;
        }
        remember(&spec);
        let password = self.password.read(cx).value().to_string();
        let login = (!password.is_empty())
            .then(|| Login { user: spec.user.trim().to_string(), domain: spec.domain.trim().to_string(), password });
        window.close_dialog(cx);
        self.pane.update(cx, |pane, cx| match login {
            Some(login) => pane.connect(uri, Some(login), window, cx),
            None => pane.navigate(uri, window, cx),
        });
    }
}

impl Render for ServerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let proto = self.proto;
        let spec = self.spec(cx);
        let preview = build_uri(&spec);
        let label = |t: &'static str| div().text_xs().text_color(muted).child(tr(t));

        let protos = h_flex().gap_1().flex_wrap().children(Proto::ALL.into_iter().enumerate().map(|(i, p)| {
            let on = p == proto;
            Button::new(("proto", i))
                .xsmall()
                .label(p.label())
                .selected(on)
                .when(!on, |b| b.ghost())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.proto = p;
                    cx.notify();
                }))
        }));

        let mut form = v_flex().gap_2();
        if !self.recent.is_empty() {
            form = form.child(label("Недавние")).child(h_flex().gap_1().flex_wrap().children(
                self.recent.iter().take(RECENT_MAX).enumerate().map(|(i, r)| {
                    let title = build_uri(r).unwrap_or_default();
                    let r = r.clone();
                    Button::new(("recent", i)).xsmall().ghost().label(title).on_click(cx.listener(
                        move |this, _, window, cx| this.fill(&r, window, cx),
                    ))
                }),
            ));
        }
        form = form.child(label("Протокол")).child(protos);
        if proto == Proto::Sftp && !self.ssh_hosts.is_empty() {
            form = form.child(label("Хост из ~/.ssh/config")).child(h_flex().gap_1().flex_wrap().children(
                self.ssh_hosts.iter().take(24).enumerate().map(|(i, h)| {
                    let h = h.clone();
                    Button::new(("sshhost", i)).xsmall().ghost().label(h.alias.clone()).on_click(cx.listener(
                        move |this, _, window, cx| {
                            // Only the alias: sshfs reads the rest of the
                            // entry itself (HostName, User, Port, keys,
                            // ProxyJump) and GVfs gets it rewritten on connect.
                            let spec = ServerSpec {
                                scheme: "sftp".into(),
                                host: h.alias.clone(),
                                port: String::new(),
                                path: String::new(),
                                user: String::new(),
                                domain: String::new(),
                            };
                            this.fill(&spec, window, cx);
                        },
                    ))
                }),
            ));
        }
        form.child(
            h_flex()
                .gap_2()
                .child(div().flex_1().child(Input::new(&self.host)))
                .child(div().w(crate::ui::s(110.)).child(Input::new(&self.port))),
        )
        .child(Input::new(&self.path))
        .child(Input::new(&self.user))
        .when(proto == Proto::Smb, |d| d.child(Input::new(&self.domain)))
        .child(Input::new(&self.password))
        .child(div().text_xs().text_color(muted).child(match preview {
            Some(uri) => uri,
            None => tr("Укажите сервер").to_string(),
        }))
        .child(
            Button::new("server-connect")
                .primary()
                .label(tr("Подключить"))
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{ServerSpec, build_uri};

    fn spec(scheme: &str, host: &str, port: &str, path: &str, user: &str, domain: &str) -> ServerSpec {
        ServerSpec {
            scheme: scheme.into(),
            host: host.into(),
            port: port.into(),
            path: path.into(),
            user: user.into(),
            domain: domain.into(),
        }
    }

    #[test]
    fn builds_uris() {
        let u = |s: ServerSpec| build_uri(&s).unwrap();
        assert_eq!(u(spec("smb", "nas", "", "media", "", "")), "smb://nas/media");
        assert_eq!(
            u(spec("smb", "nas", "", "media/Фото 1", "bob", "WORK")),
            "smb://WORK;bob@nas/media/%D0%A4%D0%BE%D1%82%D0%BE%201"
        );
        assert_eq!(u(spec("smb", "nas", "", "", "a b", "")), "smb://a%20b@nas/");
        assert_eq!(u(spec("sftp", "host", "2222", "/home/me/", "me", "ignored")), "sftp://me@host:2222/home/me");
        assert_eq!(u(spec("sftp", "fe80::1", "22", "", "", "")), "sftp://[fe80::1]:22/");
        assert_eq!(u(spec("nfs", "10.0.0.2", "", "/export/data", "", "")), "nfs://10.0.0.2/export/data");
        assert_eq!(
            u(spec("davs", "cloud.example", "", "remote.php/dav", "u@x", "")),
            "davs://u%40x@cloud.example/remote.php/dav"
        );
        assert_eq!(u(spec("dav", "h", "8080", "", "", "")), "dav://h:8080/");
        assert_eq!(u(spec("ftp", "h", "", "pub", "", "")), "ftp://h/pub");
        assert_eq!(u(spec("ftps", "h", "", "", "", "")), "ftps://h/");
        assert_eq!(u(spec("afp", "mac", "", "Share", "", "")), "afp://mac/Share");
    }

    #[test]
    fn rejects_bad_input() {
        assert!(build_uri(&spec("smb", "", "", "", "", "")).is_none());
        assert!(build_uri(&spec("smb", "a/b", "", "", "", "")).is_none());
        assert!(build_uri(&spec("sftp", "h", "99999", "", "", "")).is_none());
        assert!(build_uri(&spec("sftp", "h", "x", "", "", "")).is_none());
        assert!(build_uri(&spec("http", "h", "", "", "", "")).is_none());
    }
}
