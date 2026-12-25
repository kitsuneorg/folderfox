//! Startup onboarding: version bookkeeping, changelog highlights and the
//! Windows default-file-manager opt-in prompt.

#[cfg(not(test))]
use super::*;

#[cfg(not(test))]
impl Workspace {
    /// Runs once after the first window of a normal run has painted: records
    /// the installed version, offers the changelog after an upgrade, and on
    /// Windows offers the default file manager opt-in on a brand-new profile.
    pub(super) fn run_startup_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if startup_onboarding_suppressed() {
            return;
        }
        let current = env!("CARGO_PKG_VERSION");
        let mut general = crate::settings::General::get(cx);
        let mut persist = false;
        let mut show_whats_new = false;
        if general.last_seen_version != current {
            show_whats_new = should_show_whats_new(
                &general.last_seen_version,
                current,
                general.show_whats_new,
                general.had_existing_config,
            );
            general.last_seen_version = current.to_string();
            persist = true;
        }
        let is_default = cfg!(windows) && crate::defaultfm::is_default();
        let prompt_fm = should_prompt_default_fm(general.first_run_prompted, is_default, cfg!(windows));
        if prompt_fm {
            general.first_run_prompted = true;
            persist = true;
        }
        if persist {
            crate::settings::set_general(general, cx);
        }
        if show_whats_new {
            open_whats_new_dialog(window, cx);
        }
        #[cfg(windows)]
        if prompt_fm {
            open_default_fm_prompt(window, cx);
        }
        #[cfg(not(windows))]
        let _ = prompt_fm;
    }
}

#[cfg(not(test))]
fn open_whats_new_dialog(window: &mut Window, cx: &mut App) {
    let section = changelog_for_language();
    window.open_centered(cx, move |dialog, _, cx| {
        let primary = cx.theme().primary;
        let mut body = v_flex().gap_2().w_full();
        if let Some((heading, bullets)) = &section {
            body = body.child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(primary)
                    .child(heading.clone()),
            );
            if !bullets.is_empty() {
                let mut list = v_flex()
                    .id("whats-new-list")
                    .gap_2()
                    .max_h(crate::ui::s(420.))
                    .overflow_y_scroll();
                for bullet in bullets {
                    list = list.child(
                        h_flex()
                            .items_start()
                            .gap_2()
                            .child(div().flex_shrink_0().text_sm().text_color(primary).child("•"))
                            .child(div().flex_1().min_w_0().text_sm().child(bullet.clone())),
                    );
                }
                body = body.child(list);
            }
        } else {
            body = body.child(div().text_sm().child(env!("CARGO_PKG_VERSION")));
        }
        dialog
            .title(tr("Что нового в FolderFox"))
            .w(crate::ui::s(620.))
            .on_ok(|_, _, _| true)
            .child(body)
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("whats-new-close")
                        .small()
                        .label(tr("Закрыть"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

#[cfg(all(windows, not(test)))]
fn open_default_fm_prompt(window: &mut Window, cx: &mut App) {
    window.open_centered(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        dialog
            .title(tr("Открывать папки в FolderFox?"))
            .w(crate::ui::s(520.))
            .on_ok(|_, _, _| false)
            .child(
                v_flex().gap_3().child(
                    div().text_sm().text_color(muted).child(tr(
                        "Если нажать «Да», FolderFox станет программой по умолчанию для папок. Это можно в любой момент изменить в «Настройки → Система».",
                    )),
                ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("default-fm-later")
                            .small()
                            .ghost()
                            .label(tr("Не сейчас"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("default-fm-yes")
                            .small()
                            .primary()
                            .label(tr("Да, сделать основным"))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                window
                                    .spawn(cx, async move |cx| {
                                        let res = cx.background_spawn(async { crate::defaultfm::set() }).await;
                                        if let Err(e) = res {
                                            let _ = cx.update(|window, cx| {
                                                window.push_notification(
                                                    trf("Не получилось: {}", &[&crate::i18n::say(&e)]),
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                    .detach();
                            }),
                    ),
            )
    });
}

/// Parses `major.minor.patch`, tolerating a leading `v` and a `-pre` /
/// `+build` suffix. Anything else is `None`.
pub(crate) fn parse_semver(version: &str) -> Option<(u32, u32, u32)> {
    let version = version.trim();
    let version = version.strip_prefix('v').or_else(|| version.strip_prefix('V')).unwrap_or(version);
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether an upgrade from `last_seen` to `current` should show the
/// "What's new" dialog. A brand-new install has an empty `last_seen` and no
/// existing config, so it records its version quietly; a profile that predates
/// `last_seen_version` (existing config files) gets the changelog once. A
/// downgrade or same version never triggers it.
pub(crate) fn should_show_whats_new(
    last_seen: &str,
    current: &str,
    enabled: bool,
    had_existing_config: bool,
) -> bool {
    if !enabled {
        return false;
    }
    if last_seen.is_empty() {
        return had_existing_config;
    }
    match (parse_semver(last_seen), parse_semver(current)) {
        (Some(last), Some(current)) => current > last,
        _ => false,
    }
}

/// Whether a first-run Windows profile should be offered FolderFox as the
/// default file manager. Existing users are marked prompted during migration.
pub(crate) fn should_prompt_default_fm(first_run_prompted: bool, is_default: bool, is_windows: bool) -> bool {
    is_windows && !is_default && !first_run_prompted
}

fn strip_inline_markdown(text: &str) -> String {
    text.replace("**", "").replace("__", "").replace('`', "").trim().to_string()
}

/// The newest release heading and up to 12 bullet items from a changelog.
pub(crate) fn latest_changelog_section(markdown: &str) -> Option<(String, Vec<String>)> {
    const MAX_BULLETS: usize = 12;
    let mut heading: Option<String> = None;
    let mut bullets: Vec<String> = Vec::new();
    for line in markdown.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("## ") {
            if heading.is_some() {
                break;
            }
            let heading_text = strip_inline_markdown(rest);
            if !heading_text.is_empty() {
                heading = Some(heading_text);
            }
            continue;
        }
        if heading.is_none() {
            continue;
        }
        if let Some(item) = line.strip_prefix("- ") {
            let item = strip_inline_markdown(item);
            if !item.is_empty() {
                bullets.push(item);
                if bullets.len() >= MAX_BULLETS {
                    break;
                }
            }
        }
    }
    heading.map(|h| (h, bullets))
}

#[cfg_attr(test, allow(dead_code))]
fn changelog_for_language() -> Option<(String, Vec<String>)> {
    let markdown = if crate::i18n::language() == 0 {
        include_str!("../CHANGELOG.ru.md")
    } else {
        include_str!("../CHANGELOG.md")
    };
    latest_changelog_section(markdown)
}

#[cfg(not(test))]
fn startup_onboarding_suppressed() -> bool {
    if std::env::args_os().any(|arg| arg == "--test-data") {
        return true;
    }
    #[cfg(feature = "dev")]
    if crate::devdata::start_dir().is_some() {
        return true;
    }
    false
}
