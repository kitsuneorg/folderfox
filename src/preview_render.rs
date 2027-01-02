//! GPUI `Render` implementation split out of `preview.rs`.

use super::*;

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        prof_scope!("preview render");
        let _part = crate::perf::part("preview");
        // First: it may retire the sharp part drawn before.
        self.update_detail(window, cx);
        for image in self.retired.drain(..) {
            cx.drop_image(image, None);
        }
        if std::mem::take(&mut self.clear_find_input)
            && let Some(input) = self.find_input.clone()
        {
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            });
        }
        let settings = PreviewSettings::get(cx);
        let quick = self.quick;
        let hints = settings.hints && !quick;
        // A dialog drawn over the pane would hide behind the handler's window.
        let covered = window.has_active_dialog(cx);
        let theme = cx.theme();
        let (border, muted, fg, primary, find_bg) =
            (theme.border, theme.muted_foreground, theme.foreground, theme.primary, theme.muted);

        let big_icon = |icon: IconName| {
            div()
                .flex()
                .justify_center()
                .py_6()
                .child(Icon::new(icon).size_16().text_color(muted))
        };
        let note = |text: &str| div().text_xs().text_color(muted).child(text.to_string());
        let mut fills = false;
        let multi_summary = (!quick).then_some(self.multi_sel).flatten().filter(|(count, _)| *count > 1);
        // Photos in the side inspector skip the duplicate filename header and
        // keep metadata in the compact block below so the image gets maximum height.
        let photo_inspector = !quick && multi_summary.is_none() && matches!(&self.content, Content::Picture(_));
        let body: AnyElement = if let Some((count, bytes)) = multi_summary {
            let active_name = self.entry.as_ref().map(|e| fs::archive::single_line_name(&e.name));
            v_flex()
                .w_full()
                .items_center()
                .justify_center()
                .gap_2()
                .py_8()
                .px_4()
                .rounded_lg()
                .bg(find_bg.opacity(0.35))
                .border_1()
                .border_color(border)
                .child(Icon::new(gpui_kit::assets::IconName::Files).size_8().text_color(primary))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(trf("Выбрано: {} · {}", &[&count, &fs::format_size(bytes)])),
                )
                .when_some(active_name, |d, name| {
                    d.child(div().max_w_full().truncate().text_xs().text_color(muted).child(name))
                })
                .into_any_element()
        } else {
            match &self.content {
                Content::Empty => div().text_sm().text_color(muted).child(tr("Выберите файл")).into_any_element(),
            Content::Loading | Content::HandlerPending(_) => {
                div().text_sm().text_color(muted).child(tr("Загрузка…")).into_any_element()
            }
            Content::Picture(image) => {
                fills = true;
                self.render_loupe(image, hints, cx)
            }
            Content::Icon(image) => div()
                .flex()
                .justify_center()
                .py_4()
                .child(img(image.clone()).size(crate::ui::s(64.)).object_fit(ObjectFit::Contain))
                .into_any_element(),
            Content::Text { text, truncated, spans } => {
                let spans: Vec<_> = spans
                    .iter()
                    .flat_map(|s| s.iter())
                    .map(|(range, [r, g, b], bold, italic)| {
                        let color = gpui_kit::rgb((*r as u32) << 16 | (*g as u32) << 8 | *b as u32);
                        (
                            range.clone(),
                            HighlightStyle {
                                color: Some(color.into()),
                                font_weight: bold.then_some(FontWeight::BOLD),
                                font_style: italic.then_some(FontStyle::Italic),
                                ..Default::default()
                            },
                        )
                    })
                    .collect();
                let block = div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(fg)
                    .child(self.selectable_text(text.clone(), spans, cx));
                v_flex()
                    .gap_1()
                    .child(block)
                    .when(*truncated, |d| d.child(note(tr("… показано начало файла"))))
                    .into_any_element()
            }
            Content::Stream(view) => {
                fills = true;
                let stream = view.stream.clone();
                let (scanned, size, done) = stream.progress();
                let lines = stream.lines();
                let status = if stream.failed() {
                    trf("Строк: {} · ошибка чтения файла", &[&lines])
                } else if done {
                    trf("Строк: {}", &[&lines])
                } else {
                    trf("индексация… {} строк ({}%)", &[&lines, &(scanned * 100 / size.max(1)).min(100)])
                };
                let digits = lines.to_string().len().max(3) as f32;
                let gutter = crate::ui::s(digits * 7. + 10.);
                let rows = stream;
                let match_line = view.current_match;
                let accent = theme.accent;
                let list = uniform_list("preview-stream", lines, move |range, _, _| {
                    range
                        .map(|i| {
                            let text = rows.line(i);
                            h_flex()
                                .id(("stream-line", i))
                                .h(crate::ui::s(16.))
                                .gap_2()
                                .when(match_line == Some(i), |d| d.bg(accent))
                                .child(div().w(gutter).flex_shrink_0().text_color(muted).child((i + 1).to_string()))
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .child(text.unwrap_or_else(|| "…".to_string())),
                                )
                        })
                        .collect()
                })
                .track_scroll(&view.scroll)
                .size_full();
                let search_input = view.search_input.clone();
                let search_status = view.search_status.clone();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(quick, |d| d.px_2().pb_1())
                    .gap_1()
                    .when_some(search_input, |d, input| {
                        let prev_in = input.clone();
                        let next_in = input.clone();
                        d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&input).xsmall()))
                                .child(
                                    Button::new("stream-prev")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronUp)
                                        .named_tooltip(tr("Предыдущее совпадение"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let q = prev_in.read(cx).value().to_string();
                                            this.stream_submit_query(&q, true, cx);
                                        })),
                                )
                                .child(
                                    Button::new("stream-next")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronDown)
                                        .named_tooltip(tr("Следующее совпадение"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let q = next_in.read(cx).value().to_string();
                                            this.stream_submit_query(&q, false, cx);
                                        })),
                                )
                                .when_some(search_status.clone(), |d, s| d.child(note(&s))),
                        )
                    })
                    .child(note(&status))
                    .child(
                        v_flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(fg)
                            .child(list)
                            .child(gpui_kit::component::scroll::Scrollbar::vertical(&view.scroll)),
                    )
                    .into_any_element()
            }
            Content::Markdown { truncated, state } => {
                let copied_key = match self.copy_flash {
                    Some(CopyTarget::MarkdownCode(key)) => Some(key),
                    _ => None,
                };
                let weak = cx.entity().downgrade();
                let scroll = self.text_scroll.clone();
                let expanded = *truncated;
                v_flex()
                    .gap_1()
                    .child(
                        TextView::new(state)
                            .selectable(true)
                            .text_sm()
                            .w_full()
                            .on_reveal(move |line, _, _| {
                                let viewport = scroll.bounds();
                                let mut offset = scroll.offset();
                                if line.bottom() > viewport.bottom() {
                                    offset.y -= line.bottom() - viewport.bottom();
                                } else if line.top() < viewport.top() {
                                    offset.y += viewport.top() - line.top();
                                }
                                scroll.set_offset(offset);
                            })
                            .code_block_actions(move |block, _window, _cx| {
                                let code = block.code().to_string();
                                let key = code_hash(&code);
                                let copied = copied_key == Some(key);
                                let weak = weak.clone();
                                Button::new(("md-code-copy", key))
                                    .ghost()
                                    .xsmall()
                                    .icon(if copied { IconName::Check } else { IconName::Copy })
                                    .named_tooltip(if copied { tr("Скопировано") } else { tr("Копировать") })
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                                        let _ = weak.update(cx, |this, cx| {
                                            this.flash_copy(CopyTarget::MarkdownCode(key), cx);
                                        });
                                    })
                                    .into_any_element()
                            })
                            .on_link_click(|url, _, window, cx| open_markdown_link(url.as_ref(), window, cx)),
                    )
                    .when(expanded, |d| d.child(note(tr("… показано начало файла"))))
                    .into_any_element()
            }
            Content::Folder(stats) => {
                let s = stats.lock().unwrap_or_else(|e| e.into_inner());
                let mut kinds: Vec<(Category, (u64, u64))> = s.by_kind.iter().map(|(k, v)| (*k, *v)).collect();
                kinds.sort_by(|a, b| b.1.1.cmp(&a.1.1).then(b.1.0.cmp(&a.1.0)));
                let total = s.bytes.max(1);
                let top_entries = self
                    .item
                    .as_ref()
                    .and_then(|(p, _)| load::folder_preview_entries(p));
                v_flex()
                    .gap_2()
                    .child(big_icon(IconName::Folder))
                    .child(div().text_sm().text_color(fg).child(trf("Папок: {} · файлов: {}", &[&s.dirs, &s.files])))
                    .child(div().text_sm().text_color(fg).child(trf("Вес: {}{}", &[&fs::format_size(s.bytes), &if s.done { "" } else { tr("  (считаю…)") }])))
                    .child(note(&trf("Всего внутри: файлов {}, папок {}{}", &[&s.total_files, &s.total_dirs, &(if s.unreadable > 0 { trf(", без доступа: {}", &[&s.unreadable]) } else { String::new() })])))
                    .children(kinds.into_iter().map(|(kind, (count, bytes))| {
                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .text_xs()
                                    .child(div().text_color(fg).child(kind.label()))
                                    .child(div().text_color(muted).child(format!("{count} · {}", fs::format_size(bytes)))),
                            )
                            .child(
                                div().h(crate::ui::s(3.)).w_full().rounded_full().bg(border).child(
                                    div().h_full().rounded_full().bg(primary).w(relative(bytes as f32 / total as f32)),
                                ),
                            )
                    }))
                    .when_some(top_entries, |d, (items, omitted)| {
                        if items.is_empty() {
                            return d;
                        }
                        d.child(
                            v_flex()
                                .gap_0p5()
                                .pt_2()
                                .border_t_1()
                                .border_color(border)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted)
                                        .child(tr("Содержимое")),
                                )
                                .children(items.into_iter().enumerate().map(|(i, item)| {
                                    let shown_name = fs::archive::single_line_name(&item.name);
                                    let meta = if item.is_dir {
                                        "/".to_string()
                                    } else {
                                        fs::format_size(item.size)
                                    };
                                    h_flex()
                                        .id(("folder-preview-item", i))
                                        .gap_2()
                                        .items_center()
                                        .text_xs()
                                        .child(
                                            Icon::new(if item.is_dir { IconName::Folder } else { IconName::File })
                                                .size_3()
                                                .text_color(muted),
                                        )
                                        .child(div().flex_1().min_w_0().truncate().text_color(fg).child(shown_name))
                                        .child(div().flex_shrink_0().text_color(muted).child(meta))
                                }))
                                .when(omitted > 0, |d| d.child(note(&trf("… и ещё {}", &[&omitted])))),
                        )
                    })
                    .into_any_element()
            }
            Content::Archive(view) => {
                let o = &view.overview;
                let packed = self.entry.as_ref().map(|e| e.size).unwrap_or(0);
                const ROWS: usize = 300;
                let accent = cx.theme().accent;
                v_flex()
                    .gap_2()
                    .child(div().text_sm().text_color(fg).child(trf("Файлов: {} · папок: {}", &[&o.files, &o.dirs])))
                    .child(div().text_sm().text_color(fg).child(trf("Распаковано: {}{}", &[&fs::format_size(o.bytes), &(if o.bytes > 0 && packed > 0 && packed < o.bytes {
                            trf(" · сжато до {}%", &[&((packed as f64 * 100. / o.bytes as f64).round().clamp(1., 99.))])
                        } else {
                            String::new()
                        })])))
                    .when(hints, |d| d.child(note(tr("Клик — предпросмотр, двойной клик — открыть, перетащите в панель — распаковать"))))
                    .child(
                        v_flex()
                            .gap_0p5()
                            .pt_1()
                            .border_t_1()
                            .border_color(border)
                            .child(div().text_xs().text_color(muted).truncate().child(fs::archive::single_line_name(&format!(
                                "{}/{}",
                                self.entry.as_ref().map(|e| e.name.clone()).unwrap_or_default(),
                                view.inner
                            ))))
                            .when(!view.inner.is_empty(), |d| {
                                let up = view.inner.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
                                d.child(
                                    h_flex()
                                        .id("archive-up")
                                        .gap_2()
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(accent))
                                        .child(Icon::new(IconName::ArrowUp).size_3().text_color(muted))
                                        .child(div().text_color(fg).child(".."))
                                        .on_click(cx.listener(move |this, _, _, cx| this.archive_enter(up.clone(), cx))),
                                )
                            })
                            .children(view.entries.iter().take(ROWS).enumerate().map(|(i, e)| {
                                let path = view.path_of(&e.name);
                                let child = if view.inner.is_empty() {
                                    e.name.clone()
                                } else {
                                    format!("{}/{}", view.inner, e.name)
                                };
                                let is_dir = e.is_dir;
                                let open_path = path.clone();
                                let shown_name = fs::archive::single_line_name(&e.name);
                                let label: SharedString = shown_name.clone().into();
                                let selected = view.selected == Some(i);
                                h_flex()
                                    .id(("archive-row", i))
                                    .gap_2()
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .cursor_pointer()
                                    .when(selected, |d| d.bg(accent))
                                    .hover(move |s| s.bg(accent))
                                    .child(
                                        Icon::new(if is_dir { IconName::Folder } else { IconName::File })
                                            .size_3()
                                            .text_color(muted),
                                    )
                                    .child(div().flex_1().min_w_0().truncate().text_color(fg).child(shown_name))
                                    .when(!is_dir, |d| {
                                        let preview_path = open_path.clone();
                                        d.child(div().flex_shrink_0().text_color(muted).child(fs::format_size(e.size)))
                                            .child(
                                                Button::new(("archive-eye", i))
                                                    .ghost()
                                                    .xsmall()
                                                    .icon(IconName::Eye)
                                                    .named_tooltip(tr("Просмотр"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        if let Content::Archive(view) = &mut this.content
                                                            && let Some(entry) = view.entries.get(i).cloned()
                                                        {
                                                            view.selected = Some(i);
                                                            this.open_in_archive(preview_path.clone(), entry, cx);
                                                        }
                                                    })),
                                            )
                                    })
                                    .on_drag(DraggedFiles { paths: Arc::from([path]) }, move |_, _, _, cx| {
                                        cx.new(|_| DragLabel(label.clone()))
                                    })
                                    // On press, like the panes: a click that moves
                                    // the mouse a little starts a drag instead of
                                    // a click and would do nothing.
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            if ev.click_count < 2 {
                                                if let Content::Archive(view) = &mut this.content {
                                                    view.selected = Some(i);
                                                }
                                            } else if is_dir {
                                                this.archive_enter(child.clone(), cx);
                                            } else {
                                                crate::ops_ui::open_reporting(open_path.clone(), window, cx);
                                            }
                                            cx.notify();
                                        }),
                                    )
                            }))
                            .when(view.entries.len() > ROWS, |d| {
                                d.child(note(&trf("… и ещё {}", &[&(view.entries.len() - ROWS)])))
                            }),
                    )
                    .into_any_element()
            }
            Content::Document { doc, sheet } => {
                fills = matches!(doc, viewers::office::Doc::Sheets(_));
                self.render_document(doc, *sheet, cx)
            }
            Content::Email(email) => {
                let rows = [
                    (tr("Тема"), email.subject.as_str(), true),
                    (tr("От"), email.from.as_str(), false),
                    (tr("Кому"), email.to.as_str(), false),
                    (tr("Копия"), email.cc.as_str(), false),
                    (tr("Дата"), email.date.as_str(), false),
                ];
                let mut card = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(theme.secondary);
                for (label, value, bold) in rows {
                    if value.is_empty() {
                        continue;
                    }
                    card = card.child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(56.)).flex_shrink_0().text_color(muted).child(label))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(fg)
                                    .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(value.to_string()),
                            ),
                    );
                }
                let attachments = (!email.attachments.is_empty()).then(|| {
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(border)
                        .bg(theme.secondary)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(muted)
                                .child(tr("Вложения")),
                        )
                        .children(email.attachments.iter().map(|a| {
                            let detail = if a.content_type.is_empty() {
                                fs::format_size(a.size_bytes as u64)
                            } else {
                                format!("{} · {}", fs::format_size(a.size_bytes as u64), a.content_type)
                            };
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .child(div().flex_1().min_w_0().truncate().text_color(fg).child(a.name.clone()))
                                .child(div().flex_shrink_0().text_color(muted).child(detail))
                        }))
                });
                let body = div()
                    .p_2()
                    .text_sm()
                    .text_color(fg)
                    .child(self.selectable_text(email.body.clone().into(), Vec::new(), cx));
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(card)
                    .when_some(attachments, |d, a| d.child(a))
                    .child(body)
                    .into_any_element()
            }
            Content::Torrent(info) => {
                const ROWS: usize = 300;
                let mut rows: Vec<(&'static str, String)> = vec![
                    (tr("Общий размер"), fs::format_size(info.total_size)),
                    (tr("Файлов"), info.files.len().to_string()),
                    (
                        tr("Части"),
                        format!("{} × {}", info.piece_count, fs::format_size(info.piece_length)),
                    ),
                ];
                if let Some(created) = info
                    .creation_date
                    .and_then(torrent_time)
                    .map(|t| fs::format_time(Some(t)))
                    .filter(|s| !s.is_empty())
                {
                    rows.push((tr("Дата создания"), created));
                }
                if !info.created_by.is_empty() {
                    rows.push((tr("Создано программой"), info.created_by.clone()));
                }
                if !info.comment.is_empty() {
                    rows.push((tr("Комментарий"), info.comment.clone()));
                }
                if !info.trackers.is_empty() {
                    let shown = info.trackers.iter().take(3).cloned().collect::<Vec<_>>().join("\n");
                    let extra = info.trackers.len().saturating_sub(3);
                    let text = if extra > 0 {
                        format!("{shown}\n{}", trf("… и ещё {}", &[&extra]))
                    } else {
                        shown
                    };
                    rows.push((tr("Трекеры"), text));
                }
                let magnet = info.magnet.clone();
                let mut card = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(theme.secondary)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(fg)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(info.name.clone()),
                            )
                            .when(info.private, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(primary)
                                        .text_color(theme.primary_foreground)
                                        .text_xs()
                                        .child(tr("Приватный")),
                                )
                            }),
                    );
                for (label, value) in rows {
                    card = card.child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(88.)).flex_shrink_0().text_color(muted).child(label))
                            .child(div().flex_1().min_w_0().text_color(fg).child(value)),
                    );
                }
                card = card.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(div().w(crate::ui::s(88.)).flex_shrink_0().text_color(muted).child(tr("Инфо-хэш")))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(fg)
                                .child(info.info_hash.clone()),
                        )
                        .child(
                            Button::new("torrent-copy-magnet")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .label(tr("Копировать magnet"))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(magnet.clone()));
                                }),
                        ),
                );
                let mut list = v_flex()
                    .gap_0p5()
                    .pt_1()
                    .border_t_1()
                    .border_color(border)
                    .children(info.files.iter().take(ROWS).enumerate().map(|(i, file)| {
                        h_flex()
                            .id(("torrent-row", i))
                            .gap_2()
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .child(Icon::new(IconName::File).size_3().text_color(muted))
                            .child(div().flex_1().min_w_0().truncate().text_color(fg).child(file.path.clone()))
                            .child(div().flex_shrink_0().text_color(muted).child(fs::format_size(file.size)))
                    }));
                if info.files.len() > ROWS {
                    list = list.child(note(&trf("… и ещё {}", &[&(info.files.len() - ROWS)])));
                }
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(card)
                    .child(list)
                    .into_any_element()
            }
            Content::Hex { text, total, truncated } => v_flex()
                .gap_1()
                .w_full()
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(fg)
                        .child(self.selectable_text(text.clone(), Vec::new(), cx)),
                )
                .when(*truncated, |d| {
                    d.child(note(&trf(
                        "Показаны первые {} из {}",
                        &[&fs::format_size(viewers::hex::DEFAULT_LIMIT as u64), &fs::format_size(*total)],
                    )))
                })
                .into_any_element(),
            Content::Video(v) => {
                fills = true;
                self.render_video(v, hints, window, cx)
            }
            Content::Pdf(p) => {
                fills = true;
                let (page, pages) = (p.page, p.pages);
                v_flex()
                    .flex_1()
                    .min_h(crate::ui::s(200.))
                    .gap_2()
                    .child(match &p.image {
                        Some(image) => self.render_loupe(image, hints, cx),
                        None if p.rendering => div().flex_1().text_sm().text_color(muted).child(tr("Рендер…")).into_any_element(),
                        None => note(tr("Страница не отрисовалась")).into_any_element(),
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_center()
                            .child(
                                Button::new("pdf-prev")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronLeft)
                                    .named_tooltip(tr("Назад"))
                                    .disabled(page == 0)
                                    .on_click(cx.listener(|this, _, _, cx| this.turn_page(-1, cx))),
                            )
                            .child(div().text_xs().text_color(muted).child(format!("{} / {}", page + 1, pages)))
                            .child(
                                Button::new("pdf-next")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ChevronRight)
                                    .named_tooltip(tr("Вперёд"))
                                    .disabled(page + 1 >= pages)
                                    .on_click(cx.listener(|this, _, _, cx| this.turn_page(1, cx))),
                            ),
                    )
                    .into_any_element()
            }
            Content::Handler(host) => {
                fills = true;
                let host = host.clone();
                div()
                    .flex_1()
                    .w_full()
                    .min_h(crate::ui::s(240.))
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                if covered {
                                    host.place(None);
                                    return;
                                }
                                let scale = window.scale_factor();
                                let p = |v: Pixels| (f32::from(v) * scale).round() as i32;
                                host.place(Some((
                                    p(bounds.origin.x),
                                    p(bounds.origin.y),
                                    p(bounds.size.width),
                                    p(bounds.size.height),
                                )));
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    )
                    .into_any_element()
            }
            Content::None => {
                let mut d = v_flex().gap_2().child(big_icon(IconName::File));
                if self.hex_path.is_some() && !self.hex_mode {
                    d = d.child(
                        Button::new("preview-show-hex")
                            .ghost()
                            .xsmall()
                            .label(tr("Показать в Hex"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                    );
                }
                d.into_any_element()
            }
            Content::Note(text) => {
                let mut d = v_flex().gap_2().child(div().text_sm().text_color(muted).child(text.clone()));
                if self.hex_path.is_some() && !self.hex_mode {
                    d = d.child(
                        Button::new("preview-show-hex")
                            .ghost()
                            .xsmall()
                            .label(tr("Показать в Hex"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                    );
                }
                d.into_any_element()
            }
            Content::Model(m) => v_flex()
                .gap_1()
                .child(
                    div()
                        .id("model-view")
                        .w_full()
                        .h(crate::ui::s(THUMB_SIZE as f32))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_grab()
                        .child(match &m.image {
                            Some(image) => img(image.clone())
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .into_any_element(),
                            None => div().text_sm().text_color(muted).child(tr("Рендер…")).into_any_element(),
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, _| {
                                if let Content::Model(m) = &mut this.content {
                                    m.drag = Some((ev.position, m.view));
                                }
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _, _, _| {
                                if let Content::Model(m) = &mut this.content {
                                    m.drag = None;
                                }
                            }),
                        )
                        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                            let Content::Model(m) = &mut this.content else { return };
                            let Some((start, view)) = m.drag else { return };
                            if ev.pressed_button != Some(MouseButton::Left) {
                                m.drag = None;
                                return;
                            }
                            let dx = f32::from(ev.position.x - start.x);
                            let dy = f32::from(ev.position.y - start.y);
                            m.view.yaw = view.yaw + dx * 0.012;
                            m.view.pitch = (view.pitch + dy * 0.012).clamp(-1.55, 1.55);
                            this.render_model(cx);
                        }))
                        .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                            let Content::Model(m) = &mut this.content else { return };
                            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                            m.view.zoom = (m.view.zoom * (1. + dy * 0.004)).clamp(0.2, 12.);
                            cx.stop_propagation();
                            this.render_model(cx);
                        })),
                )
                .child(note(&m.info))
                .when(hints, |d| d.child(note(tr("Мышь — вращать, колесо — масштаб"))))
                .into_any_element(),
            }
        };

        // A chevron that folds a block away; remembered in the settings.
        let fold = |id: &'static str, open: bool, next: PreviewSettings, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex_shrink_0()
                .cursor_pointer()
                .text_color(muted)
                .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size_3())
                .on_click(cx.listener(move |_, _, _, cx| crate::settings::set_preview_settings(next.clone(), cx)))
        };
        let searchable = self.find_supported() && multi_summary.is_none();
        let hex_toggle = !quick && multi_summary.is_none() && self.hex_path.is_some();
        let multi_card_shown = multi_summary.is_some();
        let info = (!self.info.is_empty()).then(|| {
            let open = settings.props;
            let next = PreviewSettings { props: !open, ..settings.clone() };
            v_flex()
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .text_color(muted)
                        .child(fold("fold-props", open, next, cx))
                        .child(tr("Свойства")),
                )
                .when(open, |d| {
                    d.children(self.info.iter().map(|(label, value)| {
                        h_flex()
                            .gap_2()
                            .items_start()
                            .text_xs()
                            .child(div().w(crate::ui::s(110.)).flex_shrink_0().text_color(muted).child(label.clone()))
                            .child(div().flex_1().min_w_0().text_color(fg).child(value.clone()))
                    }))
                })
        });

        let details = self.entry.as_ref().map(|e| {
            let open = settings.details;
            let next = PreviewSettings { details: !open, ..settings.clone() };
            let line = |label: &'static str, value: String| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_xs()
                    .child(div().w(crate::ui::s(110.)).flex_shrink_0().text_color(muted).child(label))
                    .child(div().flex_1().min_w_0().text_color(fg).child(value))
            };
            v_flex()
                .gap_0p5()
                .when(!photo_inspector, |d| d.pt_2().border_t_1().border_color(border))
                .child(
                    h_flex()
                        .gap_1()
                        .child(fold("fold-details", open, next, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .text_color(fg)
                                .child(fs::archive::single_line_name(&e.name)),
                        )
                        .when(photo_inspector && hex_toggle, |d| {
                            d.child(
                                Button::new("preview-hex-toggle")
                                    .ghost()
                                    .xsmall()
                                    .icon(gpui_kit::assets::IconName::Binary)
                                    .selected(self.hex_mode)
                                    .named_tooltip(tr("Шестнадцатеричный просмотр (Hex)"))
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                            )
                        }),
                )
                .when(open, |d| {
                    d.child(line(tr("Тип"), e.type_label()))
                        .when(!e.is_dir, |d| d.child(line(tr("Размер"), fs::format_size(e.size))))
                        .child(line(tr("Изменён"), fs::format_time(e.modified)))
                })
        });

        let back: Option<AnyElement> = self.back.as_ref().map(|(_, e, inner)| {
            let label = fs::archive::single_line_name(&if inner.is_empty() { e.name.clone() } else { format!("{}/{}", e.name, inner) });
            h_flex()
                .id("preview-back")
                .gap_2()
                .px_1()
                .py_0p5()
                .rounded_sm()
                .text_xs()
                .text_color(fg)
                .cursor_pointer()
                .hover(move |s| s.bg(find_bg))
                .child(Icon::new(IconName::ArrowLeft).size_3())
                .child(div().truncate().child(label))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.back_to_archive(cx);
                    cx.notify();
                }))
                .into_any_element()
        });
        let header_title = (!quick && back.is_none() && !multi_card_shown && !photo_inspector).then(|| {
            let active_name = self.entry.as_ref().map(|e| fs::archive::single_line_name(&e.name));
            if let Some((count, bytes)) = self.multi_sel {
                let text = match active_name {
                    Some(name) => format!("{} — {name}", trf("Выбрано: {} · {}", &[&count, &fs::format_size(bytes)])),
                    None => trf("Выбрано: {} · {}", &[&count, &fs::format_size(bytes)]),
                };
                Some(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(text),
                )
            } else {
                active_name.map(|name| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(name)
                })
            }
        }).flatten();
        let header: Option<AnyElement> = if back.is_some()
            || (!photo_inspector
                && (hex_toggle
                    || (!quick && (searchable || (self.multi_sel.is_some() && !multi_card_shown)))))
        {
            Some(
                h_flex()
                    .gap_2()
                    .items_center()
                    .w_full()
                    .children(back)
                    .children(header_title)
                    .child(div().flex_1())
                    .when(!quick && searchable, |d| {
                        d.child(
                            Button::new("preview-find-toggle")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Search)
                                .selected(self.find_open)
                                .named_tooltip(tr("Поиск в предпросмотре (Ctrl+F)"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.find_open {
                                        this.close_find(window, cx);
                                    } else {
                                        this.open_find(window, cx);
                                    }
                                })),
                        )
                    })
                    .when(hex_toggle && !photo_inspector, |d| {
                        d.child(
                            Button::new("preview-hex-toggle")
                                .ghost()
                                .xsmall()
                                .icon(gpui_kit::assets::IconName::Binary)
                                .selected(self.hex_mode)
                                .named_tooltip(tr("Шестнадцатеричный просмотр (Hex)"))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_hex(cx))),
                        )
                    })
                    .into_any_element(),
            )
        } else {
            None
        };
        let find_bar: Option<AnyElement> = if self.find_open
            && matches!(self.find_support(), FindSupport::Text | FindSupport::Markdown | FindSupport::Table)
        {
            let status = self.find_status_text();
            let is_table = self.find_support() == FindSupport::Table;
            let no_matches = !is_table && self.find_matches.is_empty();
            self.find_input.clone().map(|input| {
                h_flex()
                    .gap_1()
                    .items_center()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(find_bg)
                    .child(div().flex_1().min_w_0().child(Input::new(&input).xsmall()))
                    .when_some(status, |d, s| {
                        d.child(div().flex_shrink_0().text_xs().text_color(muted).child(s))
                    })
                    .when(!is_table, |d| {
                        d.child(
                            Button::new("preview-find-prev")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .named_tooltip(tr("Предыдущее совпадение"))
                                .disabled(no_matches)
                                .on_click(cx.listener(|this, _, _, cx| this.step_match(-1, cx))),
                        )
                        .child(
                            Button::new("preview-find-next")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ChevronDown)
                                .named_tooltip(tr("Следующее совпадение"))
                                .disabled(no_matches)
                                .on_click(cx.listener(|this, _, _, cx| this.step_match(1, cx))),
                        )
                    })
                    .child(
                        Button::new("preview-find-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .named_tooltip(tr("Закрыть"))
                            .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
                    )
                    .into_any_element()
            })
        } else {
            None
        };
        let has_top = header.is_some() || find_bar.is_some();
        let top = v_flex().gap_1().w_full().children(header).children(find_bar);
        let root = v_flex()
            .id("preview")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &crate::workspace::FocusFilter, window, cx| {
                if this.find_supported() {
                    this.open_find(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                let m = &ev.keystroke.modifiers;
                if key == "escape"
                    && !m.control
                    && !m.alt
                    && !m.platform
                    && this.dismiss_find(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                if (m.control || m.platform) && !m.alt && !m.shift {
                    if key == "f" {
                        if this.find_supported() {
                            this.open_find(window, cx);
                            cx.stop_propagation();
                        }
                        return;
                    }
                    if matches!(key, "c" | "insert") {
                        if let Some(text) = this.copy_text() {
                            let cell = match (&this.content, this.sheet_cell) {
                                (Content::Document { doc: viewers::office::Doc::Sheets(_), .. }, Some(cell)) => {
                                    Some(cell)
                                }
                                _ => None,
                            };
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                            if let Some((r, c)) = cell {
                                this.flash_copy(CopyTarget::SheetCell(r, c), cx);
                            }
                            cx.stop_propagation();
                            return;
                        }
                    } else if key == "a" && this.select_all() {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                match &this.content {
                    Content::Pdf(_) => {
                        // Quick Look steps between files with Left/Right, so
                        // there only PageUp/PageDown turn the pages.
                        let zoomed = this.loupe.zoomed();
                        let arrows_turn = !this.quick && !zoomed;
                        if key == "pageup" || (arrows_turn && key == "left") {
                            this.turn_page(-1, cx);
                            cx.stop_propagation();
                        } else if key == "pagedown" || (arrows_turn && key == "right") {
                            this.turn_page(1, cx);
                            cx.stop_propagation();
                        }
                    }
                    Content::Video(v) if key == "space" => {
                        v.player.toggle_pause();
                        cx.stop_propagation();
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .size_full()
            .map(|d| match (quick, fills) {
                // Edge to edge: the window has the shape of the file.
                (true, true) => d.gap_2(),
                (true, false) => d.p_3().gap_3(),
                _ => d.p_3().gap_3().border_l_1().border_color(border),
            })
            .when(has_top, |d| d.child(top));
        // Next to an icon the details are all there is to see.
        let about = !multi_card_shown && (!quick || self.quick_info || matches!(self.look_size(), Some(LookSize::Card)));
        let bare = info.is_none();
        let (info, details) = (info.filter(|_| about), details.filter(|_| about && (bare || !quick || self.quick_info)));
        if quick && fills {
            let has = info.is_some() || details.is_some();
            let below = v_flex()
                .id(("preview-below-quick", self.generation))
                .px_3()
                .pb_2()
                .gap_2()
                .flex_shrink_0()
                .max_h(crate::ui::s(180.))
                .overflow_y_scroll()
                .children(info)
                .children(details);
            let content = v_flex().flex_1().min_h_0().w_full().child(body);
            return crate::motion::fade("preview-in", root.overflow_hidden().child(content).when(has, |d| d.child(below)));
        }
        // Pictures, pages and the handler's window take the free height;
        // nothing scrolls. Text-like content scrolls inside a tracked body so
        // the find bar stays put and an external reload can keep the offset.
        if fills {
            let has = info.is_some() || details.is_some();
            let below = v_flex()
                .id(("preview-below", self.generation))
                .gap_2()
                .flex_shrink_0()
                .max_h(crate::ui::s(180.))
                .overflow_y_scroll()
                .children(info)
                .children(details);
            let content = v_flex().flex_1().min_h_0().w_full().child(body);
            return crate::motion::fade("preview-in", root.overflow_hidden().child(content).when(has, |d| d.child(below)));
        }
        let content = div()
            .id("preview-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.text_scroll)
            .child(v_flex().gap_3().w_full().child(body).children(info).children(details))
            .into_any_element();
        crate::motion::fade("preview-in", root.overflow_hidden().child(content))
    }
}
