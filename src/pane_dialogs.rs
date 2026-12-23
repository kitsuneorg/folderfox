// Dialogs and name/archive/delete actions for `FilePane`.
//
// Included into `pane.rs` so private fields and helpers stay in the same module.

/// Preserve intentional spacing except around a replaced colon.
fn sanitize_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut after_colon = false;
    for ch in name.chars() {
        match ch {
            '*' | '?' | '<' | '>' => continue,
            ' ' if after_colon => continue,
            ':' => {
                out.truncate(out.trim_end_matches(' ').len());
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str("- ");
            }
            '/' | '\\' | '|' => out.push('-'),
            '"' => out.push('\''),
            _ => out.push(ch),
        }
        after_colon = ch == ':';
    }
    out.truncate(out.trim_end_matches([' ', '.']).len());
    out
}

/// Checks whether `name` is a valid single file or folder name on the current OS.
pub(crate) fn valid_item_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return false;
    }
    if cfg!(windows) {
        // Device names (CON, NUL, COM1...) and a trailing dot or space are
        // not real file names there.
        let stem = trimmed.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                // Characters, not bytes: a superscript takes two.
                && stem.chars().count() == 4
                && stem[3..].chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)));
        !device
            && !name.ends_with(['.', ' '])
            && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
            && !name.chars().any(|c| (c as u32) < 32)
    } else {
        !name.contains(['/', '\0'])
    }
}

/// Splits a typed "New folder"/"New file" name into validated segments.
/// `a/b/c` and `a/b/c/` both give `["a", "b", "c"]`; leading or repeated
/// separators, `.`, `..`, drive prefixes and invalid characters are refused.
fn parse_path_chain(name: &str) -> Option<Vec<String>> {
    let trimmed = name.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.starts_with(['/', '\\']) {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let mut out = Vec::new();
    for seg in trimmed.split(['/', '\\']) {
        if seg.is_empty() || !valid_item_name(seg) {
            return None;
        }
        out.push(seg.to_string());
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Clone)]
enum NameMode {
    /// Full path of the item being renamed.
    Rename(PathBuf),
    NewFolder,
    /// Creates a subfolder in the current folder, then moves these items into it.
    MoveToNewFolder(Vec<PathBuf>),
    /// A new file of this kind in the current folder.
    NewFile(crate::new_file::Kind),
}

/// Renames or makes the item of a name dialog (any thread): the file
/// system work of [`FilePane::commit_name`].
fn make_name(mode: &NameMode, dir: &Path, name: &str) -> std::io::Result<()> {
    match mode {
        NameMode::Rename(old) if fs::display_name(old) == name => Ok(()),
        // Phones (MTP) have no file system paths: the shell renames there.
        NameMode::Rename(old) if fs::is_shell_path(old) => ops::shell_rename(old, name),
        NameMode::NewFolder if fs::is_shell_path(dir) => ops::shell_new_folder(dir, name),
        NameMode::Rename(old) => {
            let to = old.with_file_name(name);
            // Case-only rename on case-insensitive Windows targets the same
            // entry, so `rename_no_replace` would fail with AlreadyExists.
            let case_only = cfg!(windows)
                && crate::util::name_key(&fs::display_name(old)) == crate::util::name_key(name);
            let res = if case_only {
                std::fs::rename(old, &to)
            } else {
                folderfox_core::fsmove::rename_no_replace(old, &to).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            trf("«{}» уже существует", &[&name]),
                        )
                    } else {
                        e
                    }
                })
            };
            if res.is_ok() {
                crate::tags::queue_moves(&[(old.clone(), to.clone())]);
                crate::history::record(crate::history::UndoEntry::Rename { from: old.clone(), to });
            }
            res
        }
        NameMode::MoveToNewFolder(_) => {
            let path = dir.join(name);
            let res = std::fs::create_dir(&path);
            if res.is_ok() {
                crate::history::record(crate::history::UndoEntry::NewFolder(path));
            }
            res
        }
        NameMode::NewFolder => {
            let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, tr("Недопустимое имя").to_string());
            let segments = parse_path_chain(name).ok_or_else(invalid)?;
            let (last, parents) = segments.split_last().expect("a non-empty chain");
            let parent = parents.iter().fold(dir.to_path_buf(), |p, s| p.join(s));
            if !parents.is_empty() {
                std::fs::create_dir_all(&parent)?;
            }
            let path = parent.join(last.as_str());
            let res = std::fs::create_dir(&path);
            if res.is_ok() {
                crate::history::record(crate::history::UndoEntry::NewFolder(path));
            }
            res
        }
        NameMode::NewFile(kind) => {
            let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, tr("Недопустимое имя").to_string());
            let segments = parse_path_chain(name).ok_or_else(invalid)?;
            let (last, parents) = segments.split_last().expect("a non-empty chain");
            let parent = parents.iter().fold(dir.to_path_buf(), |p, s| p.join(s));
            if !parents.is_empty() {
                std::fs::create_dir_all(&parent)?;
            }
            let path = parent.join(last.as_str());
            crate::new_file::create(&parent, last.as_str(), kind).map(|bytes| {
                if let Some(bytes) = bytes {
                    crate::history::record(crate::history::UndoEntry::NewFile { path, bytes });
                }
            })
        }
    }
}

impl FilePane {
    pub(crate) fn on_delete(&mut self, _: &DeleteToTrash, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_trash() {
            self.on_delete_permanently(&DeletePermanently, window, cx);
            return;
        }
        let paths = self.selected_paths();
        // A cloud and an archive have no Trash: the delete asks like a permanent one.
        if paths.iter().any(|p| crate::cloud_vfs::is_cloud(p) || fs::archive::is_inside(p)) {
            self.on_delete_permanently(&DeletePermanently, window, cx);
            return;
        }
        self.run_op(FileOp::Recycle, paths, None, window, cx);
    }

    pub(crate) fn on_delete_permanently(
        &mut self,
        _: &DeletePermanently,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = self.selected_paths();
        self.delete_forever(paths, window, cx);
    }

    fn delete_forever(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        // Entries of an archive are removed by rewriting it: only zip and tar can.
        if paths.iter().any(|p| fs::archive::is_inside(p))
            && !paths.iter().all(|p| fs::archive::split(p).is_some_and(|(arc, _)| fs::archive::rewritable(&arc)))
        {
            window.push_notification(tr("архив этого формата открыт только для чтения: изменять его можно только в zip и tar"), cx);
            return;
        }
        let in_trash = self.in_trash();
        // Always asked here: on Windows the fast path deletes before the
        // shell could ask, and the shell is told not to.
        let pane = cx.entity().downgrade();
        let count = paths.len();
        let place = paths
            .first()
            .and_then(|p| p.parent())
            .map(fs::display_name)
            .unwrap_or_default();
        // Only the button deletes: Enter (the dialog's Confirm action) does
        // nothing here, as a key pressed by habit must not destroy files.
        // Esc cancels.
        window.open_centered(cx, move |dialog, _, cx| {
            let paths_for_label = paths.clone();
            let (pane, paths) = (pane.clone(), paths.clone());
            let confirm = {
                let (pane, paths) = (pane, paths);
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let paths = paths.clone();
                    let _ = pane.update(cx, |pane, cx| {
                        if in_trash {
                            pane.run_trash(crate::trash::delete(paths), tr("Удалено"), window, cx);
                        } else {
                            pane.run_op(FileOp::DeletePermanently, paths, None, window, cx)
                        }
                    });
                    true
                }
            };
            let on_click = confirm;
            let preview_names: Vec<String> = paths_for_label.iter().take(4).map(|p| fs::display_name(p)).collect();
            let body = if count == 1 {
                let single = preview_names.first().cloned().unwrap_or_default();
                div()
                    .text_sm()
                    .child(if in_trash {
                        trf("Удалить «{}» навсегда? Отменить нельзя.", &[&single])
                    } else {
                        trf("Удалить «{}» навсегда? Корзина не используется, отменить нельзя.", &[&single])
                    })
                    .into_any_element()
            } else {
                let extra = count.saturating_sub(preview_names.len());
                v_flex()
                    .gap_1p5()
                    .child(div().text_sm().child(if in_trash {
                        trf("Объектов: {}. Они удалятся навсегда, отменить нельзя.", &[&count])
                    } else {
                        trf("Объектов: {} в папке «{}». Корзина не используется, отменить нельзя.", &[&count, &place])
                    }))
                    .child(
                        v_flex()
                            .gap_0p5()
                            .pl_2()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .children(preview_names.into_iter().map(|n| div().truncate().child(n)))
                            .when(extra > 0, |d| d.child(trf("и ещё {}", &[&extra]))),
                    )
                    .into_any_element()
            };
            dialog
                .title(tr("Удалить навсегда?"))
                .child(body)
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| true)
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("delete-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("delete-ok").danger().label(tr("Удалить навсегда")).on_click(
                            move |ev, window, cx| {
                                window.close_dialog(cx);
                                on_click(ev, window, cx);
                            },
                        )),
                )
        });
    }

    /// Puts the selected items of the Recycle Bin (or all of them) back.
    pub fn trash_restore(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = if all {
            self.listing.entries.iter().map(|e| self.entry_path(e)).collect()
        } else {
            self.selected_paths()
        };
        if self.in_trash() && !paths.is_empty() {
            self.run_trash(crate::trash::restore(paths), tr("Восстановлено"), window, cx);
        }
    }

    /// Asks, then empties the Recycle Bin.
    pub fn trash_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.listing.entries.len();
        if count == 0 {
            window.push_notification(tr("Корзина пуста."), cx);
            return;
        }
        let pane = cx.entity().downgrade();
        window.open_centered(cx, move |dialog, _, _| {
            let pane = pane.clone();
            let run = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = pane.update(cx, |p, cx| p.run_trash(ops::empty_trash_job(), tr("Корзина очищена"), window, cx));
                true
            };
            let on_click = run.clone();
            dialog
                .title(tr("Очистить корзину?"))
                .child(trf("Объектов: {}. Они удалятся навсегда, отменить нельзя.", &[&count]))
                // Permanent destruction: require an explicit button click, not bare Enter.
                .on_ok(|_, _, _| false)
                .on_cancel(|_, _, _| true)
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("empty-cancel")
                                .label(tr("Отмена"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(Button::new("empty-ok").danger().label(tr("Очистить")).on_click(move |ev, window, cx| {
                            window.close_dialog(cx);
                            on_click(ev, window, cx);
                        })),
                )
        });
    }

    /// Waits for a job of the Recycle Bin, then shows its result.
    fn run_trash(
        &mut self,
        job: futures::channel::oneshot::Receiver<Result<(), String>>,
        done: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let res = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(Ok(())) => window.push_notification(done, cx),
                    Ok(Err(e)) => window.push_notification(crate::i18n::say(&e), cx),
                    Err(_) => {}
                }
                // Never leave rows of deleted items on screen.
                this.reload(cx);
            });
        })
        .detach();
    }

    fn on_batch_rename(&mut self, _: &BatchRenameOpen, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<(PathBuf, Option<std::time::SystemTime>)> = self
            .selected_entries()
            .into_iter()
            .filter(|e| e.full().is_none())
            .map(|e| (self.entry_path(e), e.modified))
            .collect();
        if items.is_empty() {
            return;
        }
        let pane = cx.entity().downgrade();
        let view = cx.new(|cx| BatchRename::new(items, pane, window, cx));
        window.open_centered(cx, move |dialog, _, _| dialog.title(tr("Переименовать несколько")).w(crate::ui::s(720.)).child(view.clone()));
    }

    pub(crate) fn on_rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_trash() {
            return;
        }
        // F2 on several items: batch rename.
        if self.selected.len() > 1 {
            self.on_batch_rename(&BatchRenameOpen, window, cx);
            return;
        }
        if let Some(entry) = self.cursor_entry()
            && !is_parent_entry(entry)
        {
            let path = self.entry_path(entry);
            if crate::cloud_vfs::is_cloud(&path) && !crate::cloud_vfs::allows(&path, folderfox_cloud::Op::Rename) {
                window.push_notification(tr("Облако не поддерживает это действие здесь"), cx);
                return;
            }
            if fs::archive::split(&path).is_some_and(|(arc, inner)| !inner.is_empty() && !fs::archive::rewritable(&arc)) {
                window.push_notification(tr("архив этого формата открыт только для чтения: изменять его можно только в zip и tar"), cx);
                return;
            }
            self.open_name_dialog(NameMode::Rename(path), window, cx);
        }
    }

    pub(crate) fn on_new_folder(&mut self, _: &NewFolder, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() || self.in_trash() || fs::is_home(&self.path) {
            return;
        }
        if crate::cloud_vfs::is_cloud(&self.path) && !crate::cloud_vfs::allows(&self.path, folderfox_cloud::Op::Mkdir) {
            window.push_notification(tr("Облако не поддерживает это действие здесь"), cx);
            return;
        }
        self.open_name_dialog(NameMode::NewFolder, window, cx);
    }

    /// Duplicates the selected local items into the current folder through the
    /// copy queue: free names on conflict, progress, cancel and undo.
    pub(crate) fn on_duplicate_files(&mut self, _: &DuplicateFiles, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() || self.search.is_some() || self.in_trash() || !on_disk(&self.path) || fs::is_home(&self.path) {
            return;
        }
        if !paths.iter().all(|p| on_disk(p)) {
            return;
        }
        // Copying into the source folder gives a free "(copy)" name instead of
        // overwriting: the queue sets Conflict::Rename for this case.
        self.run_op(FileOp::Copy, paths, Some(self.path.clone()), window, cx);
    }

    /// Asks for a name, creates that subfolder here and moves the selected
    /// local items into it through the move queue.
    pub(crate) fn on_move_to_new_folder(&mut self, _: &MoveToNewFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() || self.search.is_some() || self.in_trash() || !on_disk(&self.path) || fs::is_home(&self.path) {
            return;
        }
        if !paths.iter().all(|p| on_disk(p)) {
            return;
        }
        self.open_name_dialog(NameMode::MoveToNewFolder(paths), window, cx);
    }

    /// "New file" from the folder menu: asks for the name, then creates it.
    pub fn new_file(&mut self, kind: crate::new_file::Kind, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() || !on_disk(&self.path) {
            window.push_notification(tr("Здесь нельзя создать файл"), cx);
            return;
        }
        self.open_name_dialog(NameMode::NewFile(kind), window, cx);
    }

    /// Selected archive files on disk, `None` (with a notice) otherwise.
    fn selected_archives(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Vec<PathBuf>> {
        let paths = self.selected_paths();
        if paths.is_empty() {
            return None;
        }
        if !on_disk(&self.path) || !paths.iter().all(|p| on_disk(p) && is_archive_file(p)) {
            window.push_notification(tr("Выделите архивы на диске"), cx);
            return None;
        }
        Some(paths)
    }

    fn on_extract_here(&mut self, _: &ExtractHere, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(paths) = self.selected_archives(window, cx) {
            self.unpack(paths, false, window, cx);
        }
    }

    fn on_extract_to_folder(&mut self, _: &ExtractToFolder, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(paths) = self.selected_archives(window, cx) {
            self.unpack(paths, true, window, cx);
        }
    }

    /// Unpacks the archives into the current folder in the background, prompting
    /// for a password when an encrypted ZIP/7z/RAR archive is encountered.
    fn unpack(&mut self, archives: Vec<PathBuf>, subfolder: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unpack_with_password(archives, self.path.clone(), subfolder, None, window, cx);
    }

    /// `dest` is the folder the extraction was started in: a retry with another
    /// password keeps it, wherever the pane has gone meanwhile.
    fn unpack_with_password(
        &mut self,
        archives: Vec<PathBuf>,
        dest: PathBuf,
        subfolder: bool,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_dest = dest.clone();
        let had_password = password.is_some();
        let label = match archives.as_slice() {
            [one] => fs::display_name(one),
            many => trf("архивов: {}", &[&many.len()]),
        };
        // Runs as a job of the progress panel: progress, pause and cancel there.
        let prefs = crate::settings::General::get(cx).archives;
        let rx = ops::extract_job(archives.clone(), dest, subfolder, prefs.tidy, password);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update_in(cx, |pane, window, cx| {
                let still_here = crate::util::path_eq(&pane.path, &expected_dest);
                let Ok(outcome) = outcome else {
                    window.push_notification(trf("Не удалось распаковать: {}", &[&tr("прервано")]), cx);
                    return;
                };
                if outcome.failed.is_none() && !outcome.made.is_empty() && prefs.trash_after {
                    let gone = ops::run(FileOp::Recycle, archives.clone(), None);
                    cx.spawn_in(window, async move |_, cx| {
                        if let Ok(Err(e)) = gone.await {
                            let _ = cx.update(|window, cx| window.push_notification(crate::i18n::say(&e), cx));
                        }
                    })
                    .detach();
                }
                let only = outcome.made.first().filter(|_| outcome.made.len() == 1).cloned();
                if still_here && !outcome.made.is_empty() {
                    // Select the new folders.
                    let names: HashSet<String> = outcome
                        .made
                        .iter()
                        .filter(|p| **p != pane.path)
                        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .collect();
                    if let Some(first) = names.iter().next().cloned() {
                        pane.selected = names;
                        pane.pending_select = Some(first);
                        pane.reveal = true;
                    }
                }
                match outcome.failed {
                    None => {
                        window.push_notification(trf("Распаковано: {}", &[&label]), cx);
                        if let Some(folder) = only.filter(|f| prefs.open_after && still_here && *f != pane.path && f.is_dir()) {
                            pane.navigate(folder, window, cx);
                            return;
                        }
                    }
                    Some((_, e)) if folderfox_archive::is_cancelled(&e) => {
                        window.push_notification(trf("Распаковка отменена: {}", &[&label]), cx)
                    }
                    Some((at, e)) if fs::archive::is_password_error(&e) => {
                        if still_here {
                            pane.reload(cx);
                        }
                        // Ask again for the archive that failed and those after it.
                        let rest = archives[at.min(archives.len())..].to_vec();
                        pane.prompt_archive_password(rest, expected_dest, subfolder, had_password, window, cx);
                        return;
                    }
                    Some((_, e)) => window.push_notification(trf("Не удалось распаковать: {}", &[&crate::i18n::say(&e)]), cx),
                }
                if still_here {
                    pane.reload(cx);
                }
            });
        })
        .detach();
    }

    fn prompt_archive_password(
        &mut self,
        archives: Vec<PathBuf>,
        dest: PathBuf,
        subfolder: bool,
        wrong_attempt: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_weak = cx.weak_entity();
        let pw_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Пароль архива")).masked(true));
        let label = match archives.as_slice() {
            [one] => fs::display_name(one),
            many => trf("архивов: {}", &[&many.len()]),
        };
        let hint = if wrong_attempt {
            tr("Неверный пароль. Попробуйте ещё раз.")
        } else {
            tr("Архив зашифрован. Введите пароль для распаковки:")
        };
        let submitted = Rc::new(Cell::new(false));
        let submit = {
            let pane = pane_weak.clone();
            let input = pw_input.clone();
            let archives = archives.clone();
            let submitted = submitted.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                if submitted.replace(true) {
                    return;
                }
                let pwd = input.read(cx).value().to_string();
                window.close_dialog(cx);
                let _ = pane.update(cx, |p, cx| {
                    p.unpack_with_password(archives.clone(), dest.clone(), subfolder, Some(pwd), window, cx);
                });
            })
        };
        let first_render = Cell::new(true);
        window.open_centered(cx, move |dialog, window, cx| {
            if first_render.replace(false) {
                pw_input.update(cx, |s, cx| s.focus(window, cx));
            }
            let input_key = pw_input.clone();
            let (submit_key, submit_ok, submit_btn) = (submit.clone(), submit.clone(), submit.clone());
            dialog
                .title(trf("Пароль: {}", &[&label]))
                .w(crate::ui::s(420.))
                .on_ok(move |_, window, cx| {
                    submit_ok(window, cx);
                    false
                })
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_sm().child(hint))
                        .child(
                            div()
                                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                                    if ev.keystroke.key == "enter" {
                                        submit_key(window, cx);
                                    }
                                })
                                .child(Input::new(&input_key).mask_toggle()),
                        ),
                )
                .footer(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("arc-pw-cancel").small().label(tr("Отмена")).on_click(
                            |_, window, cx| window.close_dialog(cx),
                        ))
                        .child(
                            Button::new("arc-pw-ok")
                                .small()
                                .primary()
                                .label(tr("Распаковать"))
                                .on_click(move |_, window, cx| {
                                    submit_btn(window, cx);
                                }),
                        ),
                )
        });
    }

    /// "Создать архив…": asks for the name of a new archive of the selection.
    fn on_create_archive(&mut self, _: &CreateArchive, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths();
        if paths.is_empty() || !on_disk(&self.path) || !paths.iter().all(|p| on_disk(p)) {
            if !paths.is_empty() {
                window.push_notification(tr("Архив создаётся только из файлов на диске"), cx);
            }
            return;
        }
        // One item: its name; several: the folder's name.
        let base = match paths.as_slice() {
            [one] if one.is_dir() => fs::display_name(one),
            [one] => one.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            _ => fs::display_name(&self.path),
        };
        let base = if base.is_empty() { tr("Архив").to_string() } else { base };
        crate::archive_dialog::open(cx.entity().downgrade(), self.path.clone(), paths, base, window, cx);
    }

    /// Packs `sources` into the new archive `arc` as a job of the operations
    /// center, then selects it.
    pub(crate) fn pack(
        &mut self,
        arc: PathBuf,
        sources: Vec<PathBuf>,
        how: fs::archive::Packing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = arc.parent().map(Path::to_path_buf).unwrap_or_default();
        let name = fs::display_name(&arc);
        let rx = ops::pack_job(arc, sources, how);
        let task =
            cx.background_executor().spawn(async move { rx.await.unwrap_or_else(|_| Err(tr("прервано").into())) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |pane, window, cx| {
                let still_here = crate::util::path_eq(&pane.path, &dest);
                match result {
                    Ok(file) => {
                        let label = fs::display_name(&file);
                        window.push_notification(trf("Архив создан: {}", &[&label]), cx);
                        if still_here {
                            pane.selected = HashSet::from([label.clone()]);
                            pane.pending_select = Some(label);
                            pane.reveal = true;
                        }
                    }
                    Err(e) if folderfox_archive::is_cancelled(&e) => {
                        window.push_notification(trf("Создание архива отменено: {}", &[&name]), cx)
                    }
                    Err(e) => window.push_notification(trf("Не удалось создать архив: {}", &[&crate::i18n::say(&e)]), cx),
                }
                if still_here {
                    pane.reload(cx);
                }
            });
        })
        .detach();
    }

    fn open_name_dialog(&mut self, mode: NameMode, window: &mut Window, cx: &mut Context<Self>) {
        let (title, initial, ok_label, select_stem) = match &mode {
            NameMode::Rename(path) => {
                let name = fs::display_name(path);
                let is_dir = self
                    .listing
                    .entries
                    .iter()
                    .find(|e| self.entry_path(e) == *path)
                    .map(|e| e.is_dir)
                    .unwrap_or(false);
                let stem_end = if is_dir {
                    name.len()
                } else {
                    name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len())
                };
                (tr("Переименовать"), name, tr("Переименовать"), Some(stem_end))
            }
            NameMode::NewFolder => {
                let name = tr("Новая папка").to_string();
                let len = name.len();
                (tr("Новая папка"), name, tr("Создать"), Some(len))
            }
            NameMode::MoveToNewFolder(_) => {
                let name = tr("Новая папка").to_string();
                let len = name.len();
                (tr("Новая папка из выделения"), name, tr("Создать"), Some(len))
            }
            NameMode::NewFile(kind) => {
                let name = crate::new_file::default_name(kind);
                let stem_end = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
                (tr("Новый файл"), name, tr("Создать"), Some(stem_end))
            }
        };
        let whole = matches!(mode, NameMode::Rename(_)).then(|| initial.clone());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        self._name_sub = Some(cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.commit_name(None, window, cx);
            }
        }));
        self.name_input = Some(input.clone());
        // A new dialog: a name still being made for a closed one is not its.
        self.name_busy = false;
        self.name_mode = mode;

        let pane = cx.entity().downgrade();
        let first_render = Cell::new(true);
        let id = window.open_centered(cx, move |dialog, window, cx| {
            if first_render.replace(false) {
                input.update(cx, |st, cx| {
                    st.focus(window, cx);
                    if let Some(end) = select_stem {
                        st.set_selections(vec![(0..end, false)], cx);
                    }
                });
            }
            let pane = pane.clone();
            // However it closes (Cancel, Esc, OK), this dialog's state goes:
            // a late answer then finds nothing of it. Not every way of closing
            // calls on_close, so Esc and Cancel clear it themselves.
            let mine = input.entity_id();
            let forget = {
                let pane = pane.clone();
                move |cx: &mut App| {
                    let _ = pane.update(cx, |pane, _| pane.forget_name_dialog(mine));
                }
            };
            let (on_esc, on_closed, on_cancel_btn) = (forget.clone(), forget.clone(), forget);
            let pane_enter = pane.clone();
            dialog
                .title(title)
                .w(crate::ui::s(420.))
                .on_ok(move |_, window, cx| {
                    let _ = pane_enter.update(cx, |pane, cx| pane.commit_name(None, window, cx));
                    false
                })
                .on_cancel(move |_, _, cx| {
                    on_esc(cx);
                    true
                })
                .on_close(move |_, _, cx| on_closed(cx))
                // The whole old name, wrapped: the field may not show the part
                // that tells two long names apart.
                .when_some(whole.clone(), |d, name| {
                    d.child(div().text_xs().text_color(cx.theme().muted_foreground).mb_1().child(trf("Сейчас: {}", &[&name])))
                })
                .child(div().child(Input::new(&input)).when(whole.is_some(), |field| {
                    use gpui_kit::component::input::{IndentInline, OutdentInline};
                    // Single-line inputs propagate these actions to the root's focus traversal.
                    let pane = pane.clone();
                    let advance = move |backwards, window: &mut Window, cx: &mut App| {
                        cx.stop_propagation();
                        let _ = pane.update(cx, |pane, cx| {
                            if pane.name_input.as_ref().is_some_and(|i| i.entity_id() == mine) {
                                pane.commit_name(Some(backwards), window, cx);
                            }
                        });
                    };
                    let next = advance.clone();
                    field
                        .on_action(move |_: &IndentInline, window, cx| next(false, window, cx))
                        .on_action(move |_: &OutdentInline, window, cx| advance(true, window, cx))
                }))
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("name-cancel").label(tr("Отмена")).on_click(move |_, window, cx| {
                                on_cancel_btn(cx);
                                window.close_dialog(cx);
                            }),
                        )
                        .child(Button::new("name-ok").primary().label(ok_label).on_click(
                            move |_, window, cx| {
                                let _ = pane.update(cx, |pane, cx| pane.commit_name(None, window, cx));
                            },
                        )),
                )
        });
        self.name_dialog = Some(id);
    }

    /// Forgets the name dialog of `input` once it is closed (any way).
    fn forget_name_dialog(&mut self, input: EntityId) {
        if self.name_input.as_ref().is_some_and(|i| i.entity_id() == input) {
            self.name_input = None;
            self._name_sub = None;
            self.name_dialog = None;
            self.name_busy = false;
        }
    }

    /// Closes the name dialog (by its id) and forgets it.
    fn close_name_dialog(&mut self, window: &mut Window, cx: &mut App) {
        use gpui_kit::component::WindowExt as _;
        if let Some(id) = self.name_dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
        self.name_input = None;
        self._name_sub = None;
    }

    // Capture the neighbour before the rename can change the sort order.
    fn rename_neighbor(&self, old: &Path, backwards: bool) -> Option<(String, PathBuf)> {
        let listing = &self.listing;
        let matches_old = |&r: &usize| listing.entry(r).is_some_and(|e| self.entry_path(e) == old);
        let row = self.cursor.filter(matches_old).or_else(|| (0..listing.rows.len()).find(matches_old))?;
        let next = if self.in_timeline() {
            self.timeline_target(if backwards { Move::Left } else { Move::Right }, Some(row))
        } else if backwards {
            row.checked_sub(1)?
        } else {
            row + 1
        };
        let entry = listing.entry(next)?;
        (next != row).then(|| (entry.key(), self.entry_path(entry)))
    }

    fn continue_rename(&mut self, target: Option<(String, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        self.focus(window, cx);
        if let Some((key, path)) = target
            && let Some(&row) = self.listing.row_index.get(&key)
            && self.listing.entry(row).is_some_and(|e| self.entry_path(e) == path)
        {
            self.set_cursor(row, false, cx);
            if self.pending_select.is_some() {
                self.pending_select = Some(key);
            }
            self.on_rename(&Rename, window, cx);
        }
    }

    fn commit_name(&mut self, backwards: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        if self.name_busy {
            return;
        }
        let Some(input) = self.name_input.clone() else { return };
        let typed = input.read(cx).value().to_string();
        let mut name = if cfg!(windows) { typed.trim().to_owned() } else { typed.clone() };
        let mut target = None;
        if let NameMode::Rename(old) = &self.name_mode {
            let original = fs::display_name(old);
            target = backwards.and_then(|back| self.rename_neighbor(old, back));
            // Tabbing past an existing Unix name must never rewrite it.
            if typed != original && crate::settings::General::get(cx).sanitize_rename {
                name = sanitize_filename(&name);
            }
            if typed == original || name == original {
                self.close_name_dialog(window, cx);
                self.continue_rename(target, window, cx);
                return;
            }
        }
        let segments = match &self.name_mode {
            NameMode::NewFolder | NameMode::NewFile(_) if on_disk(&self.path) => parse_path_chain(&name),
            _ => valid_item_name(&name).then(|| vec![name.clone()]),
        };
        let Some(segments) = segments else {
            window.push_notification(tr("Недопустимое имя"), cx);
            return;
        };
        let select_key = segments[0].clone();
        self.name_busy = true;
        let asked = self.name_input.as_ref().map(|i| i.entity_id());
        let (mode, dir, wanted) = (self.name_mode.clone(), self.path.clone(), name.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn({
                let (mode, dir) = (mode.clone(), dir.clone());
                async move {
                    match &mode {
                        NameMode::Rename(old) if crate::cloud_vfs::is_cloud(old) => {
                            crate::cloud_vfs::rename_path(old, &wanted)
                        }
                        NameMode::NewFolder if crate::cloud_vfs::is_cloud(&dir) => {
                            crate::cloud_vfs::new_folder(&dir, &wanted)
                        }
                        NameMode::Rename(old) if fs::archive::is_inside(old) => {
                            let (arc, inner) = fs::archive::split(old).ok_or_else(|| tr("не архив").to_string())?;
                            fs::archive::rename_inner(&arc, &inner, &wanted, &folderfox_archive::NoObserver).map(|_| ())
                        }
                        _ => make_name(&mode, &dir, &wanted).map_err(|e| e.to_string()),
                    }
                }
            })
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The dialog may have been closed and another opened meanwhile:
                // that one is left alone.
                let same = this.name_input.as_ref().map(|i| i.entity_id()) == asked;
                if same {
                    this.name_busy = false;
                }
                match result {
                    Ok(()) => {
                        read_ahead_invalidate_with_children(&dir);
                        if same {
                            this.close_name_dialog(window, cx);
                        }
                        if let NameMode::MoveToNewFolder(sources) = &mode {
                            let dest = dir.join(&name);
                            this.run_op(FileOp::Move, sources.clone(), Some(dest), window, cx);
                        }
                        // Gone to another folder meanwhile: nothing to select here.
                        if !crate::util::path_eq(&this.path, &dir) {
                            return;
                        }
                        if !same {
                            this.reload(cx);
                            return;
                        }
                        let key = match (&mode, this.search.is_some()) {
                            (NameMode::Rename(old), true) => old.with_file_name(&name).to_string_lossy().into_owned(),
                            _ => select_key.clone(),
                        };
                        this.selected = HashSet::from([key.clone()]);
                        this.pending_select = Some(key);
                        this.reload(cx);
                        this.reveal = true;
                        this.refresh_sel_stats();
                        this.continue_rename(target, window, cx);
                    }
                    Err(e) => window.push_notification(trf("Ошибка: {}", &[&crate::i18n::say(&e)]), cx),
                }
            });
        })
        .detach();
    }
}
