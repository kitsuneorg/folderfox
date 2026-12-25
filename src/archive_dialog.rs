//! The "Create archive" dialog: name, format, compression, and for the formats
//! that have them the dictionary (7z), parts and password (zip, 7z, rar). The
//! format follows the typed extension; a name without one gets the extension
//! of the chosen format. The last choice is offered again.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::design::{modal_footer, modal_header};
use crate::fs::archive::{self, Level, Packing};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;
use crate::settings::General;
use crate::ui::{CenteredDialog as _, s};

/// Formats a new archive can have, by extension; rar only with the external
/// `rar` program.
const FORMATS: [&str; 7] = [".zip", ".7z", ".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2", ".tar"];

/// Dictionary sizes offered for 7z, in MiB.
const DICTS: [u32; 6] = [1, 8, 16, 64, 128, 256];

const MIB: u64 = 1 << 20;

/// Part sizes offered: label and MiB. 4095 is the largest whole number of
/// MiB a file on FAT32 can have.
const PARTS: [(&str, u64); 4] = [("10", 10), ("100", 100), ("1000", 1000), ("FAT32", 4095)];

/// Saved in the general settings.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ArchivePrefs {
    /// Extension of a new archive, one of `FORMATS` or ".rar".
    pub format: String,
    pub level: Level,
    /// MiB; `None` goes by the level.
    pub dict: Option<u32>,
    /// "Extract here" makes a folder when the archive has no single top item.
    pub tidy: bool,
    /// Go into the folder made.
    pub open_after: bool,
    /// The archive goes to the trash once unpacked without errors.
    pub trash_after: bool,
}

impl Default for ArchivePrefs {
    fn default() -> Self {
        Self {
            format: ".zip".into(),
            level: Level::Normal,
            dict: None,
            tidy: false,
            open_after: false,
            trash_after: false,
        }
    }
}

#[derive(Clone, Copy)]
struct Choice {
    ext: &'static str,
    level: Level,
    /// MiB; `None` goes by the level.
    dict: Option<u32>,
}

pub fn formats() -> Vec<&'static str> {
    let mut all = FORMATS.to_vec();
    if archive::rar_binary().is_some() {
        all.insert(2, ".rar");
    }
    all
}

/// The format a name asks for by its extension.
fn format_of(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    formats().into_iter().find(|ext| lower.ends_with(ext))
}

/// The file name the archive gets: the typed one, with the extension of the
/// chosen format when it names none.
fn full_name(typed: &str, ext: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() || archive::creatable(typed) { typed.to_string() } else { format!("{typed}{ext}") }
}

/// "100", "1,5" (MiB) → bytes. Empty is `Ok(None)`: one file.
fn part_size(text: &str) -> Result<Option<u64>, ()> {
    let text = text.trim().replace(',', ".");
    if text.is_empty() {
        return Ok(None);
    }
    let mib: f64 = text.parse().map_err(|_| ())?;
    let bytes = mib * MIB as f64;
    // Smaller parts would mean thousands of files.
    if bytes.is_finite() && bytes >= MIB as f64 && bytes < 1e15 { Ok(Some(bytes as u64)) } else { Err(()) }
}

struct Form {
    pane: WeakEntity<FilePane>,
    dir: PathBuf,
    sources: Vec<PathBuf>,
    name: Entity<InputState>,
    password: Entity<InputState>,
    part: Entity<InputState>,
    choice: Choice,
    _subs: Vec<Subscription>,
}

/// Asks how to pack `sources` into an archive in `dir`; `base` is the name
/// offered, without an extension.
pub fn open(
    pane: WeakEntity<FilePane>,
    dir: PathBuf,
    sources: Vec<PathBuf>,
    base: String,
    window: &mut Window,
    cx: &mut App,
) {
    let saved = General::get(cx).archives;
    let ext = formats().into_iter().find(|f| *f == saved.format).unwrap_or(".zip");
    let choice = Choice { ext, level: saved.level, dict: saved.dict };
    let form = cx.new(|cx| {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(format!("{base}{}", choice.ext)));
        let password = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Без пароля")).masked(true));
        let part = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Одним файлом")));
        let mut subs = Vec::new();
        for input in [&name, &password, &part] {
            subs.push(cx.subscribe_in(input, window, |this: &mut Form, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { .. } => this.commit(window, cx),
                InputEvent::Change => {
                    if input == &this.name
                        && let Some(ext) = format_of(&this.name.read(cx).value())
                    {
                        this.choice.ext = ext;
                    }
                    cx.notify();
                }
                _ => {}
            }));
        }
        Form { pane, dir, sources, name, password, part, choice, _subs: subs }
    });
    let first = std::cell::Cell::new(true);
    window.open_centered(cx, move |dialog, window, cx| {
        if first.replace(false) {
            form.read(cx).name.focus_handle(cx).focus(window, cx);
        }
        let ok = form.clone();
        dialog
            .title(modal_header(
                Lucide::FolderArchive,
                tr("Создать архив"),
                None,
                cx,
            ))
            .w(s(560.))
            .child(form.clone())
            .footer(
                modal_footer(cx).child(div().flex_1()).child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("arc-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("arc-ok")
                                .primary()
                                .label(tr("Создать"))
                                .on_click(move |_, window, cx| ok.update(cx, |f, cx| f.commit(window, cx))),
                        ),
                ),
            )
    });
}

impl Form {
    fn set_format(&mut self, ext: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.name.read(cx).value().to_string();
        let base = if format_of(&typed).is_some() { archive::stem(Path::new(&typed)) } else { typed };
        self.choice.ext = ext;
        self.name.update(cx, |i, cx| i.set_value(format!("{base}{ext}"), window, cx));
        cx.notify();
    }

    fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = full_name(&self.name.read(cx).value(), self.choice.ext);
        if !crate::pane::valid_item_name(&name) {
            window.push_notification(tr("Недопустимое имя"), cx);
            return;
        }
        let lockable = archive::supports_password(&name);
        let password = Some(self.password.read(cx).value().to_string()).filter(|p| !p.is_empty());
        // Never drop a typed password silently into an unprotected archive.
        if password.is_some() && !lockable {
            window.push_notification(tr("Пароль поддерживают только zip, 7z и rar"), cx);
            return;
        }
        let volume = match part_size(&self.part.read(cx).value()) {
            Ok(v) => v.filter(|_| lockable),
            Err(()) => {
                window.push_notification(tr("Размер части: число от 1 МБ"), cx);
                return;
            }
        };
        if std::fs::symlink_metadata(self.dir.join(&name)).is_ok() {
            window.push_notification(trf("«{}» уже существует", &[&name]), cx);
            return;
        }
        let mut g = General::get(cx);
        (g.archives.format, g.archives.level, g.archives.dict) =
            (self.choice.ext.into(), self.choice.level, self.choice.dict);
        crate::settings::set_general(g, cx);
        let how = Packing {
            level: self.choice.level,
            password,
            dict: self.choice.dict.map(|mib| mib << 20),
            volume,
        };
        let (dir, sources) = (self.dir.clone(), std::mem::take(&mut self.sources));
        window.close_dialog(cx);
        let _ = self.pane.update(cx, |pane, cx| {
            pane.focus(window, cx);
            pane.pack(dir.join(name), sources, how, window, cx);
        });
    }
}

/// A caption on the left and its controls on the right.
fn row(caption: &'static str, controls: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .items_start()
        .gap_3()
        .child(
            h_flex()
                .w(s(104.))
                .h(s(24.))
                .flex_shrink_0()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr(caption)),
        )
        .child(div().flex_1().min_w_0().child(controls))
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let typed = self.name.read(cx).value().trim().to_string();
        let name = full_name(&typed, self.choice.ext);
        let lower = name.to_lowercase();
        let sevenz = lower.ends_with(".7z");
        let lockable = archive::supports_password(&name);
        let Choice { ext, level, dict } = self.choice;
        let note = |text: String| div().pt_1().text_xs().text_color(cx.theme().muted_foreground).child(text);

        let format_row = h_flex().gap_1().flex_wrap().children(formats().into_iter().enumerate().map(|(i, e)| {
            Button::new(("arc-format", i))
                .small()
                .label(&e[1..])
                .selected(ext == e)
                .on_click(cx.listener(move |this, _, window, cx| this.set_format(e, window, cx)))
        }));
        let level_row = h_flex().gap_1().flex_wrap().children(Level::ALL.into_iter().enumerate().map(|(i, l)| {
            Button::new(("arc-level", i)).small().label(tr(l.label())).selected(level == l).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.choice.level = l;
                    cx.notify();
                },
            ))
        }));
        let dicts = std::iter::once(None).chain(DICTS.into_iter().map(Some));
        let dict_row = h_flex().gap_1().flex_wrap().children(dicts.enumerate().map(|(i, d)| {
            let label = d.map_or_else(|| tr("Авто").to_string(), |mib| format!("{mib} {}", tr("МБ")));
            Button::new(("arc-dict", i)).small().label(label).selected(dict == d).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.choice.dict = d;
                    cx.notify();
                },
            ))
        }));
        let part_row = h_flex()
            .gap_1()
            .child(div().w(s(130.)).child(Input::new(&self.part).small().cleanable(true)))
            .child(div().px_1().text_sm().text_color(cx.theme().muted_foreground).child(tr("МБ")))
            .children(PARTS.into_iter().enumerate().map(|(i, (label, mib))| {
                let part = self.part.clone();
                Button::new(("arc-part", i)).small().ghost().label(label).on_click(move |_, window, cx| {
                    part.update(cx, |i, cx| i.set_value(mib.to_string(), window, cx));
                })
            }));

        v_flex()
            .gap_3()
            .child(
                v_flex().child(Input::new(&self.name)).when(!typed.is_empty() && name != typed, |d| {
                    d.child(note(trf("Файл будет называться «{}»", &[&name])))
                }),
            )
            .child(row("Формат", format_row, cx))
            .child(row(
                "Сжатие",
                v_flex().child(level_row).when(lower.ends_with(".tar.zst") && level != Level::Store, |d| {
                    d.child(note(tr("zstd здесь только с быстрым уровнем").into()))
                }),
                cx,
            ))
            .when(sevenz && level != Level::Store, |d| {
                let big = dict.filter(|mib| *mib >= 64);
                d.child(row(
                    "Словарь",
                    v_flex().child(dict_row).when_some(big, |d, mib| {
                        let memory = folderfox_archive::sevenz::pack_memory(mib << 20);
                        d.child(note(trf("Нужно до {} памяти", &[&crate::fs::format_size(memory)])))
                    }),
                    cx,
                ))
            })
            .when(lockable, |d| {
                d.child(row("Части по", part_row, cx)).child(row(
                    "Пароль",
                    v_flex()
                        .child(Input::new(&self.password).small().mask_toggle())
                        .when(!lower.ends_with(".rar") && !self.password.read(cx).value().is_empty(), |d| {
                            d.child(note(tr("Имена файлов внутри останутся видны без пароля").into()))
                        }),
                    cx,
                ))
            })
            .when(!lockable, |d| d.child(note(tr("Пароль и деление на части есть у zip, 7z и rar").into())))
    }
}

#[cfg(test)]
mod tests {
    use super::{format_of, full_name, part_size};

    #[test]
    fn the_extension_picks_the_format() {
        assert_eq!(format_of("Фото.7Z"), Some(".7z"));
        assert_eq!(format_of("a.tar.gz"), Some(".tar.gz"));
        assert_eq!(format_of("report.2024"), None);
        assert_eq!(full_name("report.2024", ".7z"), "report.2024.7z");
        assert_eq!(full_name(" a.zip ", ".7z"), "a.zip");
        assert_eq!(full_name("  ", ".7z"), "");
    }

    #[test]
    fn part_sizes() {
        assert_eq!(part_size(""), Ok(None));
        assert_eq!(part_size("1,5"), Ok(Some(1_572_864)));
        assert!(part_size("0").is_err() && part_size("abc").is_err() && part_size("-3").is_err() && part_size("inf").is_err());
    }
}
