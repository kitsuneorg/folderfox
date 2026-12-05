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
    let Some(status) =
        run(&["status", "--porcelain=v1", "-b", "-z", "--untracked-files=all", "--ignored=matching", "--", "."])
    else {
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

/// Recursive size of a folder, not following links; stops when cancelled.
pub(super) fn dir_size(root: &std::path::Path, cancel: &std::sync::atomic::AtomicBool) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return total;
        }
        for e in fs::list_dir(&dir).unwrap_or_default() {
            if e.is_dir {
                if !e.link {
                    stack.push(dir.join(&e.name));
                }
            } else {
                total = total.saturating_add(e.size);
            }
        }
    }
    total
}

/// Sets the flag when dropped (stops a background job).
pub(super) struct StopOnDrop(pub(super) std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Batch rename (F2 with several items selected): a name pattern, find and
/// replace (optionally regex), case, with a live preview.
pub struct BatchRename {
    items: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    pattern: Entity<InputState>,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    regex: bool,
    /// 0 as is, 1 lower, 2 upper.
    case: u8,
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
    let mut seen_by_dir: HashMap<Option<&Path>, HashSet<String>> = HashMap::new();
    let mut renamed_by_dir: HashMap<Option<&Path>, HashSet<String>> = HashMap::new();
    for (p, _) in &out {
        renamed_by_dir
            .entry(p.parent())
            .or_default()
            .insert(crate::util::name_key(&fs::display_name(p)));
    }
    for (path, new) in &out {
        if !valid_item_name(new) {
            return (out.clone(), Some(trf("недопустимое имя: «{}»", &[&new])));
        }
        let dir = path.parent();
        let key = crate::util::name_key(new);
        if !seen_by_dir.entry(dir).or_default().insert(key.clone()) {
            return (out.clone(), Some(trf("повторяется имя «{}»", &[&new])));
        }
        let target = path.with_file_name(new);
        let is_source = renamed_by_dir.get(&dir).is_some_and(|s| s.contains(&key));
        if !is_source && std::fs::symlink_metadata(&target).is_ok() {
            return (out.clone(), Some(trf("«{}» уже существует", &[&new])));
        }
    }
    (out, None)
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
        let subs = [&pattern, &find, &replace]
            .into_iter()
            .map(|i| cx.subscribe(i, |_, _, _: &InputEvent, cx| cx.notify()))
            .collect();
        Self { items, pattern, find, replace, regex: false, case: 0, pane, _subs: subs }
    }

    /// New names, or an error describing the first problem.
    fn plan(&self, cx: &App) -> (Vec<(PathBuf, String)>, Option<String>) {
        build_rename_plan(
            &self.items,
            &self.pattern.read(cx).value(),
            &self.find.read(cx).value(),
            &self.replace.read(cx).value(),
            self.regex,
            self.case,
        )
    }

    /// Renames in two passes through temporary names, so swaps (a↔b) work.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (plan, error) = self.plan(cx);
        if let Some(e) = error {
            window.push_notification(e, cx);
            return;
        }
        let todo: Vec<(PathBuf, String)> =
            plan.into_iter().filter(|(p, new)| fs::display_name(p) != *new).collect();
        let mut temps = Vec::new();
        for (i, (path, new)) in todo.iter().enumerate() {
            let tmp = path.with_file_name(format!(".folderfox-rename-{i}-{}", std::process::id()));
            if let Err(e) = std::fs::rename(path, &tmp) {
                window.push_notification(format!("{}: {e}", path.display()), cx);
                // Put back what was moved already.
                for (tmp, orig, _) in temps {
                    let _ = std::fs::rename(tmp, orig);
                }
                return;
            }
            temps.push((tmp, path.clone(), new.clone()));
        }
        let mut failed = 0;
        let mut history_pairs = Vec::new();
        for (tmp, orig, new) in temps {
            let target = orig.with_file_name(&new);
            if std::fs::rename(&tmp, &target).is_err() {
                failed += 1;
                let _ = std::fs::rename(&tmp, &orig);
            } else {
                history_pairs.push((orig, target));
            }
        }
        if !history_pairs.is_empty() {
            crate::tags::remap(&history_pairs, cx);
            crate::history::record(crate::history::UndoEntry::BatchRename(history_pairs));
        }
        if failed > 0 {
            window.push_notification(trf("Не переименовано: {}", &[&failed]), cx);
        }
        window.close_dialog(cx);
        let _ = self.pane.update(cx, |p, cx| p.reload(cx));
    }
}

impl Render for BatchRename {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (plan, error) = self.plan(cx);
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let toggle = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id).xsmall().label(label).selected(on).when(!on, |b| b.ghost())
        };
        v_flex()
            .gap_2()
            .child(div().text_xs().text_color(muted).child(
                tr("Шаблон: {name} имя, {ext} расширение, {n} или {n:3} номер, {date} дата, {parent} папка"),
            ))
            .child(Input::new(&self.pattern))
            .child(h_flex().gap_2().child(div().flex_1().child(Input::new(&self.find))).child(div().flex_1().child(Input::new(&self.replace))))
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
            .children(error.clone().map(|e| div().text_xs().text_color(danger).child(e)))
            .child(
                v_flex()
                    .id("rename-preview")
                    .max_h(crate::ui::s(300.))
                    .overflow_y_scroll()
                    .gap_0p5()
                    .children(plan.iter().take(300).enumerate().map(|(i, (path, new))| {
                        h_flex()
                            .id(("rn", i))
                            .gap_2()
                            .text_xs()
                            .child(div().w(relative(0.5)).truncate().text_color(muted).child(fs::display_name(path)))
                            .child(div().child("→"))
                            .child(div().flex_1().truncate().child(new.clone()))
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
                            .disabled(error.is_some())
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
pub(super) const COL_NAME: usize = 0;
pub(super) const COL_MODIFIED: usize = 1;
pub(super) const COL_TYPE: usize = 2;
pub(super) const COL_SIZE: usize = 3;
pub(crate) const COLUMNS: [&str; 4] = ["Имя", "Изменён", "Тип", "Размер"];
pub(super) const MIN_COL_W: f32 = 50.;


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
