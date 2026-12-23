//! Custom display aliases for sidebar places, pinned folders, drives, and
//! network shares — stored in `<config>/FolderFox/place_names.json` without ever
//! renaming the real folder or volume on disk.

use crate::ui::CenteredDialog as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::i18n::{tr, trf};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PlaceNames {
    #[serde(default)]
    pub map: BTreeMap<String, String>,
}

impl Global for PlaceNames {}

fn file_path() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("place_names.json"))
}

pub fn normalize_key(path: &Path) -> String {
    let raw = path.to_string_lossy().to_string();
    let trimmed = if raw.len() > 3 {
        raw.trim_end_matches(['\\', '/']).to_string()
    } else {
        raw
    };
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

pub fn init(cx: &mut App) {
    let saved: PlaceNames = file_path()
        .map(|p| crate::util::load_json_resilient(&p))
        .unwrap_or_default();
    cx.set_global(saved);
}

/// Returns the custom alias for `path` if configured, otherwise `fallback`.
pub fn display_or(path: &Path, fallback: impl Into<String>, cx: &App) -> String {
    let key = normalize_key(path);
    if let Some(store) = cx.try_global::<PlaceNames>()
        && let Some(alias) = store.map.get(&key)
        && !alias.trim().is_empty()
    {
        return alias.clone();
    }
    fallback.into()
}

pub fn get_alias(path: &Path, cx: &App) -> Option<String> {
    let key = normalize_key(path);
    cx.try_global::<PlaceNames>()
        .and_then(|s| s.map.get(&key).cloned())
}

/// Trimmed alias, or `None` when blank (restores the automatic label).
fn cleaned_alias(raw: &str) -> Option<String> {
    let val = raw.trim();
    (!val.is_empty()).then(|| val.to_string())
}

/// Sets (or clears when `None`/empty) the custom display alias for `path`.
pub fn set(path: &Path, alias: Option<String>, cx: &mut App) {
    let key = normalize_key(path);
    let mut store = cx.try_global::<PlaceNames>().cloned().unwrap_or_default();
    match alias.as_deref().and_then(cleaned_alias) {
        Some(clean) => {
            store.map.insert(key, clean);
        }
        None => {
            store.map.remove(&key);
        }
    }
    if let Some(p) = file_path() {
        let _ = crate::util::write_json_atomic(&p, &store, false);
    }
    cx.set_global(store);
    cx.refresh_windows();
}

/// Opens a compact dialog to rename the display alias of a sidebar/drive item
/// without touching the underlying folder on disk.
pub fn open_rename_dialog(
    path: PathBuf,
    default_label: String,
    window: &mut Window,
    cx: &mut App,
) {
    let current = get_alias(&path, cx).unwrap_or_else(|| default_label.clone());
    let has_alias = get_alias(&path, cx).is_some();
    let input = cx.new(|cx| {
        let mut s = InputState::new(window, cx).placeholder(default_label.clone());
        s.set_value(current, window, cx);
        s.focus(window, cx);
        s
    });
    let path_display = path.to_string_lossy().into_owned();
    window.open_centered(cx, move |dialog, _, cx| {
        let muted = cx.theme().muted_foreground;
        let (p_save, in_save) = (path.clone(), input.clone());
        let (p_enter, in_enter) = (path.clone(), input.clone());
        let (p_dialog, in_dialog) = (path.clone(), input.clone());
        let p_reset = path.clone();
        dialog
            .title(tr("Псевдоним отображения"))
            .w(crate::ui::s(440.))
            .on_ok(move |_, window, cx| {
                let val = in_dialog.read(cx).value().to_string();
                set(&p_dialog, Some(val), cx);
                window.close_dialog(cx);
                false
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(trf("Путь: {}", &[&path_display])),
                    )
                    .child(
                        div()
                            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "enter" {
                                    let val = in_enter.read(cx).value().to_string();
                                    set(&p_enter, Some(val), cx);
                                    window.close_dialog(cx);
                                    cx.stop_propagation();
                                }
                            })
                            .child(Input::new(&input)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(tr("Меняет только имя в боковой панели и на главной; сама папка на диске не переименовывается.")),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(if has_alias {
                        Button::new("alias-reset")
                            .small()
                            .ghost()
                            .label(tr("Сбросить"))
                            .on_click(move |_, window, cx| {
                                set(&p_reset, None, cx);
                                window.close_dialog(cx);
                            })
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Button::new("alias-cancel").small().label(tr("Отмена")).on_click(
                                |_, window, cx| window.close_dialog(cx),
                            ))
                            .child(
                                Button::new("alias-save")
                                    .small()
                                    .primary()
                                    .label(tr("Сохранить"))
                                    .on_click(move |_, window, cx| {
                                        let val = in_save.read(cx).value().to_string();
                                        set(&p_save, Some(val), cx);
                                        window.close_dialog(cx);
                                    }),
                            ),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::{cleaned_alias, normalize_key};
    use std::path::Path;

    #[test]
    fn dialog_enter_clears_blank_and_trims_alias() {
        assert_eq!(cleaned_alias("  "), None);
        assert_eq!(cleaned_alias("  My Folder  "), Some("My Folder".to_string()));
    }

    #[test]
    fn normalize_key_handles_slashes_and_case() {
        let a = normalize_key(Path::new("D:\\Work\\Projects\\"));
        let b = normalize_key(Path::new("D:\\Work\\Projects"));
        assert_eq!(a, b);
        if cfg!(windows) {
            assert_eq!(normalize_key(Path::new("d:\\work\\projects")), b);
        }
    }
}
