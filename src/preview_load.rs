//! Choosing and loading the content of the previewed item.

use super::*;

/// Maximum number of direct entries displayed in the folder preview list.
pub(super) const FOLDER_PREVIEW_LIMIT: usize = 25;
/// Maximum number of folders whose preview entry lists are kept in memory.
const FOLDER_PREVIEW_CACHE_KEEP: usize = 64;
/// File extensions eligible for live-tail auto-refresh in the preview pane.
pub(super) const LIVE_TAIL_EXTS: &[&str] = &["log", "out", "txt", "jsonl", "ndjson"];
/// Poll interval for detecting growth/modification of live-tailed log/text files.
pub(super) const LIVE_TAIL_POLL: Duration = Duration::from_millis(500);

/// Compact entry metadata shown under the type breakdown in folder preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FolderPreviewItem {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

type FolderPreviewCacheEntry = (PathBuf, Vec<FolderPreviewItem>, usize);

static FOLDER_PREVIEW_CACHE: Mutex<Vec<FolderPreviewCacheEntry>> = Mutex::new(Vec::new());

/// Sorts direct folder entries (directories first alphabetically, then files
/// largest-first with alphabetical tie-break) and caps the list to `limit`.
/// Returns `(shown, omitted_count)`.
pub(super) fn sort_and_cap_folder_entries(
    mut entries: Vec<Entry>,
    limit: usize,
) -> (Vec<FolderPreviewItem>, usize) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                if a.is_dir {
                    a.name_lower.cmp(&b.name_lower)
                } else {
                    b.size.cmp(&a.size).then_with(|| a.name_lower.cmp(&b.name_lower))
                }
            })
            .then_with(|| a.name.cmp(&b.name))
    });
    let total = entries.len();
    let shown = entries
        .into_iter()
        .take(limit)
        .map(|e| FolderPreviewItem {
            name: e.name,
            is_dir: e.is_dir,
            size: e.size,
        })
        .collect::<Vec<_>>();
    let omitted = total.saturating_sub(shown.len());
    (shown, omitted)
}

fn store_folder_preview_entries(dir: PathBuf, items: Vec<FolderPreviewItem>, omitted: usize) {
    let mut cache = FOLDER_PREVIEW_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|(p, _, _)| !crate::util::path_eq(p, &dir));
    cache.push((dir, items, omitted));
    let extra = cache.len().saturating_sub(FOLDER_PREVIEW_CACHE_KEEP);
    if extra > 0 {
        cache.drain(..extra);
    }
}

/// Returns cached direct entries for `dir` without performing any disk I/O.
pub(super) fn folder_preview_entries(dir: &Path) -> Option<(Vec<FolderPreviewItem>, usize)> {
    let cache = FOLDER_PREVIEW_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(p, _, _)| crate::util::path_eq(p, dir))
        .map(|(_, items, omitted)| (items.clone(), *omitted))
}

/// Whether `ext` (without leading dot) is a text/log format suitable for live-tail.
pub(super) fn is_live_tail_ext(ext: &str) -> bool {
    LIVE_TAIL_EXTS
        .iter()
        .any(|candidate| ext.eq_ignore_ascii_case(candidate))
}

impl Preview {
    /// Runs `load` in the background and shows its result.
    pub(super) fn load<T: Send + 'static>(
        &mut self,
        delay: bool,
        load: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let load = move || {
            prof_scope!("preview load");
            let _span = crate::perf::span("preview_load");
            load()
        };
        self.set_content(Content::Loading);
        let (scope, generation) = (self.render_scope, self.generation);
        self._task = Some(cx.spawn(async move |this, cx| {
            if delay {
                // Arrow keys move fast; only load where the cursor settles.
                cx.background_executor().timer(Duration::from_millis(90)).await;
            }
            let loaded = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(load))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match loaded {
                    Ok(loaded) => done(this, loaded, cx),
                    Err(_) => this.set_content(Content::Note(tr("Файл не удалось прочитать").into())),
                }
                cx.notify();
            });
        }));
    }

    /// Renders the model in the background; one render at a time.
    pub(super) fn render_model(&mut self, cx: &mut Context<Self>) {
        let Content::Model(m) = &mut self.content else { return };
        if m.rendering {
            m.dirty = true;
            return;
        }
        m.rendering = true;
        let (mesh, view, generation) = (m.mesh.clone(), m.view, self.generation);
        cx.spawn(async move |this, cx| {
            let bgra = cx
                .background_spawn(async move { crate::model3d::render(&mesh, view, MODEL_PX, [190, 198, 212]) })
                .await;
            let image = to_image((MODEL_PX, MODEL_PX, bgra));
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    if let Some(image) = image {
                        cx.drop_image(image, None);
                    }
                    return;
                }
                let Content::Model(m) = &mut this.content else { return };
                if let Some(old) = std::mem::replace(&mut m.image, image) {
                    cx.drop_image(old, None);
                }
                let Content::Model(m) = &mut this.content else { return };
                m.rendering = false;
                if std::mem::take(&mut m.dirty) {
                    this.render_model(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_model(&mut self, mesh: crate::model3d::Mesh, cx: &mut Context<Self>) {
        let s = mesh.size();
        let info = trf("Треугольников: {} · {} × {} × {}", &[&mesh.tris.len(), &fs::decimal(f64::from(s[0]), 1), &fs::decimal(f64::from(s[1]), 1), &fs::decimal(f64::from(s[2]), 1)]);
        self.set_content(Content::Model(ModelState {
            mesh: Arc::new(mesh),
            view: Default::default(),
            image: None,
            info,
            rendering: false,
            dirty: false,
            drag: None,
        }));
        self.render_model(cx);
    }

    /// Renders the current PDF page in the background; one render at a time.
    fn render_pdf(&mut self, cx: &mut Context<Self>) {
        let Content::Pdf(p) = &mut self.content else { return };
        if p.rendering {
            p.dirty = true;
            return;
        }
        p.rendering = true;
        let (path, page, doc, scope, generation) = (p.path.clone(), p.page, p.doc, self.render_scope, self.generation);
        cx.spawn(async move |this, cx| {
            let page_image = cx
                .background_spawn(async move {
                    crate::preview_client::with_render_scope(scope, generation, || {
                        std::panic::catch_unwind(|| {
                            if doc {
                                viewers::docrender::render_page(&path, page, PAGE_PX)
                            } else {
                                viewers::pdf::render_page(&path, page, PAGE_PX)
                            }
                        })
                        .unwrap_or_else(|_| Err(tr("Страница не отрисовалась").into()))
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if page_image.as_ref().err().is_some_and(|e| crate::preview_client::is_stale_error(e)) {
                    // Stale page request: keep the image already shown.
                    let retry = {
                        let Content::Pdf(p) = &mut this.content else { return };
                        p.rendering = false;
                        std::mem::take(&mut p.dirty)
                    };
                    if retry {
                        this.render_pdf(cx);
                    }
                    return;
                }
                this.drop_detail();
                let Content::Pdf(p) = &mut this.content else { return };
                p.rendering = false;
                match page_image.ok().and_then(to_image) {
                    Some(image) => {
                        if let Some(old) = p.image.replace(image) {
                            cx.drop_image(old, None);
                        }
                    }
                    None => {
                        if let Some(old) = p.image.take() {
                            cx.drop_image(old, None);
                        }
                    }
                }
                let Content::Pdf(p) = &mut this.content else { return };
                if std::mem::take(&mut p.dirty) {
                    this.render_pdf(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn turn_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Content::Pdf(p) = &mut self.content else { return };
        let next = (p.page as isize + delta).clamp(0, p.pages.saturating_sub(1) as isize) as usize;
        if next != p.page {
            p.page = next;
            self.loupe = Loupe::default();
            self.drop_detail();
            self.render_pdf(cx);
            cx.notify();
        }
    }

    /// Starts showing frames of `player`: a loop picks up new ones.
    fn show_video(&mut self, player: crate::player::Player, poster: Option<Option<Arc<RenderImage>>>, cx: &mut Context<Self>) {
        // `poster`: Some for music (with its cover, if any), None for video.
        if self.quick && PreviewSettings::get(cx).look_autoplay {
            player.toggle_pause();
        }
        self.set_content(Content::Video(VideoState {
            player,
            audio: poster.is_some(),
            poster: poster.flatten(),
            image: None,
            seen: 0,
            shown_state: ShownControls::default(),
            frame_box: Default::default(),
            bar_box: Default::default(),
            scrubbing: false,
            volume: last_volume(),
        }));
        let generation = self.generation;
        self._task = Some(cx.spawn(async move |this, cx| {
            let mut poll_ms = 16u64;
            loop {
                cx.background_executor().timer(Duration::from_millis(poll_ms)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    let Content::Video(v) = &mut this.content else { return false };
                    let s = v.player.state();
                    poll_ms = if s.paused { 80 } else { 16 };
                    let frames = v.player.frames();
                    if frames == v.seen {
                        if v.shown_state.follow(&s, cx) {
                            v.volume = s.volume;
                        }
                        return true;
                    }
                    v.seen = frames;
                    if let Some(e) = v.player.error() {
                        let msg = if v.audio {
                            trf("Аудио не воспроизводится: {}", &[&crate::i18n::say(&e)])
                        } else {
                            trf("Видео не воспроизводится: {}", &[&crate::i18n::say(&e)])
                        };
                        this.set_content(Content::Note(msg.into()));
                        cx.notify();
                        return false;
                    }
                    if let Some(image) = v.player.take_frame().and_then(to_image)
                        && let Some(old) = v.image.replace(image)
                    {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Shows a file listed in the archive browser, with a way back.
    pub(super) fn open_in_archive(&mut self, path: PathBuf, entry: Entry, cx: &mut Context<Self>) {
        let (Content::Archive(view), Some(item)) = (&self.content, self.item.clone()) else { return };
        let back = (item.0, item.1, view.inner.clone());
        self.show_item(Some((path, entry)), cx);
        self.back = Some(back);
    }

    /// Back from a file of the archive browser to the archive.
    pub(super) fn back_to_archive(&mut self, cx: &mut Context<Self>) {
        let Some((path, entry, inner)) = self.back.take() else { return };
        self.show_item(Some((path.clone(), entry)), cx);
        self.pending_inner = Some((path, inner));
    }

    /// Whether the next picture shown keeps the current zoom and pan
    /// (DirectLook's locked view toggle).
    pub fn set_preserve_view_state(&mut self, preserve: bool) {
        self.preserve_view = preserve;
        if !preserve {
            self.preserved_loupe = None;
        }
    }

    /// Shows `item` while preserving the current picture's zoom/pan state.
    pub fn show_preserving_zoom(&mut self, item: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        self.set_preserve_view_state(true);
        self.show(item, cx);
    }

    /// Shows `item` (the active pane's cursor entry), loading in the background.
    pub fn show(&mut self, item: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        // Still on the archive a file of which is shown: stay on that file.
        let key = item.as_ref().map(|(p, e)| (p.clone(), e.modified));
        if let Some((p, e, _)) = &self.back {
            if key == Some((p.clone(), e.modified)) {
                return;
            }
            self.back = None;
        }
        self.show_item(item, cx);
    }

    pub(super) fn show_item(&mut self, item: Option<(PathBuf, Entry)>, cx: &mut Context<Self>) {
        let key = item.as_ref().map(|(p, e)| (p.clone(), e.modified));
        let forced = std::mem::take(&mut self.force_reload);
        if key == self.shown && !forced {
            return;
        }
        // If we are already walking this exact folder, don't cancel and restart
        // from scratch just because its mtime ticked (e.g. `.git`, active builds, logs).
        if let Some((path, entry)) = &item
            && entry.is_dir
            && self.shown.as_ref().is_some_and(|(p, _)| p == path)
            && matches!(&self.content, Content::Folder(stats) if !stats.lock().unwrap_or_else(|e| e.into_inner()).done)
        {
            self.shown = key;
            self.entry = Some(entry.clone());
            self.item = item;
            self.hex_mode = false;
            self.hex_path = None;
            return;
        }
        // An external edit of the file already shown keeps the reader in place
        // (text offset, active find query); another file starts at the top.
        let same_path = match (&self.shown, &key) {
            (Some((old, _)), Some((new, _))) => old == new,
            _ => false,
        };
        let saved_scroll = if same_path { Some(self.text_scroll.offset()) } else { None };
        let saved_stream_scroll = if same_path {
            match &self.content {
                Content::Stream(view) => Some(view.scroll.0.borrow().base_handle.offset()),
                _ => None,
            }
        } else {
            None
        };
        if same_path {
            self.pending_scroll = saved_scroll;
            self.pending_stream_scroll = saved_stream_scroll;
            self.find_follow = false;
        } else {
            self.pending_scroll = Some(Point::default());
            self.pending_stream_scroll = None;
            self.find_open = false;
            self.find_query.clear();
            self.find_matches.clear();
            self.find_text.clear();
            self.find_active = 0;
            self.find_follow = true;
            self.clear_find_input = true;
            self.hex_mode = false;
            self.hex_path = None;
        }
        self.back = None;
        self.pending_inner = None;
        self.shown = key;
        self.item = item.clone();
        self.info = Vec::new();
        // Stop the walk of a folder shown before.
        self._walk = None;
        self._task = None;
        let Some((path, entry)) = item else {
            self.entry = None;
            self.hex_path = None;
            self.set_content(Content::Empty);
            cx.notify();
            return;
        };
        #[cfg(windows)]
        if !entry.is_dir && folderfox_win::syncroots::is_placeholder_path(&path) {
            self.entry = Some(entry);
            self.hex_path = None;
            self.set_content(Content::Note(
                tr("Файл хранится только в облаке (плейсхолдер) — предпросмотр пропущен без скачивания").into(),
            ));
            cx.notify();
            return;
        }
        self.entry = Some(entry.clone());
        let settings = PreviewSettings::get(cx);
        let mut kind = Kind::of(&entry, &path);
        if kind == Kind::Markdown && !settings.on("markdown") {
            kind = Kind::Text;
        }
        // Files inside archives and on phones have no file system path: only
        // folders (listed through FolderFox) and shell thumbnails work there,
        // unless archive files are unpacked for the preview.
        let packed = fs::archive::split(&path).filter(|(_, inner)| !inner.is_empty());
        let loc = crate::location::Location::parse(&path);
        let virtual_path = entry.full().is_some()
            || matches!(loc, crate::location::Location::Shell(_))
            || packed.is_some();
        let can_hex = !entry.is_dir && !virtual_path && loc.is_on_disk();
        self.hex_path = can_hex.then(|| path.clone());
        if self.hex_mode && can_hex {
            self.load_hex(path, cx);
            cx.notify();
            return;
        }
        let unpack = packed.filter(|_| settings.archive_files && !entry.is_dir && entry.full().is_none());
        if !entry.is_dir && !virtual_path {
            let plugin_prefs = crate::settings::General::get(cx).plugins.clone();
            if crate::plugins::has_preview_plugin_for(&path, &plugin_prefs) {
                self.load_plugin_preview(path, entry, kind, plugin_prefs, cx);
                cx.notify();
                return;
            }
        }
        if virtual_path && unpack.is_none() && !matches!(kind, Kind::Folder | Kind::Shell) {
            kind = Kind::Shell;
        }
        if !settings.on(kind.key()) {
            self.set_content(Content::None);
            cx.notify();
            return;
        }
        let base_limit = settings.max_mb.saturating_mul(1 << 20);
        let effective_limit = kind.size_limit(base_limit).or_else(|| unpack.as_ref().and(Some(base_limit).filter(|&l| l > 0)));
        if let Some(limit) = effective_limit
            && entry.size > limit
        {
            self.set_content(Content::Note(
                trf("Файл больше {} — предпросмотр пропущен (Настройки → Предпросмотр)", &[&fs::format_size(limit)])
                .into(),
            ));
            cx.notify();
            return;
        }
        if let Some((arc, inner)) = unpack {
            let unpack_limit = if base_limit > 0 { base_limit } else { 4 << 30 };
            self.set_content(Content::Loading);
            let key = self.shown.clone();
            self._task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(90)).await;
                let file = cx
                    .background_spawn(async move {
                        std::panic::catch_unwind(|| unpack_for_preview(&arc, &inner, unpack_limit))
                            .unwrap_or_else(|_| Err(tr("Файл не удалось прочитать").into()))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.shown != key {
                        return;
                    }
                    match file {
                        Ok(file) => this.show_kind(file, entry, kind, false, cx),
                        Err(e) => this.set_content(Content::Note(trf("Не удалось распаковать: {}", &[&crate::i18n::say(&e)]).into())),
                    }
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }
        self.show_kind(path, entry, kind, virtual_path, cx);
        cx.notify();
    }

    /// Starts the view of `kind` for the file at `path` (a real file, or
    /// a virtual one when `virtual_path`).
    fn show_kind(&mut self, path: PathBuf, entry: Entry, kind: Kind, virtual_path: bool, cx: &mut Context<Self>) {
        let settings = PreviewSettings::get(cx);
        let ext = entry.ext;
        let theme = cx.theme();
        let dark = theme.is_dark();
        let fg = rgb_of(theme.foreground);
        match kind {
            Kind::Folder => self.show_folder(path, cx),
            Kind::Model => self.load(
                false,
                move || {
                    let generation = crate::preview_client::active_render_generation();
                    match crate::preview_client::load_model3d(&path, &ext, generation) {
                        Ok(tris) => crate::model3d::Mesh::new(tris),
                        Err(crate::preview_client::WorkerError::Unavailable) => crate::model3d::load(&path, &ext),
                        Err(e) => Err(e.to_string()),
                    }
                },
                |this, loaded, cx| match loaded {
                    Ok(mesh) => this.show_model(mesh, cx),
                    Err(e) => this.set_content(Content::Note(trf("Модель не открылась: {}", &[&crate::i18n::say(&e)]).into())),
                },
                cx,
            ),
            Kind::Step => self.load(
                false,
                move || viewers::step::load(&path),
                |this, (info, mesh), cx| {
                    this.info = info;
                    match mesh {
                        Ok(mesh) => this.show_model(mesh, cx),
                        Err(e) if crate::preview_client::is_stale_error(&e) => {}
                        Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                    }
                },
                cx,
            ),
            Kind::Pdf => self.load(
                true,
                move || viewers::pdf::info(&path).map(|i| (path, i)),
                |this, loaded, cx| match loaded {
                    Ok((path, (pages, info))) if pages > 0 => {
                        this.info = info;
                        this.set_content(Content::Pdf(PdfState {
                            path,
                            doc: false,
                            pages,
                            page: 0,
                            image: None,
                            rendering: false,
                            dirty: false,
                        }));
                        this.render_pdf(cx);
                    }
                    Ok((_, (_, info))) => {
                        this.info = info;
                        this.set_content(Content::Note(tr("Пустой документ PDF").into()));
                    }
                    Err(e) if crate::preview_client::is_stale_error(&e) => {}
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Svg => {
                let sharp = Sharp::Svg(path.clone());
                self.load_picture(move || viewers::svg::render(&path, PAGE_PX), Some(sharp), cx)
            }
            Kind::Figma => {
                let sharp = Sharp::Figma(path.clone());
                self.load_picture(move || viewers::figma::render(&path, PAGE_PX), Some(sharp), cx)
            }
            Kind::Psd => self.load_picture_or_thumb(path.clone(), move || viewers::psd::load(&path), cx),
            Kind::Raw => self.load_picture_or_thumb(path.clone(), move || viewers::raw::load(&path), cx),
            Kind::Font => {
                let color = [(fg >> 16) as u8, (fg >> 8) as u8, fg as u8];
                self.load_picture(move || viewers::font::load(&path, color), None, cx)
            }
            Kind::Image => {
                // Decoded here at full size for the loupe; files it
                // cannot read through system thumbnails.
                let thumb = path.clone();
                self.load(
                    true,
                    move || {
                        if is_modern_photo(&path) {
                            let generation = crate::preview_client::active_render_generation();
                            match crate::preview_client::decode_photo(&path, viewers::DETAIL_SIDE, generation) {
                                Ok((w, h, px, info)) => {
                                    let (shown, sharp) = split_picture((w, h, px));
                                    let (sw, sh, spx) = shown;
                                    let frames = image::RgbaImage::from_raw(sw, sh, spx)
                                        .map(|b| vec![image::Frame::new(b)])
                                        .unwrap_or_default();
                                    return Ok((frames, info, sharp));
                                }
                                Err(crate::preview_client::WorkerError::Unavailable) => {
                                    // Worker missing: legacy reader handles the fallback.
                                }
                                Err(crate::preview_client::WorkerError::Stale) => return Err(ImageLoadError::Stale),
                                Err(e) => return Err(ImageLoadError::Worker(e.to_string())),
                            }
                        }
                        match decode_image(&path) {
                            Ok(found) => Ok(found),
                            Err(_) => Err(ImageLoadError::Thumb(image_info(&path))),
                        }
                    },
                    move |this, loaded, cx| match loaded {
                        Ok((frames, info, sharp)) => {
                            this.info = info;
                            this.set_content(frames_to_image(frames).map(Content::Picture).unwrap_or(Content::None));
                            this.sharp = sharp;
                        }
                        Err(ImageLoadError::Stale) => {}
                        Err(ImageLoadError::Thumb(info)) => this.load_thumb(thumb, info, cx),
                        Err(ImageLoadError::Worker(e)) => {
                            this.set_content(Content::Note(crate::i18n::say(&e).into()))
                        }
                    },
                    cx,
                )
            }
            Kind::Archive => self.load(
                true,
                move || {
                    let overview = fs::archive::overview(&path).map_err(|e| e.to_string())?;
                    let entries = fs::archive::list(&path, "").map_err(|e| e.to_string())?;
                    Ok::<_, String>((path, overview, entries))
                },
                |this, loaded, cx| match loaded {
                    Ok((arc, overview, entries)) => {
                        this.set_content(Content::Archive(ArchiveView {
                            arc,
                            inner: String::new(),
                            overview,
                            entries: sorted(entries),
                            selected: None,
                        }));
                        // Back from one of its files: the folder it was in.
                        let pending = this.pending_inner.take();
                        if let (Some((p, inner)), Content::Archive(view)) = (pending, &this.content)
                            && p == view.arc
                            && !inner.is_empty()
                        {
                            this.archive_enter(inner, cx);
                        }
                    }
                    Err(e) => this.set_content(Content::Note(trf("Архив не открылся: {}", &[&crate::i18n::say(&e)]).into())),
                },
                cx,
            ),
            Kind::Office => {
                if cfg!(windows) && settings.office_system && crate::prevhandler::available(&ext) {
                    // Handlers start whole programs: only where the cursor settles.
                    self.set_content(Content::Loading);
                    self._task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(150)).await;
                        let _ = this.update(cx, |this, cx| {
                            let pending = path.clone();
                            this.set_content(Content::HandlerPending(path));
                            Self::schedule_in_window(cx, move |this, window, cx| {
                                if matches!(&this.content, Content::HandlerPending(current) if current == &pending) {
                                    this.start_handler(pending, window, cx);
                                    cx.notify();
                                }
                            });
                            cx.notify();
                        });
                    }));
                } else if viewers::docrender::EXTS.contains(&ext.as_str()) {
                    self.load_pages(path, ext, cx);
                } else {
                    self.load_document(path, ext, cx);
                }
            }
            Kind::Email => self.load(
                true,
                move || viewers::eml::load(&path),
                |this, loaded, cx| match loaded {
                    Ok(email) => {
                        this.set_content(Content::Email(email));
                        this.refresh_find(cx, false);
                    }
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Torrent => self.load(
                true,
                move || viewers::torrent::load(&path),
                |this, loaded, _cx| match loaded {
                    Ok(info) => this.set_content(Content::Torrent(info)),
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            ),
            Kind::Audio => {
                // Played through mpv too when it is there; tags and cover first.
                let play = settings.player && !virtual_path && crate::player::available();
                let file = path.clone();
                self.load(
                true,
                move || {
                    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
                    let (mut info, cover) = viewers::audio::load(&path)?;
                    #[cfg(target_os = "macos")]
                    if !virtual_path {
                        let missing = !info.iter().any(|(k, _)| k == tr("Длительность"))
                            || !info.iter().any(|(k, _)| k == tr("Битрейт"));
                        if missing {
                            merge_missing_info(&mut info, macos_afinfo_media_info(&path));
                        }
                    }
                    let (cover, sharp) = match cover.map(split_picture) {
                        Some((c, s)) => (Some(c), s),
                        None => (None, None),
                    };
                    Ok::<_, String>((info, cover, sharp))
                },
                move |this, loaded, cx| match loaded {
                    Ok((info, cover, sharp)) => {
                        this.info = info;
                        let cover = cover.and_then(to_image);
                        if play {
                            match crate::player::Player::open(&file, last_volume(), false) {
                                Ok(player) => return this.show_video(player, Some(cover), cx),
                                Err(e) => this.info.push((tr("Плеер").into(), crate::i18n::say(&e))),
                            }
                        }
                        this.set_content(match cover {
                            Some(image) => Content::Picture(image),
                            None => Content::None,
                        });
                        this.sharp = sharp;
                    }
                    Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                },
                cx,
            )
            }
            Kind::Video => {
                let (p, key) = (path.clone(), self.shown.clone());
                if settings.player && !virtual_path && crate::player::available() {
                    // Only where the cursor settles: each player is a whole mpv.
                    self.set_content(Content::Loading);
                    let video = path;
                    self._task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(150)).await;
                        let _ = this.update(cx, |this, cx| {
                            match crate::player::Player::open(&video, last_volume(), true) {
                                Ok(player) => this.show_video(player, None, cx),
                                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
                            }
                            cx.notify();
                        });
                    }));
                } else {
                    if settings.player && !crate::player::available() {
                        self.info.push((tr("Плеер").into(), tr("для воспроизведения установите mpv (libmpv)").into()));
                    }
                    self.load_thumb(path, Vec::new(), cx);
                }
                // Details arrive separately from the frame.
                cx.spawn(async move |this, cx| {
                    let info = cx
                        .background_spawn(async move {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| media_info(&p))).unwrap_or_default()
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.shown != key {
                            return;
                        }
                        // After a note the frame loader may have added.
                        let notes: Info = std::mem::take(&mut this.info);
                        this.info = info;
                        this.info.extend(notes);
                        cx.notify();
                    });
                })
                .detach();
            }
            Kind::Exe => {
                let (p, key) = (path.clone(), self.shown.clone());
                self.load_thumb(path, Vec::new(), cx);
                cx.spawn(async move |this, cx| {
                    let info = cx
                        .background_spawn(async move {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| viewers::exe::info(&p)))
                                .unwrap_or_else(|_| Err(tr("Файл не удалось прочитать").into()))
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.shown != key {
                            return;
                        }
                        match info {
                            Ok(info) => this.info = info,
                            Err(e) => this.info = vec![(tr("Программа").into(), crate::i18n::say(&e))],
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            Kind::Text | Kind::Markdown => self.load_text(
                path,
                ext,
                kind == Kind::Markdown,
                !virtual_path,
                &settings,
                dark,
                cx,
            ),
            Kind::Shell => {
                // Unknown files: text if it looks like text, else the thumbnail.
                if settings.on("text") && !virtual_path {
                    self.load_text(path, ext, false, true, &settings, dark, cx);
                } else {
                    self.load_thumb(path, Vec::new(), cx);
                }
            }
        }
    }

    fn show_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if let Some(stats) = cached_stats(&path) {
            self.set_content(Content::Folder(stats));
            if folder_preview_entries(&path).is_none() {
                let list_path = path.clone();
                let generation = self.generation;
                self._task = Some(cx.spawn(async move |this, cx| {
                    let scan_path = list_path.clone();
                    let loaded = cx
                        .background_spawn(async move {
                            fs::list_dir(&scan_path)
                                .ok()
                                .map(|entries| sort_and_cap_folder_entries(entries, FOLDER_PREVIEW_LIMIT))
                        })
                        .await;
                    if let Some((items, omitted)) = loaded {
                        store_folder_preview_entries(list_path, items, omitted);
                        let _ = this.update(cx, |this, cx| {
                            if this.generation == generation {
                                cx.notify();
                            }
                        });
                    }
                }));
            }
            return;
        }
        let stats = Arc::new(Mutex::new(FolderStats::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        self._walk = Some(Cancel(cancel.clone()));
        self.set_content(Content::Folder(stats.clone()));
        let walk_stats = stats.clone();
        let list_cancel = cancel.clone();
        let list_path = path.clone();
        if std::thread::Builder::new()
            .name("folderfox-folder-size".into())
            .spawn(move || {
                if !list_cancel.load(Ordering::Relaxed)
                    && let Ok(entries) = fs::list_dir(&list_path)
                {
                    let (items, omitted) = sort_and_cap_folder_entries(entries, FOLDER_PREVIEW_LIMIT);
                    store_folder_preview_entries(list_path, items, omitted);
                }
                walk(path, walk_stats, cancel);
            })
            .is_err()
        {
            stats.lock().unwrap_or_else(|e| e.into_inner()).done = true;
            return;
        }
        // Redraw the counters while the walk runs.
        self._task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let done = stats.lock().unwrap_or_else(|e| e.into_inner()).done;
                if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                    break;
                }
            }
        }));
    }

    fn load_picture(
        &mut self,
        load: impl FnOnce() -> Result<(Bgra, Info), String> + Send + 'static,
        sharp: Option<Sharp>,
        cx: &mut Context<Self>,
    ) {
        self.load(
            true,
            move || {
                load().map(|(bgra, info)| {
                    let (bgra, own) = split_picture(bgra);
                    (bgra, info, own)
                })
            },
            move |this, loaded, _| match loaded {
                Ok((bgra, info, own)) => {
                    this.info = info;
                    this.set_content(to_image(bgra).map(Content::Picture).unwrap_or(Content::None));
                    this.sharp = sharp.or(own);
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
            },
            cx,
        );
    }

    /// Own reader first; if it fails, the shell thumbnail with the error noted.
    fn load_picture_or_thumb(
        &mut self,
        path: PathBuf,
        load: impl FnOnce() -> Result<(Bgra, Info), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.load(
            true,
            move || {
                load().map(|(bgra, info)| {
                    let (bgra, sharp) = split_picture(bgra);
                    (bgra, info, sharp)
                })
            },
            move |this, loaded, cx| match loaded {
                Ok((bgra, info, sharp)) => {
                    this.info = info;
                    this.set_content(to_image(bgra).map(Content::Picture).unwrap_or(Content::None));
                    this.sharp = sharp;
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.load_thumb(path, vec![(tr("Предпросмотр").into(), crate::i18n::say(&e))], cx),
            },
            cx,
        );
    }

    fn load_thumb(&mut self, path: PathBuf, info: Info, cx: &mut Context<Self>) {
        self.info.extend(info);
        self.set_content(Content::Loading);
        self._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(90)).await;
            let image = if crate::cloud_vfs::is_cloud(&path) {
                cloud_thumbnail(path.clone(), PREVIEW_THUMB, ThumbTask::untracked()).await
            } else {
                thumbnail(path.clone(), PREVIEW_THUMB).await
            };
            let _ = this.update(cx, |this, cx| {
                let found = image.is_some();
                this.set_content(match image {
                    Some(i) => {
                        let s = i.size(0);
                        let icon = i.as_bytes(0).is_some_and(|b| looks_like_icon(s.width.0 as u32, s.height.0 as u32, b));
                        if icon { Content::Icon(i) } else { Content::Picture(i) }
                    }
                    None => Content::None,
                });
                if found && thumb_grows(&path) && matches!(this.content, Content::Picture(_)) {
                    this.sharp = Some(Sharp::Thumb(path));
                }
                cx.notify();
            });
        }));
    }

    fn load_text(
        &mut self,
        path: PathBuf,
        ext: String,
        markdown: bool,
        is_local: bool,
        settings: &PreviewSettings,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let highlight = settings.on("highlight") && !markdown;
        let shell = settings.on("shell");
        let thumb_path = path.clone();
        let tail_enabled = is_local
            && !markdown
            && is_live_tail_ext(&ext)
            && fs::archive::split(&path).is_none()
            && crate::location::Location::parse(&path).is_on_disk();
        let tail_path = path.clone();
        let tail_ext = ext.clone();
        self.load(
            true,
            move || {
                if !markdown {
                    let known = TEXT_EXTS.contains(&ext.as_str()) || is_text_name(&path);
                    if let viewers::textstream::Open::Stream(s) = viewers::textstream::open(&path, known, STREAM_MIN) {
                        return Loaded::Stream(s);
                    }
                }
                let Some((text, truncated)) = read_text(&path, &ext) else { return Loaded::Nothing };
                if !markdown && matches!(ext.as_str(), "csv" | "tsv") {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let delimiter = sniff_delimiter(&text, &ext);
                    return Loaded::Sheet(delimited_sheet(&name, &text, delimiter));
                }
                let spans = if highlight {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    viewers::code::highlight(&text, &name, &ext, dark).map(Arc::new)
                } else {
                    None
                };
                Loaded::Text((text, truncated), spans)
            },
            move |this, loaded, cx| match loaded {
                Loaded::Stream(stream) => this.show_stream(stream, cx),
                Loaded::Text((text, truncated), _) if markdown => {
                    let state = cx.new(|cx| TextViewState::markdown(&text, cx));
                    this.set_content(Content::Markdown { truncated, state });
                    if let Content::Markdown { state, .. } = &this.content {
                        let state = state.clone();
                        let sub = cx.observe(&state, |this, state, cx| {
                            let current =
                                matches!(&this.content, Content::Markdown { state: cur, .. } if cur.entity_id() == state.entity_id());
                            if !current {
                                return;
                            }
                            let rendered = state.read(cx).rendered_text().as_str().to_string();
                            if rendered == this.find_text {
                                return;
                            }
                            this.refresh_find(cx, this.find_follow);
                        });
                        this._markdown_sub = Some(sub);
                    }
                    this.refresh_find(cx, false);
                }
                Loaded::Text((text, truncated), spans) => {
                    this.set_content(Content::Text { text: text.into(), truncated, spans });
                    this.refresh_find(cx, false);
                    if tail_enabled {
                        let generation = this.generation;
                        this.start_live_tail(tail_path, tail_ext, highlight, dark, generation, cx);
                    }
                }
                Loaded::Sheet(sheet) => {
                    this.set_content(Content::Document { doc: viewers::office::Doc::Sheets(vec![sheet]), sheet: 0 });
                    this.refresh_find(cx, false);
                }
                Loaded::Nothing if shell => this.load_thumb(thumb_path, Vec::new(), cx),
                Loaded::Nothing => this.set_content(Content::None),
            },
            cx,
        );
    }

    /// Watches a local text/log file for growth or edits while it stays shown
    /// in `Content::Text`, polling at `LIVE_TAIL_POLL`. Owned by `self._task`
    /// so switching targets or closing the preview cancels it immediately.
    fn start_live_tail(
        &mut self,
        path: PathBuf,
        ext: String,
        highlight: bool,
        dark: bool,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let mut last_len = self.entry.as_ref().map(|e| e.size).unwrap_or(0);
        let mut last_mtime = self.entry.as_ref().and_then(|e| e.modified);
        let mut nothing_streak = 0u8;
        // Seed initial state from disk metadata when available.
        let initial_path = path.clone();
        self._task = Some(cx.spawn(async move |this, cx| {
            if let Ok(meta) = cx
                .background_spawn(async move { std::fs::metadata(&initial_path) })
                .await
            {
                last_len = meta.len();
                last_mtime = meta.modified().ok();
            }
            loop {
                cx.background_executor().timer(LIVE_TAIL_POLL).await;
                let probe_path = path.clone();
                let meta = cx
                    .background_spawn(async move { std::fs::metadata(&probe_path) })
                    .await;
                let Ok(meta) = meta else {
                    // File may be temporarily absent during rotation; stay idle.
                    let alive = this.update(cx, |this, _| {
                        this.generation == generation
                            && !this.hex_mode
                            && matches!(this.content, Content::Text { .. })
                            && this
                                .shown
                                .as_ref()
                                .is_some_and(|(p, _)| crate::util::path_eq(p, &path))
                    });
                    if !matches!(alive, Ok(true)) {
                        return;
                    }
                    continue;
                };
                let new_len = meta.len();
                let new_mtime = meta.modified().ok();
                if new_len == last_len && new_mtime == last_mtime {
                    let alive = this.update(cx, |this, _| {
                        this.generation == generation
                            && !this.hex_mode
                            && matches!(this.content, Content::Text { .. })
                            && this
                                .shown
                                .as_ref()
                                .is_some_and(|(p, _)| crate::util::path_eq(p, &path))
                    });
                    if !matches!(alive, Ok(true)) {
                        return;
                    }
                    continue;
                }
                let read_path = path.clone();
                let read_ext = ext.clone();
                let refreshed = cx
                    .background_spawn(async move {
                        if new_len >= STREAM_MIN {
                            let known = TEXT_EXTS.contains(&read_ext.as_str()) || is_text_name(&read_path);
                            if let viewers::textstream::Open::Stream(s) =
                                viewers::textstream::open(&read_path, known, STREAM_MIN)
                            {
                                return Loaded::Stream(s);
                            }
                        }
                        let Some((text, truncated)) = read_text(&read_path, &read_ext) else {
                            return Loaded::Nothing;
                        };
                        let spans = if highlight {
                            let name = read_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default();
                            viewers::code::highlight(&text, &name, &read_ext, dark).map(Arc::new)
                        } else {
                            None
                        };
                        Loaded::Text((text, truncated), spans)
                    })
                    .await;
                let keep_polling = this.update(cx, |this, cx| {
                    if this.generation != generation
                        || this.hex_mode
                        || !matches!(this.content, Content::Text { .. })
                        || !this
                            .shown
                            .as_ref()
                            .is_some_and(|(p, _)| crate::util::path_eq(p, &path))
                    {
                        return false;
                    }
                    let saved_scroll = this.text_scroll.offset();
                    match refreshed {
                        Loaded::Stream(stream) => {
                            last_len = new_len;
                            last_mtime = new_mtime;
                            this.shown = Some((path.clone(), new_mtime));
                            if let Some(entry) = &mut this.entry {
                                entry.size = new_len;
                                entry.modified = new_mtime;
                            }
                            this.pending_scroll = Some(saved_scroll);
                            this.show_stream(stream, cx);
                            cx.notify();
                            false
                        }
                        Loaded::Text((text, truncated), spans) => {
                            nothing_streak = 0;
                            last_len = new_len;
                            last_mtime = new_mtime;
                            this.shown = Some((path.clone(), new_mtime));
                            if let Some(entry) = &mut this.entry {
                                entry.size = new_len;
                                entry.modified = new_mtime;
                            }
                            this.pending_scroll = Some(saved_scroll);
                            this.set_content(Content::Text {
                                text: text.into(),
                                truncated,
                                spans,
                            });
                            this.refresh_find(cx, false);
                            cx.notify();
                            true
                        }
                        Loaded::Nothing => {
                            nothing_streak = nothing_streak.saturating_add(1);
                            nothing_streak < 3
                        }
                        Loaded::Sheet(_) => true,
                    }
                });
                if !matches!(keep_polling, Ok(true)) {
                    return;
                }
            }
        }));
    }

    /// Shows the preview a plugin renders for a file extension it handles,
    /// falling back to the built-in preview on any plugin error.
    fn load_plugin_preview(
        &mut self,
        path: PathBuf,
        entry: Entry,
        kind: Kind,
        prefs: crate::plugins::Prefs,
        cx: &mut Context<Self>,
    ) {
        let key = self.shown.clone();
        let request_path = path.clone();
        self.load(
            true,
            move || crate::plugins::request_preview(&request_path, PLUGIN_PREVIEW_BYTES, &prefs),
            move |this, loaded, cx| {
                if this.shown != key {
                    return;
                }
                match loaded {
                    Some(Ok(preview)) => {
                        let crate::plugins::PluginPreview { plugin_name, title, body, properties, truncated } = preview;
                        let mut text = String::new();
                        let title = title.trim();
                        if !title.is_empty() {
                            text.push_str(title);
                            text.push_str("\n\n");
                        }
                        text.push_str(&body);
                        let mut info = properties;
                        info.push((tr("Плагин").into(), plugin_name));
                        if truncated {
                            info.push((tr("Примечание").into(), tr("Плагин показал только начало файла").into()));
                        }
                        this.info = info;
                        this.set_content(Content::Text { text: text.into(), truncated, spans: None });
                        this.refresh_find(cx, false);
                    }
                    Some(Err(_)) | None => this.show_builtin_or_skip(path, entry, kind, cx),
                }
            },
            cx,
        );
    }

    /// Runs the built-in preview for `kind` while still honoring the user's
    /// enabled-type toggles and per-kind size limit.
    fn show_builtin_or_skip(&mut self, path: PathBuf, entry: Entry, kind: Kind, cx: &mut Context<Self>) {
        let settings = PreviewSettings::get(cx);
        if !settings.on(kind.key()) {
            self.set_content(Content::None);
            return;
        }
        let base_limit = settings.max_mb.saturating_mul(1 << 20);
        if let Some(limit) = kind.size_limit(base_limit)
            && entry.size > limit
        {
            self.set_content(Content::Note(
                trf("Файл больше {} — предпросмотр пропущен (Настройки → Предпросмотр)", &[&fs::format_size(limit)])
                    .into(),
            ));
            return;
        }
        self.show_kind(path, entry, kind, false, cx);
    }

    /// Loads the start of the current local file as a hex + ASCII dump.
    fn load_hex(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load(
            false,
            move || viewers::hex::load_slice(&path, 0, viewers::hex::DEFAULT_LIMIT),
            |this, loaded, _| match loaded {
                Ok((text, total, truncated)) => {
                    this.set_content(Content::Hex { text: text.into(), total, truncated });
                }
                Err(e) => this.set_content(Content::Note(crate::i18n::say(&e).into())),
            },
            cx,
        );
    }

    /// Switches the current local file between its normal preview and hex.
    pub(super) fn toggle_hex(&mut self, cx: &mut Context<Self>) {
        if self.hex_path.is_none() {
            return;
        }
        self.hex_mode = !self.hex_mode;
        self.text_scroll.set_offset(Point::default());
        self.force_reload = true;
        let item = self.item.clone();
        let back = self.back.take();
        self.show_item(item, cx);
        self.back = back;
        cx.notify();
    }

    /// Shows a streamed text file; a task repaints it while it is indexed.
    pub(super) fn show_stream(&mut self, stream: Arc<viewers::textstream::TextStream>, cx: &mut Context<Self>) {
        let watched = stream.clone();
        let mut last_lines = watched.lines();
        let mut last_done = watched.is_done();
        let mut last_pending = watched.pending();
        let mut last_loaded = watched.blocks_loaded();
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let busy = !watched.is_done() || watched.pending() > 0 || watched.blocks_loaded() == 0;
                let wait = if busy { 80 } else { 1000 };
                cx.background_executor().timer(Duration::from_millis(wait)).await;
                let w = watched.clone();
                let changed = cx.background_spawn(async move { w.refresh() }).await;
                let lines = watched.lines();
                let done = watched.is_done();
                let pending = watched.pending();
                let loaded = watched.blocks_loaded();
                let dirty = changed
                    || lines != last_lines
                    || done != last_done
                    || pending != last_pending
                    || loaded != last_loaded;
                last_lines = lines;
                last_done = done;
                last_pending = pending;
                last_loaded = loaded;
                if dirty && this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.set_content(Content::Stream(StreamView {
            stream,
            scroll: UniformListScrollHandle::new(),
            search_input: None,
            search_sub: None,
            search_status: None,
            current_match: None,
            _search_task: None,
            _search_cancel: None,
            _poll: poll,
        }));
        Self::schedule_in_window(cx, |this, window, cx| this.ensure_stream_input(window, cx));
    }

    /// Runs `f` with this entity's own window once it has one (possibly after
    /// the first render), keeping window-bound setup out of `render`.
    fn schedule_in_window(
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let task = cx.spawn(async move |this, cx| {
            let mut f = Some(f);
            loop {
                if this.update(cx, |_, _| {}).is_err() {
                    return;
                }
                if this.update_in(cx, |_, _, _| {}).is_ok() {
                    if let Some(f) = f.take() {
                        let _ = this.update_in(cx, |this, window, cx| f(this, window, cx));
                    }
                    return;
                }
                cx.background_executor().timer(Duration::from_millis(16)).await;
            }
        });
        task.detach();
    }

    /// Ensures `StreamView` has its lazy search/jump `InputState` once a `Window` is available.
    pub(super) fn ensure_stream_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Content::Stream(view) = &mut self.content else { return };
        if view.search_input.is_some() {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Поиск или :строка…")));
        let sub = cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let query = input.read(cx).value().to_string();
                this.stream_submit_query(&query, false, cx);
            }
        });
        view.search_input = Some(input);
        view.search_sub = Some(sub);
        cx.notify();
    }

    pub(super) fn stream_submit_query(&mut self, query: &str, backwards: bool, cx: &mut Context<Self>) {
        let trimmed = query.trim();
        let Content::Stream(view) = &mut self.content else { return };
        if let Some(cancel) = view._search_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        view._search_task = None;
        if trimmed.is_empty() {
            view.current_match = None;
            view.search_status = None;
            cx.notify();
            return;
        }
        if let Some(rest) = trimmed.strip_prefix(':')
            && let Ok(num) = rest.trim().parse::<usize>()
        {
            let total = view.stream.lines();
            if total > 0 {
                let target = num.saturating_sub(1).min(total - 1);
                view.current_match = Some(target);
                view.search_status = Some(trf("Строка {}", &[&(target + 1)]));
                view.scroll.scroll_to_item(target, ScrollStrategy::Center);
            }
            cx.notify();
            return;
        }
        let stream = view.stream.clone();
        let total = stream.lines();
        if total == 0 {
            return;
        }
        let from_line = match view.current_match {
            Some(cur) if !backwards => (cur + 1) % total,
            Some(cur) if backwards => cur.checked_sub(1).unwrap_or(total - 1),
            _ if backwards => total - 1,
            _ => 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        view._search_cancel = Some(cancel.clone());
        view.search_status = Some(tr("Поиск…").to_string());
        let needle = trimmed.to_string();
        let generation = self.generation;
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { stream.find_line(&needle, from_line, backwards, &cancel) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let Content::Stream(view) = &mut this.content else { return };
                match found {
                    Some(idx) => {
                        view.current_match = Some(idx);
                        view.search_status = Some(trf("Строка {}", &[&(idx + 1)]));
                        view.scroll.scroll_to_item(idx, ScrollStrategy::Center);
                    }
                    None => {
                        view.search_status = Some(tr("Не найдено").to_string());
                    }
                }
                cx.notify();
            });
        });
        view._search_task = Some(task);
        cx.notify();
    }

    /// Word and PowerPoint as real pages; on failure FolderFox's text view.
    fn load_pages(&mut self, path: PathBuf, ext: String, cx: &mut Context<Self>) {
        let fallback = path.clone();
        self.load(
            true,
            move || viewers::docrender::open(&path).map(|i| (path, i)),
            move |this, loaded, cx| match loaded {
                Ok((path, (pages, info))) if pages > 0 => {
                    this.info = info;
                    this.set_content(Content::Pdf(PdfState {
                        path,
                        doc: true,
                        pages,
                        page: 0,
                        image: None,
                        rendering: false,
                        dirty: false,
                    }));
                    this.render_pdf(cx);
                }
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                _ => this.load_document(fallback, ext, cx),
            },
            cx,
        );
    }

    /// Opens a folder inside the archive shown ("" = the top).
    pub(super) fn archive_enter(&mut self, inner: String, cx: &mut Context<Self>) {
        let Content::Archive(view) = &self.content else { return };
        let (arc, generation) = (view.arc.clone(), self.generation);
        let target = inner.clone();
        cx.spawn(async move |this, cx| {
            let listed = cx.background_spawn(async move { fs::archive::list(&arc, &target) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let (Content::Archive(view), Ok(entries)) = (&mut this.content, listed) {
                    view.inner = inner;
                    view.entries = sorted(entries);
                    view.selected = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn load_document(&mut self, path: PathBuf, ext: String, cx: &mut Context<Self>) {
        let thumb_path = path.clone();
        self.load(
            true,
            move || viewers::office::load(&path, &ext),
            move |this, loaded, cx| match loaded {
                Ok((doc, info)) => {
                    this.info = info;
                    this.set_content(Content::Document { doc, sheet: 0 });
                    this.refresh_find(cx, false);
                }
                // Legacy formats without a handler: at least the thumbnail.
                Err(e) if crate::preview_client::is_stale_error(&e) => {}
                Err(e) => this.load_thumb(thumb_path, vec![(tr("Документ").into(), crate::i18n::say(&e))], cx),
            },
            cx,
        );
    }

    /// Starts Explorer's preview handler now that the window is at hand.
    fn start_handler(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let ext = self.entry.as_ref().map(|e| e.ext.clone()).unwrap_or_default();
        let theme = cx.theme();
        let colors = (rgb_of(theme.background), rgb_of(theme.foreground));
        let (tx, rx) = futures::channel::oneshot::channel();
        let fallback = |this: &mut Self, path: PathBuf, ext: String, cx: &mut Context<Self>| {
            if viewers::docrender::EXTS.contains(&ext.as_str()) {
                this.load_pages(path, ext, cx);
            } else {
                this.load_document(path, ext, cx);
            }
        };
        match crate::prevhandler::Host::open(window, path.clone(), &ext, colors, tx) {
            Some(host) => {
                self.set_content(Content::Handler(Rc::new(host)));
                self._task = Some(cx.spawn(async move |this, cx| {
                    let result = rx.await.unwrap_or_else(|_| Err(tr("Обработчик предпросмотра не ответил").into()));
                    if let Err(e) = result {
                        let _ = this.update(cx, |this, cx| {
                            this.info.push(("Windows".into(), e));
                            if viewers::docrender::EXTS.contains(&ext.as_str()) {
                                this.load_pages(path, ext, cx);
                            } else {
                                this.load_document(path, ext, cx);
                            }
                            cx.notify();
                        });
                    }
                }));
            }
            None => fallback(self, path, ext, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FOLDER_PREVIEW_LIMIT, folder_preview_entries, is_live_tail_ext, sort_and_cap_folder_entries,
        store_folder_preview_entries,
    };
    use crate::fs::{CloudSyncState, Entry};
    use std::path::PathBuf;

    fn make_entry(name: &str, is_dir: bool, size: u64) -> Entry {
        let name_lower = name.to_lowercase();
        let ext = if is_dir {
            String::new()
        } else {
            name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
        };
        Entry {
            name: name.to_string(),
            name_lower,
            ext,
            is_dir,
            hidden: false,
            system: false,
            link: false,
            broken: false,
            encrypted: false,
            size,
            modified: None,
            sync_state: CloudSyncState::None,
            extra: None,
        }
    }

    #[test]
    fn folder_preview_sorts_dirs_first_then_largest_files_and_caps() {
        let mut entries = vec![
            make_entry("small.txt", false, 10),
            make_entry("zeta", true, 0),
            make_entry("big.bin", false, 5000),
            make_entry("alpha", true, 0),
            make_entry("same_b.txt", false, 100),
            make_entry("same_a.txt", false, 100),
        ];
        for i in 0..30 {
            entries.push(make_entry(&format!("extra_{i:02}.log"), false, 1));
        }
        let (shown, omitted) = sort_and_cap_folder_entries(entries, FOLDER_PREVIEW_LIMIT);
        assert_eq!(shown.len(), FOLDER_PREVIEW_LIMIT);
        assert_eq!(omitted, 11);
        assert_eq!(shown[0].name, "alpha");
        assert!(shown[0].is_dir);
        assert_eq!(shown[1].name, "zeta");
        assert!(shown[1].is_dir);
        assert_eq!(shown[2].name, "big.bin");
        assert_eq!(shown[3].name, "same_a.txt");
        assert_eq!(shown[4].name, "same_b.txt");
        assert_eq!(shown[5].name, "small.txt");
    }

    #[test]
    fn folder_preview_cache_round_trips() {
        let dir = PathBuf::from("/__folderfox_test_preview_cache__");
        let (items, omitted) = sort_and_cap_folder_entries(vec![make_entry("a.log", false, 42)], 25);
        store_folder_preview_entries(dir.clone(), items.clone(), omitted);
        let cached = folder_preview_entries(&dir);
        assert_eq!(cached, Some((items, 0)));
    }

    #[test]
    fn live_tail_ext_matches_case_insensitively() {
        assert!(is_live_tail_ext("log"));
        assert!(is_live_tail_ext("LOG"));
        assert!(is_live_tail_ext("out"));
        assert!(is_live_tail_ext("txt"));
        assert!(is_live_tail_ext("jsonl"));
        assert!(is_live_tail_ext("ndjson"));
        assert!(!is_live_tail_ext("rs"));
        assert!(!is_live_tail_ext("png"));
        assert!(!is_live_tail_ext(""));
    }
}
