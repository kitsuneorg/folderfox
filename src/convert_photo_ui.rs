//! The "Convert…" dialog for pictures: format, quality, size, turn, colours
//! and what is kept about the shot. The choices are remembered in
//! `general.json` (`convert.photo`).

use crate::ui::CenteredDialog as _;
use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::convert::{PHOTO_FORMATS, Photo, Plan};
use crate::convert_ui::{Choices, check_row, chips, folder_row};
use crate::i18n::{tr, trf};
use crate::pane::FilePane;

struct PhotoForm {
    photo: Photo,
    out_dir: Option<PathBuf>,
    /// ffmpeg is there: it writes lossy JPEG XL.
    ffmpeg: bool,
}

impl Choices for PhotoForm {
    type Options = Photo;

    fn set(&mut self, f: impl FnOnce(&mut Photo), cx: &mut Context<Self>) {
        f(&mut self.photo);
        cx.notify();
    }

    fn out_dir(&mut self) -> &mut Option<PathBuf> {
        &mut self.out_dir
    }
}

fn format_label(f: &str) -> String {
    match f {
        "jpg" => "JPEG".into(),
        "webp" => "WebP".into(),
        "jxl" => "JPEG XL".into(),
        other => other.to_uppercase(),
    }
}

impl Render for PhotoForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let o = self.photo.clone();
        let format = o.format.as_str();
        let formats = PHOTO_FORMATS.iter().map(|f| (f.to_string(), format_label(f))).collect();
        let note = match format {
            "jpg" => tr("Меньше всего места для фотографий. Прозрачности нет."),
            "png" | "tiff" => tr("Без потерь: файл больше, прозрачность сохраняется."),
            "webp" => tr("Меньше JPEG, прозрачность сохраняется. Открывается почти везде."),
            "avif" => tr("Намного меньше JPEG, прозрачность сохраняется. Сохраняется дольше."),
            "jxl" if self.ffmpeg => tr("Меньше JPEG, прозрачность сохраняется. Открывают не все программы."),
            "jxl" => tr("Без потерь. Для сжатия с потерями установите ffmpeg: Настройки → Конвертация."),
            "bmp" => tr("Без сжатия: файл большой."),
            _ => tr("Значок: не больше 256 точек по длинной стороне."),
        };
        v_flex()
            .gap_2()
            .child(chips("ph-format", tr("Формат").into(), formats, &o.format, |o, v| o.format = v, cx))
            .child(
                h_flex()
                    .gap_1()
                    .child(div().w(crate::ui::s(130.)).flex_shrink_0())
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(note)),
            )
            .when(matches!(format, "jpg" | "webp" | "avif") || format == "jxl" && self.ffmpeg, |d| {
                let exact = matches!(format, "webp" | "jxl");
                d.child(chips(
                    "ph-quality",
                    tr("Качество").into(),
                    exact
                        .then(|| ((true, o.quality), tr("Без потерь").into()))
                        .into_iter()
                        .chain([
                            ((false, 95u8), tr("Почти без потерь (95)").into()),
                            ((false, 85), tr("Хорошее (85)").into()),
                            ((false, 75), tr("Среднее (75)").into()),
                            ((false, 60), tr("Компактное (60)").into()),
                        ])
                        .collect(),
                    &(exact && o.lossless, o.quality),
                    |o, (lossless, quality)| (o.lossless, o.quality) = (lossless, quality),
                    cx,
                ))
            })
            .when(format == "png", |d| {
                d.child(chips(
                    "ph-packing",
                    tr("Скорость").into(),
                    vec![
                        ("fast".to_string(), tr("Быстрее (файл больше)").into()),
                        ("medium".to_string(), tr("Средняя").into()),
                        ("best".to_string(), tr("Медленнее (файл меньше)").into()),
                    ],
                    &o.packing,
                    |o, v| o.packing = v,
                    cx,
                ))
            })
            .when(format != "ico", |d| {
                d.child(chips(
                    "ph-side",
                    tr("Длинная сторона").into(),
                    [0u32, 3840, 2560, 1920, 1280, 800]
                        .into_iter()
                        .map(|s| (s, if s == 0 { tr("Исходная").to_string() } else { s.to_string() }))
                        .collect(),
                    &o.side,
                    |o, v| o.side = v,
                    cx,
                ))
            })
            .child(chips(
                "ph-turn",
                tr("Повернуть").into(),
                vec![
                    (0u16, tr("Нет").into()),
                    (90, tr("Вправо на 90°").into()),
                    (270, tr("Влево на 90°").into()),
                    (180, "180°".into()),
                ],
                &o.turn,
                |o, v| o.turn = v,
                cx,
            ))
            .child(chips(
                "ph-gray",
                tr("Цвет").into(),
                vec![(false, tr("Цветное").into()), (true, tr("Чёрно-белое").into())],
                &o.gray,
                |o, v| o.gray = v,
                cx,
            ))
            .when(format == "jpg", |d| {
                d.child(chips(
                    "ph-back",
                    tr("Фон").into(),
                    vec![(false, tr("Белый").into()), (true, tr("Чёрный").into())],
                    &o.black,
                    |o, v| o.black = v,
                    cx,
                ))
            })
            .when(o.takes_exif(), |d| {
                d.child(check_row(
                    "ph-exif",
                    tr("Сохранить дату, камеру и место съёмки (EXIF)"),
                    o.exif,
                    |o| o.exif = !o.exif,
                    cx,
                ))
            })
            .child(folder_row(&self.out_dir, cx))
    }
}

/// Opens the dialog for `files` (all pictures) of `pane`.
pub fn open(files: Vec<PathBuf>, pane: WeakEntity<FilePane>, window: &mut Window, cx: &mut App) {
    let cfg = crate::settings::General::get(cx).convert;
    let ffmpeg = crate::convert::ffmpeg_path(&cfg).is_some();
    let mut photo = cfg.photo;
    photo.normalize();
    let form = cx.new(|_| PhotoForm { photo, out_dir: None, ffmpeg });
    let count = files.len();
    window.open_centered(cx, move |dialog, _, _| {
        let (form_go, files_go, pane_go) = (form.clone(), files.clone(), pane.clone());
        dialog
            .title(if count == 1 { tr("Конвертировать").to_string() } else { trf("Конвертировать файлы: {}", &[&count]) })
            .w(crate::ui::s(840.))
            .child(form.clone())
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("ph-cancel").small().label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ph-go").small().primary().label(tr("Конвертировать")).on_click(move |_, window, cx| {
                        let PhotoForm { photo, out_dir, .. } = form_go.read(cx);
                        let (photo, out_dir) = (photo.clone(), out_dir.clone());
                        let mut g = crate::settings::General::get(cx);
                        g.convert.photo = photo.clone();
                        crate::settings::set_general(g, cx);
                        window.close_dialog(cx);
                        let (files, pane) = (files_go.clone(), pane_go.clone());
                        // Deferred for the same reason as in `convert_ui`.
                        window.defer(cx, move |window, cx| {
                            let _ = pane.update(cx, |p, cx| p.convert_with(files, Plan::Photo(photo), out_dir, window, cx));
                        });
                    })),
            )
    });
}
