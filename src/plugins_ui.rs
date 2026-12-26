//! What plugins look like: their page of the settings, the questions an
//! action asks before it runs, and the actions offered for a place.

use crate::ui::CenteredDialog as _;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use folderfox_plugin::{Action, Field, Kind, Permission, Place, Values};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::plugins::{self, CATALOG, Installed};
use crate::settings::{General, set_general};

/// An action of an installed plugin that is on.
#[derive(Clone)]
pub struct Offered {
    pub plugin: String,
    pub action: Action,
    pub label: SharedString,
}

impl Offered {
    /// Its id among the rows of the context menu.
    pub fn row(&self) -> String {
        format!("plugin:{}:{}", self.plugin, self.action.id)
    }
}

/// Actions for `place`; with files, only those that take every one of them.
pub fn actions(g: &General, place: Place, files: &[PathBuf]) -> Vec<Offered> {
    let takes = |a: &Action| {
        a.ext.is_empty()
            || files.iter().all(|f| {
                let ext = f.extension().map(|e| e.to_string_lossy().to_lowercase());
                ext.is_some_and(|e| a.ext.contains(&e))
            })
    };
    plugins::list()
        .iter()
        .filter(|p| p.usable_for(&g.plugins) && g.plugins.active(&p.manifest.id))
        .flat_map(|p| p.manifest.actions.iter().map(move |a| (p, a)))
        .filter(|(_, a)| a.places.contains(&place) && takes(a))
        .map(|(p, a)| Offered {
            plugin: p.manifest.id.clone(),
            action: a.clone(),
            label: a.title.get(&g.language).to_string().into(),
        })
        .collect()
}

/// Every action that has a row in the context menu, for its settings page.
pub fn menu_actions(g: &General) -> Vec<Offered> {
    let in_menu = |a: &Action| a.places.iter().any(|p| matches!(p, Place::Background | Place::Files | Place::Folders));
    plugins::list()
        .iter()
        .filter(|p| p.usable_for(&g.plugins) && g.plugins.active(&p.manifest.id))
        .flat_map(|p| p.manifest.actions.iter().map(move |a| (p, a)))
        .filter(|(_, a)| in_menu(a))
        .map(|(p, a)| Offered {
            plugin: p.manifest.id.clone(),
            action: a.clone(),
            label: format!("{}: {}", p.manifest.name.get(&g.language), a.title.get(&g.language)).into(),
        })
        .collect()
}

/// Links in a text, one per line.
fn links_in(text: &str) -> String {
    let known = ["http://", "https://", "ftp://", "magnet:?"];
    let mut out: Vec<&str> = Vec::new();
    for word in text.split_whitespace().take(5000) {
        if known.iter().any(|k| word.get(..k.len()).is_some_and(|w| w.eq_ignore_ascii_case(k))) && !out.contains(&word) {
            out.push(word);
        }
    }
    out.join("\n")
}

/// Runs an action, asking its questions first.
pub fn run(offered: Offered, dir: Option<PathBuf>, paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let Offered { plugin, action, label } = offered;
    if action.form.is_empty() {
        plugins::run(&plugin, &action.id, dir, paths, Values::new());
        return;
    }
    let mut values = plugins::filled(&action.form, None);
    // The folder shown is where things go unless another one is picked.
    if let (Some(f), Some(dir)) = (action.form.iter().find(|f| f.kind == Kind::Folder && f.default.is_empty()), &dir) {
        values.insert(f.id.clone(), dir.to_string_lossy().into_owned());
    }
    if let Some(f) = action.form.iter().find(|f| f.links)
        && let Some(text) = cx.read_from_clipboard().and_then(|c| c.text())
    {
        values.insert(f.id.clone(), links_in(&text));
    }
    let form = cx.new(|cx| Fields::new(action.form.clone(), values, None, window, cx));
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false)
            && let Some(focus) = form.read(cx).first_focus(cx)
        {
            focus.focus(window, cx);
        }
        let (form_ok, plugin, id) = (form.clone(), plugin.clone(), action.id.clone());
        let (dir, paths) = (dir.clone(), paths.clone());
        dialog.title(label.clone()).w(crate::ui::s(560.)).child(form.clone()).footer(
            h_flex()
                .w_full()
                .justify_end()
                .gap_2()
                .child(Button::new("plugin-no").label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)))
                .child(Button::new("plugin-go").primary().label(tr("Начать")).on_click(move |_, window, cx| {
                    let values = form_ok.read(cx).values.clone();
                    plugins::run(&plugin, &id, dir.clone(), paths.clone(), values);
                    window.close_dialog(cx);
                })),
        )
    });
}

type Changed = Rc<dyn Fn(&Values, &mut App)>;

/// Controls for the fields of a plugin.
pub struct Fields {
    fields: Vec<Field>,
    pub values: Values,
    inputs: HashMap<String, Entity<InputState>>,
    areas: HashMap<String, Entity<TextareaState>>,
    changed: Option<Changed>,
    _subs: Vec<Subscription>,
}

impl Fields {
    fn new(
        fields: Vec<Field>,
        values: Values,
        changed: Option<Changed>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (mut inputs, mut areas, mut subs) = (HashMap::new(), HashMap::new(), Vec::new());
        for f in &fields {
            let value = values.get(&f.id).cloned().unwrap_or_default();
            let id = f.id.clone();
            if f.kind == Kind::Lines {
                let area = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10).default_value(value));
                subs.push(cx.subscribe(&area, move |this: &mut Self, area, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = area.read(cx).value().to_string();
                        this.set(&id, text, cx);
                    }
                }));
                areas.insert(f.id.clone(), area);
                continue;
            }
            if f.kind != Kind::Text {
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
            subs.push(cx.subscribe(&input, move |this: &mut Self, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    this.set(&id, text, cx);
                }
            }));
            inputs.insert(f.id.clone(), input);
        }
        Self { fields, values, inputs, areas, changed, _subs: subs }
    }

    fn first_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.fields.iter().find_map(|f| {
            let input = self.inputs.get(&f.id).map(|i| i.focus_handle(cx));
            input.or_else(|| self.areas.get(&f.id).map(|a| a.focus_handle(cx)))
        })
    }

    fn set(&mut self, id: &str, value: String, cx: &mut Context<Self>) {
        if self.values.get(id) != Some(&value) {
            self.values.insert(id.to_string(), value);
            if let Some(changed) = self.changed.clone() {
                changed(&self.values, cx);
            }
        }
        cx.notify();
    }

    fn pick_folder(&mut self, id: String, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Выбрать").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |f, cx| f.set(&id, dir.to_string_lossy().into_owned(), cx));
            }
        })
        .detach();
    }
}

impl Render for Fields {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = General::get(cx).language;
        let muted = cx.theme().muted_foreground;
        let mut body = v_flex().gap_3();
        for (ix, f) in self.fields.clone().into_iter().enumerate() {
            let value = self.values.get(&f.id).cloned().unwrap_or_default();
            let title: SharedString = f.title.get(&lang).to_string().into();
            let hint = (!f.hint.is_empty())
                .then(|| div().text_xs().text_color(muted).child(SharedString::from(f.hint.get(&lang).to_string())));
            let id = f.id.clone();
            if f.kind == Kind::Toggle {
                let on = value == "1";
                body = body.child(
                    h_flex()
                        .id(("plugin-toggle", ix))
                        .gap_3()
                        .items_start()
                        .cursor_pointer()
                        .child(div().pt(crate::ui::s(2.)).child(Checkbox::new(("plugin-box", ix)).checked(on)))
                        .child(v_flex().flex_1().min_w_0().child(div().text_sm().child(title)).children(hint))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set(&id, if on { String::new() } else { "1".into() }, cx)
                        })),
                );
                continue;
            }
            let control = match &f.kind {
                Kind::Choice { options } => h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(options.iter().enumerate().map(|(i, o)| {
                        let (id, pick) = (id.clone(), o.id.clone());
                        Button::new(SharedString::from(format!("plugin-choice-{ix}-{i}")))
                            .small()
                            .label(o.title.get(&lang).to_string())
                            .selected(value == o.id)
                            .on_click(cx.listener(move |this, _, _, cx| this.set(&id, pick.clone(), cx)))
                    }))
                    .into_any_element(),
                Kind::Folder => h_flex()
                    .gap_2()
                    .child(
                        Button::new(("plugin-folder", ix))
                            .small()
                            .label(tr("Выбрать папку…"))
                            .on_click(cx.listener(move |this, _, _, cx| this.pick_folder(id.clone(), cx))),
                    )
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(if value.is_empty() {
                        tr("папка загрузок").to_string()
                    } else {
                        value
                    }))
                    .into_any_element(),
                Kind::Lines => match self.areas.get(&f.id) {
                    Some(area) => Textarea::new(area).into_any_element(),
                    None => continue,
                },
                Kind::Text => match self.inputs.get(&f.id) {
                    Some(input) => Input::new(input).into_any_element(),
                    None => continue,
                },
                Kind::Toggle | Kind::Unknown => continue,
            };
            body = body.child(v_flex().gap_1().child(div().text_sm().child(title)).child(control).children(hint));
        }
        body
    }
}

/// The cards of the plugins in the settings.
pub struct Page {
    /// Plugin being installed or removed.
    busy: Option<String>,
    note: Option<(bool, SharedString)>,
    /// Options by plugin id.
    fields: HashMap<String, Entity<Fields>>,
    /// Plugin ids whose cards are open; every plugin starts folded.
    expanded: HashSet<String>,
}

fn permission_text(p: Permission) -> &'static str {
    match p {
        Permission::Network => tr("выходит в интернет"),
        Permission::Files => tr("сохраняет файлы в выбранные вами папки"),
        Permission::Programs => tr("скачивает и запускает свои программы"),
        Permission::Browser => tr("принимает ссылки из браузера, а cookies — если разрешите"),
        Permission::Clipboard => tr("помещает текст в буфер обмена"),
        Permission::Vfs => tr("работает с файлами на удалённом или виртуальном хранилище"),
        Permission::Unknown => tr("использует дополнительные возможности"),
    }
}

impl Page {
    pub fn new() -> Self {
        Self { busy: None, note: None, fields: HashMap::new(), expanded: HashSet::new() }
    }

    fn work(
        &mut self,
        id: &str,
        done: &'static str,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(id.to_string());
        self.note = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { job() }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                this.fields.clear();
                this.note = Some(match result {
                    Ok(()) => (true, done.into()),
                    Err(e) => (false, e.into()),
                });
                cx.refresh_windows();
            });
        })
        .detach();
        cx.notify();
    }

    fn pick_package(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Выбрать").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(file) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| {
                    this.work("file", tr("Плагин установлен"), move || plugins::install_file(&file), cx)
                });
            }
        })
        .detach();
    }

    fn pick_dev_local(&mut self, archive: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: archive,
            directories: !archive,
            multiple: false,
            prompt: Some(tr("Выбрать").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(source) = paths.into_iter().next()
            {
                let staged = cx
                    .background_spawn(async move { plugins::read_dev_local_staged(&source).map(Arc::new) })
                    .await;
                let _ = cx.update(|window, cx| {
                    let _ = this.update(cx, |this, cx| match staged {
                        Ok(pkg) => this.confirm_dev_local(pkg, window, cx),
                        Err(e) => {
                            this.note = Some((false, e.into()));
                            cx.notify();
                        }
                    });
                });
            }
        })
        .detach();
    }

    fn confirm_dev_local(
        &mut self,
        pkg: Arc<plugins::DevLocalPackage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let lang = General::get(cx).language;
        window.open_centered(cx, move |dialog, _, cx| {
            let manifest = &pkg.manifest;
            let muted = cx.theme().muted_foreground;
            let warning = cx.theme().warning;
            let name = manifest.name.get(&lang).to_string();
            let about = manifest.about.get(&lang).to_string();
            let mut body = v_flex().gap_3().child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_baseline()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(name))
                            .child(div().text_xs().text_color(muted).child(manifest.version.clone())),
                    )
                    .when(!about.is_empty(), |d| d.child(div().text_sm().child(about))),
            );
            if let Some(perms) = Self::permissions(&manifest.permissions, cx) {
                body = body.child(perms);
            }
            body = body.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(warning.opacity(0.14))
                    .border_1()
                    .border_color(warning.opacity(0.35))
                    .text_sm()
                    .text_color(warning)
                    .child(tr(
                        "Локальный плагин без подписи KitsuneOrg. Запускается с правами вашего пользователя.",
                    )),
            );
            let view = view.clone();
            let pkg = pkg.clone();
            dialog.title(tr("Установить локальный плагин?")).w(crate::ui::s(520.)).child(body).footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("plugin-dev-no")
                            .label(tr("Отмена"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("plugin-dev-yes").primary().label(tr("Установить")).on_click(
                        move |_, window, cx| {
                            window.close_dialog(cx);
                            if !General::get(cx).plugins.allow_unsigned_local {
                                let _ = view.update(cx, |this, cx| {
                                    this.note = Some((false, tr("Локальные плагины выключены в настройках").into()));
                                    cx.notify();
                                });
                                return;
                            }
                            let pkg = pkg.clone();
                            let _ = view.update(cx, |this, cx| {
                                this.work(
                                    "dev-local",
                                    tr("Плагин установлен"),
                                    move || plugins::install_dev_local_staged(&pkg).map(|_| ()),
                                    cx,
                                );
                            });
                        },
                    )),
            )
        });
    }

    /// Asks `[title, text, yes]` and runs `go` on "yes".
    fn confirm(
        &self,
        [title, text, yes]: [&'static str; 3],
        window: &mut Window,
        cx: &mut Context<Self>,
        go: impl Fn(&mut App) + 'static,
    ) {
        let go = Rc::new(go);
        window.open_centered(cx, move |dialog, _, _| {
            let go = go.clone();
            dialog.title(title).w(crate::ui::s(460.)).child(div().child(text)).footer(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("plugin-ask-no")
                            .label(tr("Отмена"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(Button::new("plugin-ask-yes").primary().label(yes).on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        go(cx);
                    })),
            )
        });
    }

    fn fields_of(&mut self, p: &Installed, window: &mut Window, cx: &mut Context<Self>) -> Entity<Fields> {
        let m = &p.manifest;
        if let Some(f) = self.fields.get(&m.id) {
            return f.clone();
        }
        let values = plugins::filled(&m.settings, General::get(cx).plugins.values.get(&m.id));
        let id = m.id.clone();
        let save: Changed = Rc::new(move |values, cx| {
            let mut g = General::get(cx);
            g.plugins.values.insert(id.clone(), values.clone());
            set_general(g, cx);
        });
        let fields = cx.new(|cx| Fields::new(m.settings.clone(), values, Some(save), window, cx));
        self.fields.insert(m.id.clone(), fields.clone());
        fields
    }

    fn card(&self, cx: &App) -> Div {
        v_flex()
            .w_full()
            .p_4()
            .gap_3()
            .rounded_lg()
            .bg(crate::glass::panel(cx))
            .border_1()
            .border_color(cx.theme().border)
    }

    /// Name, version and what it is.
    fn heading(name: String, version: Option<&str>, about: String, badge: Option<&'static str>, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_baseline()
                    .flex_wrap()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(name))
                    .children(version.map(|v| div().text_xs().text_color(muted).child(v.to_string())))
                    .children(badge.map(|b| {
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .text_xs()
                            .text_color(warning)
                            .bg(warning.opacity(0.14))
                            .border_1()
                            .border_color(warning.opacity(0.35))
                            .child(tr(b))
                    })),
            )
            .child(div().text_sm().child(about))
    }

    /// What a plugin declares it does (informational, not enforced by the OS).
    fn permissions(permissions: &[Permission], cx: &App) -> Option<Div> {
        let mut parts: Vec<&'static str> = Vec::with_capacity(permissions.len());
        for p in permissions {
            let text = permission_text(*p);
            if !parts.contains(&text) {
                parts.push(text);
            }
        }
        if parts.is_empty() {
            return None;
        }
        let can = parts.join(", ");
        let muted = cx.theme().muted_foreground;
        Some(
            v_flex()
                .gap_0p5()
                .text_xs()
                .text_color(muted)
                .child(trf("Плагин {}.", &[&can]))
                .child(tr("Это заявленные возможности плагина — операционная система их не ограничивает.")),
        )
    }

    /// The chevron button that opens or folds a plugin card.
    fn fold_button(&self, id: &str, cx: &mut Context<Self>) -> Button {
        let open = self.expanded.contains(id);
        let key = id.to_string();
        Button::new(SharedString::from(format!("plugin-fold-{id}")))
            .small()
            .ghost()
            .icon(if open { IconName::ChevronDown } else { IconName::ChevronRight })
            .label(if open { tr("Свернуть") } else { tr("Развернуть") })
            .on_click(cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                if !this.expanded.remove(&key) {
                    this.expanded.insert(key.clone());
                }
                cx.notify();
            }))
    }

    fn installed(&mut self, p: &Installed, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let g = General::get(cx);
        let (m, lang) = (&p.manifest, g.language.clone());
        let id = m.id.clone();
        let on = g.plugins.active(&id);
        let (sound, usable) = (p.sound, p.usable_for(&g.plugins));
        let dev_off = p.dev_local && !g.plugins.allow_unsigned_local;
        let busy = self.busy.is_some();
        let offer = CATALOG.iter().find(|o| o.id == id);
        let newer = if sound { crate::plugin_updates::available(&id, &m.version) } else { None };
        let revoked = sound && p.revoked();
        let outdated = !p.dev_local && offer.is_some() && (!sound || newer.is_some() || revoked);
        let open = self.expanded.contains(&id);
        let badge = p.dev_local.then_some("Локальный (без подписи)");
        let (heading, permissions) = if p.dev_local {
            (
                Self::heading(
                    m.name.get(&lang).into(),
                    Some(&m.version),
                    m.about.get(&lang).into(),
                    badge,
                    cx,
                ),
                Self::permissions(&m.permissions, cx),
            )
        } else {
            match offer {
                // Files that are not ours do not describe themselves.
                Some(o) if !sound => (
                    Self::heading(tr(o.name).into(), None, tr(o.about).into(), None, cx),
                    Self::permissions(o.permissions, cx),
                ),
                None if !sound => (Self::heading(id.clone(), None, String::new(), None, cx), None),
                _ => (
                    Self::heading(
                        m.name.get(&lang).into(),
                        Some(&m.version),
                        m.about.get(&lang).into(),
                        None,
                        cx,
                    ),
                    Self::permissions(&m.permissions, cx),
                ),
            }
        };
        let name = |what: &str| SharedString::from(format!("plugin-{what}-{id}"));
        let mut buttons = h_flex().gap_2().flex_wrap();
        if outdated {
            let id = id.clone();
            let update = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                let (plugin, mirror) = (id.clone(), General::get(cx).update_mirror);
                this.work(&id, tr("Плагин обновлён"), move || plugins::install_offer(&plugin, &mirror), cx)
            });
            buttons = buttons.child(
                Button::new(name("update"))
                    .small()
                    .primary()
                    .label(match &newer {
                        _ if !sound => tr("Установить заново").to_string(),
                        Some(v) => trf("Обновить до {}", &[v]),
                        None => tr("Обновить").to_string(),
                    })
                    .disabled(busy)
                    .on_click(update),
            );
        }
        if on && usable {
            for a in actions(&g, Place::Settings, &[]).into_iter().filter(|a| a.plugin == id) {
                buttons = buttons.child(
                    Button::new(SharedString::from(a.row()))
                        .small()
                        .label(a.label.clone())
                        .on_click(move |_, window, cx| run(a.clone(), None, Vec::new(), window, cx)),
                );
            }
        }
        let gone = id.clone();
        let remove = cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| {
            let (view, id) = (cx.entity().downgrade(), gone.clone());
            let text =
                tr("Удалятся сам плагин, его списки и скачанные им программы. Ваши загруженные файлы останутся.");
            this.confirm([tr("Удалить плагин?"), text, tr("Удалить")], window, cx, move |cx| {
                let id = id.clone();
                let _ = view.update(cx, |this, cx| {
                    let plugin = id.clone();
                    this.work(&id, tr("Плагин удалён"), move || plugins::remove(&plugin), cx)
                });
            });
        });
        buttons = buttons
            .child(Button::new(name("remove")).small().ghost().label(tr("Удалить")).disabled(busy).on_click(remove));
        let flip = id.clone();
        let switch = Button::new(name("on"))
            .small()
            .label(if on { tr("Включён") } else { tr("Выключен") })
            .selected(on)
            .on_click(move |_, _, cx| {
                let mut g = General::get(cx);
                if !g.plugins.off.remove(&flip) {
                    g.plugins.off.insert(flip.clone());
                }
                set_general(g, cx);
            });
        let fields = (open && on && usable && !m.settings.is_empty()).then(|| self.fields_of(p, window, cx));
        let fold = self.fold_button(&id, cx);
        let mut card = self.card(cx).child(
            h_flex()
                .gap_3()
                .items_start()
                .child(heading)
                .child(
                    h_flex()
                        .gap_2()
                        .flex_shrink_0()
                        .items_center()
                        .children((sound || p.dev_local).then_some(switch))
                        .child(fold),
                ),
        );
        if dev_off {
            card = card
                .child(div().text_sm().text_color(muted).child(tr("Отключён: включите режим разработчика")));
        }
        if open {
            card = card
                .children(permissions)
                .when(!usable && !dev_off, |d| {
                    let text = if p.dev_local {
                        if m.api == folderfox_plugin::API {
                            trf("Плагину нужна FolderFox {} или новее.", &[&m.min_app])
                        } else {
                            tr("Плагин сделан для другой версии FolderFox").to_string()
                        }
                    } else if !sound {
                        tr("Файлы плагина изменены или не подписаны, поэтому он не запускается.").to_string()
                    } else if revoked {
                        tr("В этой версии плагина нашлась уязвимость, она не запускается. Обновите плагин.").to_string()
                    } else if m.api == folderfox_plugin::API {
                        trf("Плагину нужна FolderFox {} или новее.", &[&m.min_app])
                    } else {
                        tr("Плагин сделан для другой версии FolderFox").to_string()
                    };
                    d.child(div().text_sm().text_color(danger).child(text))
                })
                .children(fields)
                .child(buttons);
        }
        card
    }
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let g = General::get(cx);
        if !g.plugins.on {
            return v_flex();
        }
        let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
        let dev_mode = g.plugins.allow_unsigned_local;
        let dev_toggle = h_flex()
            .id("plugin-dev-mode")
            .gap_3()
            .items_start()
            .cursor_pointer()
            .child(div().pt(crate::ui::s(2.)).child(Checkbox::new("plugin-dev-mode-box").checked(dev_mode)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(tr("Режим разработчика плагинов")))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "Позволяет устанавливать и запускать свои локальные плагины без подписи KitsuneOrg. Используйте только для собственного или проверенного кода.",
                    ))),
            )
            .on_click(cx.listener(|_: &mut Self, _: &ClickEvent, _, cx| {
                let mut g = General::get(cx);
                g.plugins.allow_unsigned_local = !g.plugins.allow_unsigned_local;
                set_general(g, cx);
            }));
        let list = plugins::list();
        let mut out = v_flex().gap_4().child(self.card(cx).child(dev_toggle));
        for p in list.iter() {
            out = out.child(self.installed(p, window, cx));
        }
        for o in CATALOG.iter().filter(|o| !list.iter().any(|p| p.manifest.id == o.id)) {
            let installing = self.busy.as_deref() == Some(o.id);
            let open = self.expanded.contains(o.id);
            let heading = Self::heading(tr(o.name).into(), None, tr(o.about).into(), None, cx);
            let permissions = Self::permissions(o.permissions, cx);
            let get = cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                let mirror = General::get(cx).update_mirror;
                this.work(o.id, tr("Плагин установлен"), move || plugins::install_offer(o.id, &mirror), cx)
            });
            let fold = self.fold_button(o.id, cx);
            let mut card = self.card(cx).child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(heading)
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_shrink_0()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!("plugin-get-{}", o.id)))
                                    .small()
                                    .primary()
                                    .label(if installing { tr("Установка…") } else { tr("Установить") })
                                    .disabled(self.busy.is_some())
                                    .on_click(get),
                            )
                            .child(fold),
                    ),
            );
            if open {
                card = card.children(permissions);
            }
            out = out.child(card);
        }
        let mut tools = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("plugin-check")
                    .small()
                    .ghost()
                    .label(tr("Проверить обновления"))
                    .disabled(self.busy.is_some() || list.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mirror = General::get(cx).update_mirror;
                        let check = move || crate::plugin_updates::fetch(&mirror).map(|_| ());
                        this.work("check", tr("Список версий плагинов получен"), check, cx)
                    })),
            )
            .child(
                Button::new("plugin-file")
                    .small()
                    .ghost()
                    .label(tr("Установить из файла…"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.pick_package(cx))),
            );
        if dev_mode {
            tools = tools
                .child(
                    Button::new("plugin-dev-folder")
                        .small()
                        .ghost()
                        .label(tr("Установить локальный плагин (папка)…"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.pick_dev_local(false, window, cx))),
                )
                .child(
                    Button::new("plugin-dev-zip")
                        .small()
                        .ghost()
                        .label(tr("Установить локальный плагин (.zip)…"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|this, _, window, cx| this.pick_dev_local(true, window, cx))),
                );
        }
        out.children(
            self.note
                .clone()
                .map(|(good, text)| div().px_1().text_sm().text_color(if good { muted } else { danger }).child(text)),
        )
        .child(tools)
    }
}

#[cfg(test)]
mod tests {
    use super::links_in;
    use core::prelude::v1::test;

    #[test]
    fn takes_links_out_of_a_text() {
        let text = "see https://a.example/x?y=1 and\nHTTP://b.example  https://a.example/x?y=1";
        assert_eq!(links_in(text), "https://a.example/x?y=1\nHTTP://b.example");
        assert_eq!(links_in("magnet:?xt=urn:btih:00 привет"), "magnet:?xt=urn:btih:00");
        assert_eq!(links_in("C:\\файл.txt пароль"), "");
    }
}
