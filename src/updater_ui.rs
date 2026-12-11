//! Controls for updates, shown on the settings pages "System" and "About", and
//! the note in the status bar once a new version is there.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{App, Div, ParentElement as _, Styled as _, div};

use crate::i18n::{tr, trf};
use crate::updater::{self, Offer};

fn open_release() {
    let _ = crate::ops::open(std::path::Path::new(&format!("{}/releases/latest", crate::about::REPO)));
}

/// The button that does what the offer says.
fn act(id: &'static str, label: String, offer: Offer) -> Button {
    Button::new(id).primary().label(label).on_click(move |_, window, cx| match &offer {
        Offer::Ready(_) => {
            if let Err(e) = updater::restart(cx) {
                window.push_notification(crate::i18n::say(&e), cx);
            }
        }
        Offer::Page(_) => open_release(),
    })
}

/// "Check for updates", how far the download is, and "Restart".
pub fn controls(cx: &App) -> Div {
    let progress = updater::progress();
    let note = match progress {
        Some((_, 0)) => Some(tr("Проверка обновлений…").to_string()),
        Some((done, total)) => Some(trf(
            "Загрузка обновления: {} из {}",
            &[&crate::fs::format_size(done.min(total)), &crate::fs::format_size(total)],
        )),
        None => updater::status_notice(),
    };
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("check-updates-now")
                        .small()
                        .disabled(progress.is_some())
                        .label(tr("Проверить обновления"))
                        .on_click(|_, _, cx| updater::check(true, cx)),
                )
                .when_some(updater::offer().filter(|_| progress.is_none()), |d, offer| {
                    let label = match &offer {
                        Offer::Ready(v) => trf("Перезапустить и обновить до v{}", &[v]),
                        Offer::Page(v) => trf("Скачать v{}", &[v]),
                    };
                    d.child(act("update-act", label, offer).small())
                }),
        )
        .when_some(note, |d, note| d.child(div().text_xs().text_color(cx.theme().muted_foreground).child(note)))
}

/// For the status bar; nothing while there is no new version.
pub fn badge() -> Option<Button> {
    let offer = updater::offer()?;
    let (label, tip) = match &offer {
        Offer::Ready(v) => (trf("Обновление v{} готово", &[v]), tr("Перезапустить и обновить")),
        Offer::Page(v) => (trf("Доступна v{}", &[v]), tr("Открыть страницу загрузки")),
    };
    Some(act("status-update", label, offer).xsmall().tooltip(tip))
}
