//! The "Convert…" dialog: every ffmpeg choice (container, codecs, quality,
//! size, frame rate, sound, trim) for the selected audio/video files. The
//! choices are remembered in `general.json` (`convert.advanced`).

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::convert::{self, AUDIO_CONTAINERS, Advanced, VIDEO_CONTAINERS};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;

/// A form made of rows of choices, with a folder for the results.
pub trait Choices: Sized + 'static {
    type Options;
    fn set(&mut self, f: impl FnOnce(&mut Self::Options), cx: &mut Context<Self>);
    /// None = next to each source file.
    fn out_dir(&mut self) -> &mut Option<PathBuf>;
}

struct ConvertForm {
    video_source: bool,
    adv: Advanced,
    start: Entity<InputState>,
    end: Entity<InputState>,
    /// None = next to each source file.
    out_dir: Option<PathBuf>,
    _subs: Vec<Subscription>,
}

pub fn pick_folder<F: Choices>(cx: &mut Context<F>) {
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
            let _ = this.update(cx, |f, cx| {
                *f.out_dir() = Some(dir);
                cx.notify();
            });
        }
    })
    .detach();
}

/// "Save to": the folder, "Folder…" and back to the folders of the sources.
pub fn folder_row<F: Choices>(out_dir: &Option<PathBuf>, cx: &mut Context<F>) -> Div {
    let where_to = match out_dir {
        Some(d) => d.display().to_string(),
        None => tr("Рядом с исходными файлами").to_string(),
    };
    h_flex()
        .gap_2()
        .items_center()
        .child(div().text_sm().w(crate::ui::s(130.)).flex_shrink_0().child(tr("Сохранить в")))
        .child(div().flex_1().min_w_0().text_sm().truncate().child(where_to))
        .child(Button::new("cv-pick-dir").small().label(tr("Папка…")).on_click(cx.listener(|_, _, _, cx| pick_folder(cx))))
        .when(out_dir.is_some(), |d| {
            d.child(Button::new("cv-same-dir").small().ghost().label(tr("Рядом с исходными")).on_click(cx.listener(
                |this, _, _, cx| {
                    *this.out_dir() = None;
                    cx.notify();
                },
            )))
        })
}

/// A row with one checkbox under the choices.
pub fn check_row<F: Choices>(
    id: &'static str,
    label: &'static str,
    on: bool,
    flip: fn(&mut F::Options),
    cx: &mut Context<F>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .gap_2()
        .items_center()
        .cursor_pointer()
        .child(div().w(crate::ui::s(130.)).flex_shrink_0())
        .child(Checkbox::new((id, 0usize)).checked(on))
        .child(div().text_sm().child(label))
        .on_click(cx.listener(move |this, _, _, cx| this.set(flip, cx)))
}

impl Choices for ConvertForm {
    type Options = Advanced;

    fn set(&mut self, f: impl FnOnce(&mut Advanced), cx: &mut Context<Self>) {
        f(&mut self.adv);
        self.adv.normalize(self.video_source);
        cx.notify();
    }

    fn out_dir(&mut self) -> &mut Option<PathBuf> {
        &mut self.out_dir
    }
}

impl ConvertForm {
    /// The current choices with the trim fields read from the inputs.
    fn current(&self, cx: &App) -> Advanced {
        let mut a = self.adv.clone();
        a.start = self.start.read(cx).value().to_string();
        a.end = self.end.read(cx).value().to_string();
        a
    }
}

/// One labelled row of choice chips.
pub fn chips<F: Choices, T: Clone + PartialEq + 'static>(
    id: &'static str,
    label: String,
    options: Vec<(T, String)>,
    current: &T,
    set: fn(&mut F::Options, T),
    cx: &mut Context<F>,
) -> Div {
    let mut row = h_flex()
        .gap_1()
        .flex_wrap()
        .items_center()
        .child(div().text_sm().w(crate::ui::s(130.)).flex_shrink_0().child(label));
    for (i, (value, text)) in options.into_iter().enumerate() {
        let on = &value == current;
        row = row.child(Button::new((id, i)).small().label(text).selected(on).on_click(cx.listener(
            move |this, _, _, cx| {
                let v = value.clone();
                this.set(|a| set(a, v), cx);
            },
        )));
    }
    row
}

impl Render for ConvertForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let mono = cx.theme().mono_font_family.clone();
        let a = self.adv.clone();
        let containers: Vec<(String, String)> = VIDEO_CONTAINERS
            .iter()
            .filter(|_| self.video_source)
            .chain(AUDIO_CONTAINERS)
            .map(|c| (c.to_string(), c.to_uppercase()))
            .collect();
        let vcodecs = convert::vcodecs_for(&a.container);
        let acodecs = convert::acodecs_for(&a.container);
        let gif = a.container == "gif";
        let encodes_video = !vcodecs.is_empty() && a.vcodec != "copy";
        let encodes_audio = !acodecs.is_empty() && a.acodec != "copy" && a.acodec != "none";

        let mut body =
            v_flex().w_full().min_w_0().gap_2().child(chips("cv-container", tr("Формат").into(), containers, &a.container, |a, v| a.container = v, cx));
        if !vcodecs.is_empty() {
            body = body.child(chips(
                "cv-vcodec",
                tr("Видео").into(),
                vcodecs.iter().map(|c| (c.to_string(), convert::codec_label(c))).collect(),
                &a.vcodec,
                |a, v| a.vcodec = v,
                cx,
            ));
        }
        if encodes_video {
            body = body
                .child(chips(
                    "cv-crf",
                    tr("Качество").into(),
                    vec![
                        (18u8, tr("Почти без потерь (18)").into()),
                        (20, "20".into()),
                        (23, tr("Среднее (23)").into()),
                        (26, "26".into()),
                        (28, tr("Компактное (28)").into()),
                        (32, "32".into()),
                    ],
                    &a.crf,
                    |a, v| a.crf = v,
                    cx,
                ))
                .child(chips(
                    "cv-speed",
                    tr("Скорость").into(),
                    vec![
                        ("fast".to_string(), tr("Быстрее (файл больше)").into()),
                        ("medium".to_string(), tr("Средняя").into()),
                        ("slow".to_string(), tr("Медленнее (файл меньше)").into()),
                    ],
                    &a.speed,
                    |a, v| a.speed = v,
                    cx,
                ));
        }
        if encodes_video && !gif {
            body = body.child(chips(
                "cv-height",
                tr("Размер").into(),
                [0u32, 2160, 1440, 1080, 720, 480]
                    .into_iter()
                    .map(|h| (h, if h == 0 { tr("Исходный").to_string() } else { format!("{h}p") }))
                    .collect(),
                &a.height,
                |a, v| a.height = v,
                cx,
            ));
        }
        if encodes_video || gif {
            body = body.child(chips(
                "cv-fps",
                tr("Кадров в секунду").into(),
                [0u32, 60, 30, 24, 15]
                    .into_iter()
                    .map(|f| (f, if f == 0 { tr("Исходная").to_string() } else { f.to_string() }))
                    .collect(),
                &a.fps,
                |a, v| a.fps = v,
                cx,
            ));
        }
        if !acodecs.is_empty() {
            body = body.child(chips(
                "cv-acodec",
                tr("Звук").into(),
                acodecs
                    .iter()
                    .filter(|c| self.video_source || **c != "copy")
                    .map(|c| (c.to_string(), convert::codec_label(c)))
                    .collect(),
                &a.acodec,
                |a, v| a.acodec = v,
                cx,
            ));
        }
        if encodes_audio && convert::acodec_has_bitrate(&a.acodec) {
            body = body.child(chips(
                "cv-abr",
                tr("Битрейт звука").into(),
                [96u32, 128, 160, 192, 256, 320].into_iter().map(|b| (b, trf("{} кбит/с", &[&b]))).collect(),
                &a.abitrate,
                |a, v| a.abitrate = v,
                cx,
            ));
        }
        if encodes_audio {
            body = body
                .child(chips(
                    "cv-rate",
                    tr("Частота").into(),
                    vec![(0u32, tr("Исходная").into()), (44_100, "44.1 kHz".into()), (48_000, "48 kHz".into())],
                    &a.sample_rate,
                    |a, v| a.sample_rate = v,
                    cx,
                ))
                .child(chips(
                    "cv-ch",
                    tr("Каналы").into(),
                    vec![(0u8, tr("Исходные").into()), (2, tr("Стерео").into()), (1, tr("Моно").into())],
                    &a.channels,
                    |a, v| a.channels = v,
                    cx,
                ));
        }
        if a.container == "mkv" {
            body = body.child(check_row(
                "cv-subs",
                tr("Сохранить субтитры и все дорожки"),
                a.keep_subs,
                |a| a.keep_subs = !a.keep_subs,
                cx,
            ));
        }
        body = body.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(div().text_sm().w(crate::ui::s(130.)).flex_shrink_0().child(tr("Обрезать")))
                .child(div().w(crate::ui::s(110.)).child(Input::new(&self.start).small()))
                .child(div().text_sm().text_color(muted).child("—"))
                .child(div().w(crate::ui::s(110.)).child(Input::new(&self.end).small()))
                .child(div().text_xs().text_color(muted).child(tr("ч:мм:сс, пусто = целиком"))),
        );
        body = body.child(folder_row(&self.out_dir, cx));
        let current = self.current(cx);
        let preview = match convert::advanced_args(&current, &crate::settings::General::get(cx).convert) {
            Ok(r) => div().text_xs().text_color(muted).font_family(mono).child(convert::command_preview(&r)),
            Err(e) => div().text_xs().text_color(danger).child(crate::i18n::say(&e)),
        };
        body.child(div().pt_1().child(preview))
    }
}

/// Opens the dialog for `files` (all audio or video) of `pane`.
pub fn open(files: Vec<PathBuf>, pane: WeakEntity<FilePane>, window: &mut Window, cx: &mut App) {
    let video_source = files.iter().any(|p| convert::is_video(&convert::ext_of(p)));
    let mut adv = crate::settings::General::get(cx).convert.advanced;
    adv.normalize(video_source);
    let start = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder("0:00");
        s.set_value(adv.start.clone(), window, cx);
        s
    });
    let end = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder(tr("до конца"));
        s.set_value(adv.end.clone(), window, cx);
        s
    });
    let form = cx.new(|cx| {
        // Re-render the command preview as the trim fields change.
        let subs = vec![
            cx.subscribe(&start, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe(&end, |_, _, _: &InputEvent, cx| cx.notify()),
        ];
        ConvertForm { video_source, adv, start, end, out_dir: None, _subs: subs }
    });
    let count = files.len();
    window.open_resizable_centered(cx, ResizableSpec::design(720., 620., 520., 360.), move |dialog, _, _| {
        let (form_go, files_go, pane_go) = (form.clone(), files.clone(), pane.clone());
        dialog
            .title(if count == 1 { tr("Конвертировать").to_string() } else { trf("Конвертировать файлы: {}", &[&count]) })
            .child(form.clone())
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cv-cancel").small().label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("cv-go").small().primary().label(tr("Конвертировать")).on_click(
                        move |_, window, cx| {
                            let adv = form_go.read(cx).current(cx);
                            let out_dir = form_go.read(cx).out_dir.clone();
                            let mut g = crate::settings::General::get(cx);
                            let recipe = match convert::advanced_args(&adv, &g.convert) {
                                Ok(r) => r,
                                Err(e) => {
                                    window.push_notification(crate::i18n::say(&e), cx);
                                    return;
                                }
                            };
                            g.convert.advanced = adv;
                            crate::settings::set_general(g, cx);
                            window.close_dialog(cx);
                            let (files, pane) = (files_go.clone(), pane_go.clone());
                            // Deferred: starting a job from inside the dialog's
                            // click handler would re-enter entity updates.
                            window.defer(cx, move |window, cx| {
                                let _ = pane.update(cx, |p, cx| {
                                    p.convert_with(files, convert::Plan::Ffmpeg(recipe), out_dir, window, cx)
                                });
                            });
                        },
                    )),
            )
    });
}
