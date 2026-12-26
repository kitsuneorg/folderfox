//! Non-view `FilePane` helpers: git status/branch parser, recursive dir size,
//! batch rename dialog/planner, and size/date/group filter models.

use super::*;

/// Formats a `## branch...origin/branch [ahead N, behind M]` porcelain header
/// into a compact status-bar label like `dev ↑2 ↓1`.
pub(super) fn parse_git_branch_header(header: &str) -> Option<String> {
    let rest = header.strip_prefix("## ")?.trim();
    if rest.is_empty() {
        return None;
    }
    if let Some(name) = rest.strip_prefix("No commits yet on ").or_else(|| rest.strip_prefix("Initial commit on ")) {
        return Some(name.trim().to_string());
    }
    let (head_part, bracket) = match rest.split_once(" [") {
        Some((l, r)) => (l, Some(r.trim_end_matches(']'))),
        None => (rest, None),
    };
    let branch = head_part.split("...").next().unwrap_or(head_part).trim();
    if branch.is_empty() {
        return None;
    }
    let mut out = branch.to_string();
    if let Some(info) = bracket {
        for part in info.split(',') {
            let p = part.trim();
            if let Some(n) = p.strip_prefix("ahead ") {
                out.push_str(&format!(" ↑{}", n.trim()));
            } else if let Some(n) = p.strip_prefix("behind ") {
                out.push_str(&format!(" ↓{}", n.trim()));
            }
        }
    }
    Some(out)
}

/// Git status letters for the entries of a folder inside a repository, plus a
/// short branch summary (`dev ↑1`) parsed from the same single `git status` call.
pub(super) fn git_status_and_branch(dir: &std::path::Path) -> (HashMap<String, char>, Option<String>) {
    let mut out = HashMap::new();
    let mut branch = None;
    // Only inside a work tree: look for .git up the tree first (cheap).
    if !dir.ancestors().any(|a| a.join(".git").exists()) {
        return (out, None);
    }
    // Automatic query: skip repos whose local config can run programs, unless trusted.
    if !crate::gitcmd::auto_query_allowed(dir) {
        return (out, None);
    }
    let run = |args: &[&str]| {
        // Hardened helper never touches `.git/index.lock` (GIT_OPTIONAL_LOCKS=0).
        let mut cmd = crate::gitcmd::git(dir);
        cmd.args(args);
        cmd.output().ok().filter(|o| o.status.success()).map(|o| o.stdout)
    };
    let Some(prefix) = run(&["rev-parse", "--show-prefix"]) else { return (out, None) };
    let prefix = String::from_utf8_lossy(&prefix).trim_end_matches(['\r', '\n']).to_string();
    // "matching" lists an ignored folder itself, not everything inside it.
    let Some(status) = run(&[
        "status",
        "--porcelain=v1",
        "-b",
        "-z",
        "--untracked-files=all",
        "--ignored=matching",
        crate::gitcmd::IGNORE_SUBMODULES,
        "--",
        ".",
    ]) else {
        return (out, None);
    };
    let rank = |c: char| match c {
        '!' => -1,
        'U' => 5,
        'D' => 4,
        'M' => 3,
        'A' => 2,
        'R' => 2,
        '?' => 1,
        _ => 0,
    };
    let mut fields = status.split(|b| *b == 0);
    while let Some(f) = fields.next() {
        if f.starts_with(b"## ") {
            branch = parse_git_branch_header(&String::from_utf8_lossy(f));
            continue;
        }
        if f.len() < 4 {
            continue;
        }
        let (x, y) = (f[0] as char, f[1] as char);
        let path = String::from_utf8_lossy(&f[3..]).to_string();
        if x == 'R' || x == 'C' {
            fields.next(); // the old name of a rename
        }
        let code = if x == '?' || x == '!' { x } else if y != ' ' { y } else { x };
        let Some(rest) = path.strip_prefix(&prefix) else { continue };
        // Something ignored deeper inside does not make the folder ignored.
        if code == '!' && rest.trim_end_matches('/').contains('/') {
            continue;
        }
        let name = rest.split('/').next().unwrap_or(rest).to_string();
        let slot = out.entry(name).or_insert(code);
        if rank(code) > rank(*slot) {
            *slot = code;
        }
    }
    (out, branch)
}

#[cfg(test)]
pub(super) fn git_status(dir: &std::path::Path) -> HashMap<String, char> {
    git_status_and_branch(dir).0
}

/// Sets the flag when dropped (stops a background job).
pub(super) struct StopOnDrop(pub(super) std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What a batch rename did.
#[derive(Debug, Default)]
pub(super) struct RenameOutcome {
    /// All actual moves, including fallback names, for undo and tag remapping.
    pub done: Vec<(PathBuf, PathBuf)>,
    /// A staging failure aborts the batch. Rollback may still leave moves.
    pub error: Option<String>,
    /// Items left without their new name.
    pub failed: usize,
    /// Failed items whose old name was taken meanwhile: where each is now.
    pub kept_as: Vec<PathBuf>,
}

/// Renames in two passes through temporary names, so swaps (a↔b) work.
/// Never replaces an existing file: a new name taken meanwhile fails that
/// item, which goes back to its old name, or next to it under a free name
/// when an item of the batch took the old one (a half-done swap).
pub(super) fn run_batch_rename(todo: &[(PathBuf, String)]) -> RenameOutcome {
    use folderfox_core::fsmove::rename_no_replace;
    use std::collections::HashSet;
    let mut out = RenameOutcome::default();
    let mut reserved: HashSet<String> = HashSet::with_capacity(todo.len() * 2);
    for (path, new) in todo {
        reserved.insert(crate::util::path_key(path));
        reserved.insert(crate::util::path_key(&path.with_file_name(new)));
    }
    let targets: Vec<PathBuf> = todo.iter().map(|(p, _)| p.clone()).collect();
    let _watch_guard = crate::pane::suspend_watches_under(&targets);
    let pid = std::process::id();
    let mut seq = 0u64;
    let mut temps: Vec<(PathBuf, &PathBuf, &String)> = Vec::with_capacity(todo.len());
    for (path, new) in todo {
        let staged = loop {
            let tmp = path.with_file_name(format!(".folderfox-rename-{pid}-{seq}"));
            seq += 1;
            if reserved.contains(&crate::util::path_key(&tmp)) {
                continue;
            }
            match rename_no_replace(path, &tmp) {
                Ok(()) => break Ok(tmp),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => break Err(e),
            }
        };
        let tmp = match staged {
            Ok(t) => t,
            Err(e) => {
                out.error = Some(format!("{}: {e}", path.display()));
                for (tmp, orig, _) in temps {
                    if rename_no_replace(&tmp, orig).is_err() {
                        out.done.push((orig.clone(), tmp.clone()));
                        out.kept_as.push(tmp);
                    }
                }
                return out;
            }
        };
        temps.push((tmp, path, new));
    }
    for (tmp, orig, new) in temps {
        let target = orig.with_file_name(new);
        if rename_no_replace(&tmp, &target).is_ok() {
            out.done.push((orig.clone(), target));
            continue;
        }
        out.failed += 1;
        if rename_no_replace(&tmp, orig).is_ok() {
            continue;
        }
        let free = crate::ops::unique_sibling(orig);
        let kept = if rename_no_replace(&tmp, &free).is_ok() { free } else { tmp };
        out.done.push((orig.clone(), kept.clone()));
        out.kept_as.push(kept);
    }
    out
}

/// Everything that changes the batch rename preview. The cached plan below is
/// recomputed only when this key changes, never on ordinary render frames.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PlanKey {
    pattern: String,
    find: String,
    replace: String,
    example_0: String,
    example_1: String,
    example_mode: bool,
    regex: bool,
    case: u8,
}

#[derive(Debug)]
struct CachedRenamePlan {
    plan: Vec<(PathBuf, String)>,
    error: Option<String>,
    confidence: Option<Vec<bool>>,
}

#[derive(Default)]
struct RenamePlanCache {
    key: Option<PlanKey>,
    plan: Option<std::rc::Rc<CachedRenamePlan>>,
    #[cfg(test)]
    computes: usize,
}

impl RenamePlanCache {
    fn matches(&self, key: &PlanKey) -> bool {
        self.plan.is_some() && self.key.as_ref() == Some(key)
    }

    fn store(&mut self, key: PlanKey, value: CachedRenamePlan) -> std::rc::Rc<CachedRenamePlan> {
        #[cfg(test)]
        {
            self.computes += 1;
        }
        let plan = std::rc::Rc::new(value);
        self.key = Some(key);
        self.plan = Some(plan.clone());
        plan
    }

    fn current(&self) -> Option<std::rc::Rc<CachedRenamePlan>> {
        self.plan.clone()
    }
}

/// Batch rename (F2 with several items selected): a name pattern or a rename
/// by example, find and replace (optionally regex), case, with a live preview.
pub struct BatchRename {
    items: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    pattern: Entity<InputState>,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    example_0: Entity<InputState>,
    example_1: Entity<InputState>,
    /// True when renaming by example instead of a name template.
    example_mode: bool,
    regex: bool,
    /// 0 as is, 1 lower, 2 upper.
    case: u8,
    cache: RenamePlanCache,
    /// A background rename is running; ignore repeated Enter/click.
    busy: bool,
    pane: WeakEntity<FilePane>,
    _subs: Vec<Subscription>,
}

pub(super) fn build_rename_plan(
    items: &[(PathBuf, Option<std::time::SystemTime>)],
    pattern: &str,
    find: &str,
    replace: &str,
    regex: bool,
    case: u8,
) -> (Vec<(PathBuf, String)>, Option<String>) {
    static TOKEN_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\{(name|ext|parent|date|n(?::(\d+))?)\}").unwrap()
    });
    let re = if regex && !find.is_empty() {
        match regex::Regex::new(find) {
            Ok(re) => Some(re),
            Err(e) => return (Vec::new(), Some(format!("regex: {e}"))),
        }
    } else {
        None
    };
    let mut out = Vec::new();
    for (i, (path, modified)) in items.iter().enumerate() {
        let name = fs::display_name(path);
        let (stem, ext) = match name.rfind('.') {
            Some(k) if k > 0 && !path.is_dir() => (&name[..k], &name[k..]),
            _ => (&name[..], ""),
        };
        let mut new = TOKEN_RE
            .replace_all(pattern, |c: &regex::Captures| match &c[1] {
                "name" => stem.to_string(),
                "ext" => ext.to_string(),
                "parent" => path.parent().map(fs::display_name).unwrap_or_default(),
                "date" => modified
                    .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string())
                    .unwrap_or_default(),
                _ => {
                    let width = c
                        .get(2)
                        .and_then(|w| w.as_str().parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, 16);
                    format!("{:0width$}", i + 1)
                }
            })
            .into_owned();
        if !find.is_empty() {
            new = match &re {
                Some(re) => re.replace_all(&new, replace).into_owned(),
                None => new.replace(find, replace),
            };
        }
        new = match case {
            1 => new.to_lowercase(),
            2 => new.to_uppercase(),
            _ => new,
        };
        out.push((path.clone(), new));
    }
    let error = validate_rename_targets(&out);
    (out, error)
}

/// Checks a planned list of new names for empty/invalid names, duplicates in a
/// folder, and clashes with existing items that are not renamed in this batch.
fn validate_rename_targets(out: &[(PathBuf, String)]) -> Option<String> {
    let mut seen_by_dir: HashMap<Option<&Path>, HashSet<String>> = HashMap::new();
    let mut renamed_by_dir: HashMap<Option<&Path>, HashSet<String>> = HashMap::new();
    for (p, _) in out {
        renamed_by_dir
            .entry(p.parent())
            .or_default()
            .insert(crate::util::name_key(&fs::display_name(p)));
    }
    for (path, new) in out {
        if !valid_item_name(new) {
            return Some(trf("недопустимое имя: «{}»", &[&new]));
        }
        let dir = path.parent();
        let key = crate::util::name_key(new);
        if !seen_by_dir.entry(dir).or_default().insert(key.clone()) {
            return Some(trf("повторяется имя «{}»", &[&new]));
        }
        let target = path.with_file_name(new);
        let is_source = renamed_by_dir.get(&dir).is_some_and(|s| s.contains(&key));
        if !is_source && std::fs::symlink_metadata(&target).is_ok() {
            return Some(trf("«{}» уже существует", &[&new]));
        }
    }
    None
}

impl BatchRename {
    pub(super) fn new(
        items: Vec<(PathBuf, Option<std::time::SystemTime>)>,
        pane: WeakEntity<FilePane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pattern = cx.new(|cx| InputState::new(window, cx).default_value("{name}{ext}"));
        let find = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Найти")));
        let replace = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Заменить на")));
        let example_0 = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Новое имя")));
        let example_1 =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Второй пример (необязательно)")));
        let subs = [&pattern, &find, &replace, &example_0, &example_1]
            .into_iter()
            .map(|i| cx.subscribe(i, |_, _, _: &InputEvent, cx| cx.notify()))
            .collect();
        Self {
            items,
            pattern,
            find,
            replace,
            example_0,
            example_1,
            example_mode: false,
            regex: false,
            case: 0,
            cache: RenamePlanCache::default(),
            busy: false,
            pane,
            _subs: subs,
        }
    }

    fn plan_key(&self, cx: &App) -> PlanKey {
        PlanKey {
            pattern: self.pattern.read(cx).value().to_string(),
            find: self.find.read(cx).value().to_string(),
            replace: self.replace.read(cx).value().to_string(),
            example_0: self.example_0.read(cx).value().to_string(),
            example_1: self.example_1.read(cx).value().to_string(),
            example_mode: self.example_mode,
            regex: self.regex,
            case: self.case,
        }
    }

    /// Names inferred from the examples, or `None` while no first example is typed.
    fn example_predictions(
        &self,
        example_0: &str,
        example_1: &str,
    ) -> Option<Vec<folderfox_core::batch_rename::ExamplePrediction>> {
        if example_0.trim().is_empty() {
            return None;
        }
        let second = (!example_1.trim().is_empty()).then(|| example_1.to_string());
        let names: Vec<String> = self.items.iter().map(|(p, _)| fs::display_name(p)).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        Some(folderfox_core::batch_rename::infer_from_example(
            &refs,
            example_0,
            second.as_deref(),
        ))
    }

    /// Names, first error and (in example mode) per-row confidence flags.
    fn computed_plan(&self, key: &PlanKey) -> CachedRenamePlan {
        if !key.example_mode {
            let (plan, error) = build_rename_plan(
                &self.items,
                &key.pattern,
                &key.find,
                &key.replace,
                key.regex,
                key.case,
            );
            return CachedRenamePlan { plan, error, confidence: None };
        }
        let Some(predictions) = self.example_predictions(&key.example_0, &key.example_1) else {
            let plan = self
                .items
                .iter()
                .map(|(path, _)| (path.clone(), fs::display_name(path)))
                .collect();
            return CachedRenamePlan { plan, error: None, confidence: None };
        };
        let plan: Vec<(PathBuf, String)> = self
            .items
            .iter()
            .zip(&predictions)
            .map(|((path, _), prediction)| (path.clone(), prediction.new_name.clone()))
            .collect();
        let error = validate_rename_targets(&plan);
        let confidence = Some(predictions.into_iter().map(|p| p.confident).collect());
        CachedRenamePlan { plan, error, confidence }
    }

    /// Preview plan from the cache, recomputed only when an input or rule changed.
    fn ensure_plan(&mut self, cx: &App) -> std::rc::Rc<CachedRenamePlan> {
        let key = self.plan_key(cx);
        if self.cache.matches(&key) {
            return self.cache.current().expect("matching cache has a plan");
        }
        let computed = self.computed_plan(&key);
        self.cache.store(key, computed)
    }

    /// Renames in two passes through temporary names, so swaps (a↔b) work.
    /// The filesystem loop runs on a background thread; the dialog stays
    /// responsive and the pane reloads when it finishes.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || (self.example_mode && self.example_0.read(cx).value().trim().is_empty()) {
            return;
        }
        // Use a fresh plan at submit time: the filesystem may have changed
        // since the last preview frame.
        let key = self.plan_key(cx);
        let plan = self.computed_plan(&key);
        if let Some(e) = plan.error {
            window.push_notification(crate::i18n::say(&e), cx);
            return;
        }
        let todo: Vec<(PathBuf, String)> =
            plan.plan.into_iter().filter(|(p, new)| fs::display_name(p) != *new).collect();
        if todo.is_empty() {
            window.close_dialog(cx);
            let _ = self.pane.update(cx, |p, cx| p.reload(cx));
            return;
        }
        self.busy = true;
        cx.notify();
        let pane = self.pane.clone();
        let win_id = window.window_handle().window_id().as_u64();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let _guard = ActiveBatchRenameGuard::enter();
                    run_batch_rename(&todo)
                })
                .await;
            let RenameOutcome { done: history_pairs, error, failed, kept_as } = outcome;
            let _ = cx.update(|window, cx| {
                if let Some(e) = error {
                    window.push_notification(e, cx);
                    if history_pairs.is_empty() && kept_as.is_empty() {
                        let _ = this.update(cx, |this, cx| {
                            this.busy = false;
                            cx.notify();
                        });
                        return;
                    }
                }
                for kept in &kept_as {
                    window.push_notification(
                        trf("Не удалось вернуть прежнее имя, файл сохранён как {}", &[&kept.display()]),
                        cx,
                    );
                }
                if !history_pairs.is_empty() {
                    crate::tags::remap(&history_pairs, cx);
                    crate::history::record_for_window(win_id, crate::history::UndoEntry::BatchRename(history_pairs));
                }
                if failed > 0 {
                    window.push_notification(trf("Не переименовано: {}", &[&failed]), cx);
                }
                // Only close the dialog if this BatchRename view is still open.
                if this.upgrade().is_some() {
                    window.close_dialog(cx);
                }
                let _ = pane.update(cx, |p, cx| p.reload(cx));
            });
        })
        .detach();
    }
}

static ACTIVE_BATCH_RENAMES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// True while a background batch-rename is mutating files on disk.
pub(crate) fn batch_rename_active() -> bool {
    ACTIVE_BATCH_RENAMES.load(std::sync::atomic::Ordering::Acquire) > 0
}

struct ActiveBatchRenameGuard;

impl ActiveBatchRenameGuard {
    fn enter() -> Self {
        ACTIVE_BATCH_RENAMES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self
    }
}

impl Drop for ActiveBatchRenameGuard {
    fn drop(&mut self) {
        ACTIVE_BATCH_RENAMES.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

impl Render for BatchRename {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cached = self.ensure_plan(cx);
        let (plan, error, confidence) = (&cached.plan, &cached.error, &cached.confidence);
        let theme = cx.theme();
        let (muted, danger, success, warning) = (
            theme.muted_foreground,
            theme.danger,
            theme.success,
            theme.warning,
        );
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id).xsmall().label(label).selected(on).when(!on, |b| b.ghost())
        };
        let first_name = self.items.first().map(|(path, _)| fs::display_name(path));
        let second_name = if self.items.len() >= 2 {
            self.items.get(1).map(|(path, _)| fs::display_name(path))
        } else {
            None
        };
        let no_example = self.example_mode && self.example_0.read(cx).value().trim().is_empty();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        toggle("rn-mode-pattern", tr("Шаблон"), !self.example_mode).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.example_mode = false;
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        toggle("rn-mode-example", tr("По примеру"), self.example_mode).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.example_mode = true;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .when(!self.example_mode, |d| {
                d.child(div().text_xs().text_color(muted).child(
                    tr("Шаблон: {name} имя, {ext} расширение, {n} или {n:3} номер, {date} дата, {parent} папка"),
                ))
                .child(Input::new(&self.pattern))
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.find)))
                        .child(div().flex_1().child(Input::new(&self.replace))),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(toggle("regex", "regex", self.regex).on_click(cx.listener(|this, _, _, cx| {
                            this.regex = !this.regex;
                            cx.notify();
                        })))
                        .children([tr("Как есть"), tr("строчные"), tr("ПРОПИСНЫЕ")].into_iter().enumerate().map(|(i, label)| {
                            toggle(["case0", "case1", "case2"][i], label, self.case == i as u8).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.case = i as u8;
                                    cx.notify();
                                },
                            ))
                        })),
                )
            })
            .when(self.example_mode, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(tr("Новое имя для первого файла (второй пример уточняет нумерацию)")),
                )
                .when_some(first_name, |d, name| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(relative(0.5))
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(name),
                            )
                            .child(div().text_xs().text_color(muted).child("→"))
                            .child(div().flex_1().child(Input::new(&self.example_0))),
                    )
                })
                .when_some(second_name, |d, name| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(relative(0.5))
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(name),
                            )
                            .child(div().text_xs().text_color(muted).child("→"))
                            .child(div().flex_1().child(Input::new(&self.example_1))),
                    )
                })
            })
            .children(error.as_ref().map(|e| div().text_xs().text_color(danger).child(crate::i18n::say(e))))
            .child(
                v_flex()
                    .id("rename-preview")
                    .max_h(crate::ui::s(300.))
                    .overflow_y_scroll()
                    .gap_0p5()
                    .children(plan.iter().take(300).enumerate().map(|(i, (path, new))| {
                        let old = fs::display_name(path);
                        let low_confidence = confidence
                            .as_ref()
                            .and_then(|flags| flags.get(i).copied())
                            == Some(false);
                        let target: AnyElement = if self.example_mode {
                            let spans = folderfox_core::batch_rename::diff_name(&old, new)
                                .into_iter()
                                .map(|span| match span {
                                    folderfox_core::batch_rename::DiffSpan::Same(text) => {
                                        div().flex_none().child(text).into_any_element()
                                    }
                                    folderfox_core::batch_rename::DiffSpan::Removed(text) => div()
                                        .flex_none()
                                        .rounded(crate::ui::s(2.))
                                        .bg(danger.opacity(0.14))
                                        .text_color(danger.opacity(0.85))
                                        .child(text)
                                        .into_any_element(),
                                    folderfox_core::batch_rename::DiffSpan::Added(text) => div()
                                        .flex_none()
                                        .rounded(crate::ui::s(2.))
                                        .bg(success.opacity(0.14))
                                        .text_color(success)
                                        .child(text)
                                        .into_any_element(),
                                })
                                .collect::<Vec<_>>();
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .children(spans)
                                .into_any_element()
                        } else {
                            div().flex_1().truncate().child(new.clone()).into_any_element()
                        };
                        h_flex()
                            .id(("rn", i))
                            .gap_2()
                            .items_center()
                            .text_xs()
                            .child(div().w(relative(0.5)).truncate().text_color(muted).child(old))
                            .child(div().child("→"))
                            .child(target)
                            .when(low_confidence, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(crate::ui::s(3.))
                                        .rounded(crate::ui::s(4.))
                                        .bg(warning.opacity(0.16))
                                        .text_color(warning)
                                        .child("?"),
                                )
                            })
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("rn-cancel").label(tr("Отмена")).on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        Button::new("rn-ok")
                            .primary()
                            .label(trf("Переименовать ({})", &[&plan.len()]))
                            .disabled(self.busy || error.is_some() || no_example)
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
                    ),
            )
    }
}

/// A line of the grid views.
#[derive(Clone, Copy)]
pub(super) enum Line {
    Header(usize),
    /// Display indices start..end.
    Items(usize, usize),
}
pub(crate) const COL_NAME: usize = 0;
pub(crate) const COL_MODIFIED: usize = 1;
pub(crate) const COL_TYPE: usize = 2;
pub(crate) const COL_SIZE: usize = 3;


/// Size filter for files (folders are hidden while one is set).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SizeBand {
    #[default]
    Any,
    Small,
    Medium,
    Large,
}

impl SizeBand {
    pub const ALL: [SizeBand; 4] = [SizeBand::Any, SizeBand::Small, SizeBand::Medium, SizeBand::Large];

    pub fn label(self) -> &'static str {
        match self {
            SizeBand::Any => tr("Любой размер"),
            SizeBand::Small => tr("< 1 МБ"),
            SizeBand::Medium => tr("1–100 МБ"),
            SizeBand::Large => tr("> 100 МБ"),
        }
    }

    pub(super) fn accepts(self, e: &Entry) -> bool {
        const MB: u64 = 1024 * 1024;
        match self {
            SizeBand::Any => true,
            _ if e.is_dir => false,
            SizeBand::Small => e.size < MB,
            SizeBand::Medium => (MB..100 * MB).contains(&e.size),
            SizeBand::Large => e.size >= 100 * MB,
        }
    }
}

/// Modification date filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateBand {
    #[default]
    Any,
    Today,
    Week,
    Month,
    Year,
}

impl DateBand {
    pub const ALL: [DateBand; 5] =
        [DateBand::Any, DateBand::Today, DateBand::Week, DateBand::Month, DateBand::Year];

    pub fn label(self) -> &'static str {
        match self {
            DateBand::Any => tr("Любая дата"),
            DateBand::Today => tr("Сегодня"),
            DateBand::Week => tr("7 дней"),
            DateBand::Month => tr("30 дней"),
            DateBand::Year => tr("Год"),
        }
    }

    pub(super) fn accepts(self, e: &Entry) -> bool {
        let Some(days) = days_ago(e) else { return self == DateBand::Any };
        match self {
            DateBand::Any => true,
            DateBand::Today => days == 0,
            DateBand::Week => days < 7,
            DateBand::Month => days < 30,
            DateBand::Year => days < 365,
        }
    }
}

/// Calendar days since the entry was modified (0 = today).
fn days_ago(e: &Entry) -> Option<i64> {
    let modified: chrono::DateTime<chrono::Local> = e.modified?.into();
    Some((chrono::Local::now().date_naive() - modified.date_naive()).num_days().max(0))
}

/// How rows are grouped under headers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Group {
    #[default]
    None,
    Kind,
    Date,
    Size,
    Letter,
}

impl Group {
    pub const ALL: [Group; 5] = [Group::None, Group::Kind, Group::Date, Group::Size, Group::Letter];

    pub fn label(self) -> &'static str {
        match self {
            Group::None => tr("Без групп"),
            Group::Kind => tr("По типу"),
            Group::Date => tr("По дате"),
            Group::Size => tr("По размеру"),
            Group::Letter => tr("По букве"),
        }
    }

    /// Order and title of the group an entry belongs to.
    pub(super) fn key(self, e: &Entry) -> (u32, String) {
        match self {
            Group::None => (0, String::new()),
            Group::Kind => {
                let c = fs::Category::of(e);
                (c as u32, c.label().to_string())
            }
            Group::Date => {
                let b = folderfox_core::group::bucket_for_time(e.modified);
                (b.order(), tr(b.key()).into())
            }
            Group::Size => {
                const KB: u64 = 1024;
                const MB: u64 = 1024 * KB;
                match e.size {
                    _ if e.is_dir => (0, tr("Папки").into()),
                    0 => (1, tr("Пустые").into()),
                    s if s < 16 * KB => (2, tr("Крошечные (< 16 КБ)").into()),
                    s if s < MB => (3, tr("Маленькие (< 1 МБ)").into()),
                    s if s < 128 * MB => (4, tr("Средние (< 128 МБ)").into()),
                    s if s < 1024 * MB => (5, tr("Большие (< 1 ГБ)").into()),
                    _ => (6, tr("Огромные (≥ 1 ГБ)").into()),
                }
            }
            Group::Letter => {
                let c = e.name.chars().next().unwrap_or(' ');
                if c.is_ascii_digit() {
                    (0, "0–9".into())
                } else if c.is_alphabetic() {
                    (c.to_lowercase().next().unwrap_or(c) as u32, c.to_uppercase().to_string())
                } else {
                    (u32::MAX, "#".into())
                }
            }
        }
    }
}

/// Filters besides the text box: kinds (empty = all), size and date.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FilterSpec {
    pub kinds: std::collections::BTreeSet<fs::Category>,
    pub size: SizeBand,
    pub date: DateBand,
}

impl FilterSpec {
    pub fn is_active(&self) -> bool {
        !self.kinds.is_empty() || self.size != SizeBand::Any || self.date != DateBand::Any
    }

    pub(super) fn accepts(&self, e: &Entry) -> bool {
        (self.kinds.is_empty() || self.kinds.contains(&fs::Category::of(e)))
            && self.size.accepts(e)
            && self.date.accepts(e)
    }
}

#[cfg(test)]
mod git_status_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn opening_a_folder_runs_nothing_from_a_submodule() {
        let trap = crate::gitcmd::submodule_trap::Trap::new();
        let (letters, branch) = git_status_and_branch(&trap.repo);
        assert_eq!(letters, HashMap::from([("top".to_string(), 'M')]));
        assert_eq!(branch.as_deref(), Some("main"));
        assert!(!trap.sprung());
    }
}

#[cfg(test)]
mod batch_rename_tests {
    use super::*;
    use core::prelude::v1::test;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ff-brename-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn swap_works() {
        let d = scratch("swap");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("b"), "B").unwrap();
        let out = run_batch_rename(&[(d.join("a"), "b".into()), (d.join("b"), "a".into())]);
        assert!(out.error.is_none());
        assert_eq!((out.done.len(), out.failed), (2, 0));
        assert_eq!((read(&d.join("a")), read(&d.join("b"))), ("B".into(), "A".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn taken_new_name_is_not_replaced() {
        let d = scratch("taken");
        std::fs::write(d.join("a"), "A").unwrap();
        std::fs::write(d.join("x"), "X").unwrap();
        let out = run_batch_rename(&[(d.join("a"), "x".into())]);
        assert!(out.error.is_none());
        assert_eq!((out.done.len(), out.failed), (0, 1));
        assert!(out.kept_as.is_empty());
        assert_eq!((read(&d.join("a")), read(&d.join("x"))), ("A".into(), "X".into()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// a→b, b→c with c taken: a gets b, b cannot go back to its old name and
    /// is kept next to it; nothing is overwritten.
    #[test]
    fn half_done_chain_overwrites_nothing() {
        let d = scratch("chain");
        for (n, t) in [("a", "A"), ("b", "B"), ("c", "C")] {
            std::fs::write(d.join(n), t).unwrap();
        }
        let out = run_batch_rename(&[(d.join("a"), "b".into()), (d.join("b"), "c".into())]);
        assert!(out.error.is_none());
        assert_eq!((out.done.len(), out.failed), (2, 1));
        assert_eq!(read(&d.join("b")), "A");
        assert_eq!(read(&d.join("c")), "C");
        assert_eq!(out.kept_as.len(), 1);
        assert_eq!(read(&out.kept_as[0]), "B");
        assert_eq!(out.done, [(d.join("a"), d.join("b")), (d.join("b"), out.kept_as[0].clone())]);
        let mut tags = folderfox_core::tags::TagStore::default();
        tags.toggle(&d.join("a"), "red");
        tags.toggle(&d.join("b"), "blue");
        crate::tags::remap_store(&mut tags, &out.done);
        assert!(tags.has_tag(&d.join("b"), "red"));
        assert!(tags.has_tag(&out.kept_as[0], "blue"));
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn occupied_staging_temp_name_does_not_abort_batch() {
        let d = scratch("occupied-tmp");
        let pid = std::process::id();
        std::fs::write(d.join(format!(".folderfox-rename-{pid}-0")), "keep").unwrap();
        std::fs::write(d.join("a"), "A").unwrap();
        let out = run_batch_rename(&[(d.join("a"), "b".into())]);
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(read(&d.join("b")), "A");
        assert_eq!(read(&d.join(format!(".folderfox-rename-{pid}-0"))), "keep");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn first_pass_failure_puts_everything_back() {
        let d = scratch("back");
        std::fs::write(d.join("a"), "A").unwrap();
        let missing = d.join("gone");
        let out = run_batch_rename(&[(d.join("a"), "b".into()), (missing, "c".into())]);
        assert!(out.done.is_empty());
        let err = out.error.unwrap();
        assert!(err.contains("gone"), "{err}");
        assert_eq!(read(&d.join("a")), "A");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn preview_plan_cache_recomputes_only_when_inputs_change() {
        let key = |pattern: &str| PlanKey {
            pattern: pattern.to_string(),
            find: String::new(),
            replace: String::new(),
            example_0: String::new(),
            example_1: String::new(),
            example_mode: false,
            regex: false,
            case: 0,
        };
        let mut cache = RenamePlanCache::default();
        let a = key("{name}{ext}");
        assert!(!cache.matches(&a));
        cache.store(a.clone(), CachedRenamePlan { plan: Vec::new(), error: None, confidence: None });
        assert_eq!(cache.computes, 1);
        // Same inputs on another render frame reuse the cached plan.
        assert!(cache.matches(&a));
        assert_eq!(cache.computes, 1);
        // A changed input misses the cache and computes once more.
        let b = key("{name}_new{ext}");
        assert!(!cache.matches(&b));
        cache.store(b.clone(), CachedRenamePlan { plan: Vec::new(), error: None, confidence: None });
        assert_eq!(cache.computes, 2);
        assert!(cache.matches(&b));
    }
}
