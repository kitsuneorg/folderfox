//! Rule-based Folder Organizer UI with safe Dry-Run preview and Apply.

use crate::ui::{CenteredDialog as _, ResizableSpec};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{Datelike as _, Local};
use folderfox_core::organize::{self, Action, Condition, FileFact, PlannedStep, Rule, StepKind};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::{fs, ops};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct RulesStore {
    rules: Vec<Rule>,
}

fn rules_file() -> Option<PathBuf> {
    crate::util::config_dir().map(|d| d.join("organizer.json"))
}

fn load_rules() -> RulesStore {
    rules_file()
        .map(|f| crate::util::load_json_resilient(&f))
        .unwrap_or_default()
}

fn save_rules(s: &RulesStore) {
    if let Some(f) = rules_file() {
        let _ = crate::util::write_json_atomic(&f, s, false);
    }
}

/// Builds an embeddable folder organizer view for `dir`.
pub fn open_view(
    dir: PathBuf,
    on_close: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<OrganizerModal> {
    cx.new(|cx| OrganizerModal::new(dir, on_close, window, cx))
}

#[allow(dead_code)]
pub fn open(dir: PathBuf, window: &mut Window, cx: &mut App) {
    let view = open_view(dir, None, window, cx);
    window.open_resizable_centered(cx, ResizableSpec::design(680., 560., 460., 340.), move |dialog, _, _| {
        dialog
            .title(tr("Автоорганизатор папки (правила)"))
            .child(view.clone())
    });
}

pub struct OrganizerModal {
    dir: PathBuf,
    store: RulesStore,
    ext_input: Entity<InputState>,
    dest_input: Entity<InputState>,
    preview: Vec<PlannedStep>,
    status: Option<String>,
    applying: bool,
    /// The dry-run scan runs on a background thread.
    planning: bool,
    on_close: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
}

impl OrganizerModal {
    fn new(
        dir: PathBuf,
        on_close: Option<std::rc::Rc<dyn Fn(&mut Window, &mut App)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ext_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Расширения через запятую (напр. jpg, png, webp)"))
        });
        let dest_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Папка назначения (напр. Изображения/{year})"))
        });
        Self {
            dir,
            store: load_rules(),
            ext_input,
            dest_input,
            preview: Vec::new(),
            status: None,
            applying: false,
            planning: false,
            on_close,
        }
    }

    fn run_dry_run(&mut self, cx: &mut Context<Self>) {
        if self.planning || self.applying {
            return;
        }
        if organize::is_protected_dir(&self.dir) {
            self.status = Some(tr("Системные папки защищены от автоорганизации").into());
            self.preview.clear();
            return;
        }
        let matching_rules: Vec<Rule> = self
            .store
            .rules
            .iter()
            .filter(|r| crate::util::path_eq(&r.folder, &self.dir))
            .cloned()
            .collect();
        self.planning = true;
        self.preview.clear();
        self.status = Some(tr("Сканирование папки…").into());
        let dir = self.dir.clone();
        cx.spawn(async move |this, cx| {
            // Listing a big or slow folder must not block the UI thread.
            let plan = cx
                .background_executor()
                .spawn(async move {
                    let facts = collect_facts(&dir);
                    organize::build_plan(&matching_rules, &facts, SystemTime::now(), |p| p.exists())
                })
                .await;
            this.update(cx, |this, cx| {
                this.planning = false;
                this.status = Some(trf("Запланировано шагов: {}", &[&plan.len()]));
                this.preview = plan;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn apply_plan(&mut self, cx: &mut Context<Self>) {
        if self.applying || self.planning {
            return;
        }
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut trash: Vec<PathBuf> = Vec::new();
        for step in std::mem::take(&mut self.preview) {
            match step.kind {
                StepKind::Move(dst) | StepKind::Rename(dst) => moves.push((step.src, dst)),
                StepKind::Trash => trash.push(step.src),
            }
        }
        if moves.is_empty() && trash.is_empty() {
            return;
        }
        self.applying = true;
        self.status = Some(tr("Применение…").into());
        cx.spawn(async move |this, cx| {
            let mut tally = cx.background_executor().spawn(async move { apply_moves(&moves) }).await;
            // One delete job for all items (not one job per file).
            let count = trash.len();
            let rx = this
                .update(cx, |_, _| (count > 0).then(|| ops::run(ops::FileOp::Recycle, trash, None)))
                .ok()
                .flatten();
            if let Some(rx) = rx {
                match rx.await {
                    Ok(Ok(())) => tally.applied += count,
                    _ => tally.errors += count,
                }
            }
            this.update(cx, |this, cx| {
                this.applying = false;
                this.status = Some(tally.status_line());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Outcome counters of an Apply run.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    applied: usize,
    errors: usize,
    /// Destination appeared after the preview (or is otherwise taken): step skipped.
    conflicts: usize,
}

impl Tally {
    fn status_line(&self) -> String {
        let mut line = trf("Выполнено: {}, ошибок: {}", &[&self.applied, &self.errors]);
        if self.conflicts > 0 {
            line.push_str(&trf(
                "; пропущено (файл уже существует): {}",
                &[&self.conflicts],
            ));
        }
        line
    }
}

/// Executes planned moves/renames without ever replacing an existing file.
/// The plan may be stale, so the destination is re-validated and moved with
/// a no-replace rename; failures of every kind are counted.
fn apply_moves(steps: &[(PathBuf, PathBuf)]) -> Tally {
    let mut t = Tally::default();
    for (src, dst) in steps {
        if !organize::is_safe_destination(dst) {
            t.errors += 1;
            continue;
        }
        if let Some(p) = dst.parent()
            && std::fs::create_dir_all(p).is_err()
        {
            t.errors += 1;
            continue;
        }
        match folderfox_core::fsmove::rename_no_replace(src, dst) {
            Ok(()) => t.applied += 1,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => t.conflicts += 1,
            Err(e) if folderfox_core::fsmove::is_cross_device(&e) => {
                match crate::ops::move_across(src, dst) {
                    Ok(()) => t.applied += 1,
                    Err(_) if std::fs::symlink_metadata(dst).is_ok() => t.conflicts += 1,
                    Err(_) => t.errors += 1,
                }
            }
            Err(_) => t.errors += 1,
        }
    }
    t
}

fn collect_facts(dir: &Path) -> Vec<FileFact> {
    let Ok(entries) = fs::list_dir(dir) else {
        return Vec::new();
    };
    let now_dt = Local::now();
    entries
        .into_iter()
        .map(|e| {
            let (year, month) = e
                .modified
                .map(|t| {
                    let dt: chrono::DateTime<Local> = t.into();
                    (dt.year(), dt.month())
                })
                .unwrap_or((now_dt.year(), now_dt.month()));
            FileFact {
                path: e.full().cloned().unwrap_or_else(|| dir.join(&e.name)),
                name: e.name,
                ext: e.ext,
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
                year,
                month,
            }
        })
        .collect()
}

impl Render for OrganizerModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let dir_rules: Vec<(usize, Rule)> = self
            .store
            .rules
            .iter()
            .enumerate()
            .filter(|(_, r)| crate::util::path_eq(&r.folder, &self.dir))
            .map(|(i, r)| (i, r.clone()))
            .collect();

        let mut rules_box = v_flex()
            .gap_1()
            .flex_1()
            .min_h_0()
            .id("org-rules")
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2();

        if dir_rules.is_empty() {
            rules_box = rules_box.child(div().text_xs().text_color(muted).child(tr("Для этой папки пока нет правил")));
        } else {
            for (idx, r) in dir_rules {
                rules_box = rules_box.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().flex_1().text_sm().child(r.name))
                        .child(
                            crate::ui::icon_close_btn(("org-del", idx), tr("Удалить правило")).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if idx < this.store.rules.len() {
                                        this.store.rules.remove(idx);
                                        this.preview.clear();
                                        this.status = None;
                                        save_rules(&this.store);
                                        cx.notify();
                                    }
                                },
                            )),
                        ),
                );
            }
        }

        let mut preview_box = v_flex()
            .id("org-preview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .border_1()
            .border_color(border)
            .rounded_md()
            .p_2()
            .gap_1();
        for step in self.preview.iter().take(100) {
            let desc = match &step.kind {
                StepKind::Move(dst) | StepKind::Rename(dst) => {
                    format!("{} → {}", fs::display_name(&step.src), dst.display())
                }
                StepKind::Trash => trf("{} → Корзина", &[&fs::display_name(&step.src)]),
            };
            preview_box = preview_box.child(div().text_xs().truncate().child(desc));
        }

        v_flex()
            .size_full()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(div().text_xs().text_color(muted).child(trf("Папка: {}", &[&self.dir.display()])))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.ext_input).small()))
                    .child(div().flex_1().child(Input::new(&self.dest_input).small()))
                    .child(
                        Button::new("org-add")
                            .small()
                            .label(tr("Добавить правило"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let exts: Vec<String> = this
                                    .ext_input
                                    .read(cx)
                                    .value()
                                    .split([',', ';', ' '])
                                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                let dest = this.dest_input.read(cx).value().trim().to_string();
                                if exts.is_empty() || dest.is_empty() {
                                    return;
                                }
                                let id = format!("r-{}", this.store.rules.len() + 1);
                                let name = format!("{} → {dest}", exts.join(", "));
                                this.store.rules.push(Rule {
                                    id,
                                    name,
                                    enabled: true,
                                    folder: this.dir.clone(),
                                    auto_watch: false,
                                    conditions: vec![Condition::ExtIn(exts)],
                                    action: Action::MoveTo(dest),
                                });
                                this.preview.clear();
                                this.status = None;
                                save_rules(&this.store);
                                cx.notify();
                            })),
                    ),
            )
            .child(rules_box)
            .child(preview_box)
            .when_some(self.status.clone(), |d, st| {
                d.child(div().text_xs().text_color(muted).child(st))
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("org-dry")
                            .small()
                            .label(tr("Предпросмотр (Dry-run)"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.run_dry_run(cx);
                            })),
                    )
                    .child(
                        Button::new("org-apply")
                            .small()
                            .primary()
                            .disabled(self.preview.is_empty() || self.applying || self.planning)
                            .label(tr("Применить"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_plan(cx);
                                cx.notify();
                            })),
                    )
                    .child({
                        let close_cb = self.on_close.clone();
                        Button::new("org-close")
                            .small()
                            .label(tr("Закрыть"))
                            .on_click(move |_, window, cx| {
                                if let Some(cb) = &close_cb {
                                    cb(window, cx);
                                } else {
                                    window.close_dialog(cx);
                                }
                            })
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `super::*` would pull in gpui's `test` attribute.
    use super::{Tally, apply_moves};
    use std::path::PathBuf;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("folderfox-org-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn stale_plan_never_replaces_new_file() {
        let d = tmp("stale");
        std::fs::write(d.join("a.jpg"), "new").unwrap();
        std::fs::create_dir(d.join("Img")).unwrap();
        // File appeared at the destination after the dry-run.
        std::fs::write(d.join("Img/a.jpg"), "precious").unwrap();
        let t = apply_moves(&[(d.join("a.jpg"), d.join("Img/a.jpg"))]);
        assert_eq!(t, Tally { applied: 0, errors: 0, conflicts: 1 });
        assert_eq!(std::fs::read_to_string(d.join("Img/a.jpg")).unwrap(), "precious");
        assert_eq!(std::fs::read_to_string(d.join("a.jpg")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn moves_create_dirs_and_count_errors() {
        let d = tmp("count");
        std::fs::write(d.join("a.jpg"), "a").unwrap();
        std::fs::write(d.join("blocker"), "file").unwrap();
        let t = apply_moves(&[
            (d.join("a.jpg"), d.join("Img/2026/a.jpg")),
            // Source vanished: rename error.
            (d.join("gone.jpg"), d.join("Img/gone.jpg")),
            // Parent "directory" is a regular file: create_dir_all error.
            (d.join("a.jpg"), d.join("blocker/x/a.jpg")),
            // `..` in the destination is rejected.
            (d.join("a.jpg"), d.join("Img/../escape.jpg")),
        ]);
        assert_eq!(t, Tally { applied: 1, errors: 3, conflicts: 0 });
        assert!(d.join("Img/2026/a.jpg").exists());
        assert!(!d.join("escape.jpg").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
