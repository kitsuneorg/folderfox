//! Tests for `FilePane`.

#[cfg(test)]
mod grid_cache_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[gpui_kit::test]
    fn navigate_during_async_search_invalidates_grid_cache_and_loads_target(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });

        let base = std::env::temp_dir().join(format!("folderfox-pane-nav-{}", std::process::id()));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        for i in 0..5 {
            std::fs::write(dir_a.join(format!("alpha_{i}.txt")), b"a").unwrap();
        }
        for i in 0..2 {
            std::fs::write(dir_b.join(format!("beta_{i}.txt")), b"b").unwrap();
        }

        let dir_a_init = dir_a.clone();
        let win = cx.add_window(|window, cx| FilePane::new(dir_a_init, window, cx));
        cx.run_until_parked();

        // Populate real grid lines in `dir_a`, then kick off an async search and immediately navigate to `dir_b`.
        let dir_b_nav = dir_b.clone();
        let _ = win.update(cx, |pane, window, cx| {
            assert_eq!(pane.listing.rows.len(), 5);
            pane.build_lines(2);
            assert_eq!(pane.lines.len(), 3, "5 items at 2 cols = 3 grid lines");
            let rev_before = pane.rows_rev;

            pane.search("alpha".into(), window, cx);
            assert!(pane.is_search());
            assert!(pane.lines.is_empty(), "starting search must invalidate grid lines immediately");
            assert_eq!(pane.lines_key, (u64::MAX, 0, 0));
            assert_ne!(pane.rows_rev, rev_before);

            // Navigate away while the async search is still in flight.
            pane.navigate(dir_b_nav, window, cx);
            assert!(!pane.is_search(), "navigating must leave search mode");
            assert!(pane.lines.is_empty(), "navigating must clear cached grid lines immediately");
            assert!(pane.listing.display.is_empty());
        });

        cx.run_until_parked();

        // After `dir_b` finishes loading, no stale `dir_a` search results may appear, and grid lines rebuild for `dir_b`.
        let _ = win.update(cx, |pane, window, cx| {
            assert_eq!(pane.path, dir_b);
            assert!(!pane.is_search());
            assert_eq!(pane.listing.rows.len(), 2);
            pane.build_lines(2);
            assert_eq!(pane.lines.len(), 1, "2 items at 2 cols = 1 grid line");

            // Also verify navigating to the SAME folder exits active search mode.
            pane.search("beta".into(), window, cx);
            assert!(pane.is_search());
            pane.navigate(dir_b.clone(), window, cx);
            assert!(!pane.is_search(), "navigating to current folder must exit search");
        });

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn audit8_coalesce() {
        let f = |size| Entry::new("edited.txt".into(), false, false, size, None);
        let updates = vec![
            ("edited.txt".into(), Some(f(2))),
            ("edited.txt".into(), None),
        ];
        let r = apply_watch_patch(&[f(1)], updates);
        assert!(r.is_empty(), "deleted file survived queued modify + delete: {r:?}");
        // Two edits for the same name must produce a single entry with the last version.
        let r2 = apply_watch_patch(
            &[f(1)],
            vec![("edited.txt".into(), Some(f(2))), ("edited.txt".into(), Some(f(3)))],
        );
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].size, 3);
    }

    #[gpui_kit::test]
    fn audit8_filter_while_patching(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("audit8-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, c| {
            let entries = (0..ASYNC_REBUILD_MIN)
                .map(|i| Entry::new(format!("f{i}.txt"), false, false, 10, None))
                .collect::<Vec<_>>();
            pane.listing.entries = Arc::new(entries);
            pane.listing.rebuild();
            pane.patch_listing(&d, vec![("f3.txt".into(), None)], c);
            assert!(pane.patch_busy);
            pane.set_filter("f1".into(), c);
            // Also toggle sort while the patch is still running.
            pane.sort_by(COL_SIZE, c);
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, c| {
            pane.patch_listing(&d, vec![("f5.txt".into(), None)], c);
        })
        .unwrap();
        cx.run_until_parked();
        let state = win
            .update(cx, |pane, _, _| {
                (
                    pane.patch_busy,
                    pane.pending_watch_patch.len(),
                    pane.listing.entries.len(),
                    pane.listing.filter.clone(),
                )
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(state, (false, 0, ASYNC_REBUILD_MIN - 2, "f1".to_string()));
    }

    fn mark(key: &str, row: usize, sel_rev: u64) -> CursorMark {
        CursorMark { key: Some(key.into()), row: Some(row), sel_rev }
    }

    fn goal(cursor: Option<&str>, seen: CursorMark) -> RebuildGoal {
        RebuildGoal { cursor_name: cursor.map(Into::into), seen, ..Default::default() }
    }

    #[test]
    fn rebuild_keeps_a_cursor_moved_meanwhile() {
        // Untouched: the remembered item, also one to select after a rename.
        let mut g = goal(Some("renamed"), mark("old", 3, 1));
        g.fallback_row = Some(3);
        g.settle(mark("old", 3, 1));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("renamed"), Some(3), false));
        // Moved: the item under the cursor now, with its row as the fallback.
        g.settle(mark("other", 7, 2));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("other"), Some(7), true));
        // Only the selection changed: the cursor stays where it is as well.
        let mut g = goal(Some("renamed"), mark("old", 3, 1));
        g.settle(mark("old", 3, 2));
        assert_eq!((g.cursor_name.as_deref(), g.fallback_row, g.moved), (Some("old"), None, true));
        // No cursor on screen (the folder is just opening): nothing was moved.
        let mut g = goal(Some("child"), CursorMark::default());
        g.settle(CursorMark { sel_rev: 5, ..Default::default() });
        assert_eq!((g.cursor_name.as_deref(), g.moved), (Some("child"), false));
    }

    #[test]
    fn newer_rebuild_takes_over_the_unfinished_one() {
        // A folder is opening; a quiet refresh comes before its first rows.
        let opening = RebuildGoal { select_first: true, reveal: true, fresh: true, ..Default::default() };
        let mut g = RebuildGoal::default();
        g.supersede(opening);
        assert!(g.select_first && g.reveal && g.fresh && !g.moved);
        // The item to select after a rename outlives a sort by another column.
        let mut g = goal(Some("old"), mark("old", 3, 1));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!(g.cursor_name.as_deref(), Some("renamed"));
        // ... but not a cursor the user has moved since.
        let mut g = goal(Some("other"), mark("other", 7, 2));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!((g.cursor_name.as_deref(), g.moved), (Some("other"), true));
        // A name the newer rebuild asks for itself wins.
        let mut g = goal(Some("created"), mark("old", 3, 1));
        g.supersede(goal(Some("renamed"), mark("old", 3, 1)));
        assert_eq!(g.cursor_name.as_deref(), Some("created"));
    }

    #[test]
    fn typed_filter_waits_only_in_big_folders() {
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN - 1, "a"), None);
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN, "a"), Some(FILTER_DEBOUNCE));
        assert_eq!(filter_delay(FILTER_DEBOUNCE_MIN, ""), None, "clearing the filter never waits");
    }

    #[test]
    fn git_status_waits_for_a_pause_but_not_forever() {
        assert_eq!(git_delay(Duration::ZERO), GIT_DEBOUNCE);
        assert_eq!(git_delay(GIT_DEBOUNCE_MAX - Duration::from_millis(100)), Duration::from_millis(100));
        assert_eq!(git_delay(GIT_DEBOUNCE_MAX * 2), Duration::ZERO);
    }

    #[gpui_kit::test]
    fn watcher_burst_reads_the_git_status_once(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(3, dir.path(), cx);
        // Not a repository: reading the status clears this mark.
        let stale = HashMap::from([("f0.txt".to_string(), 'M')]);
        let patch = |cx: &mut gpui_kit::TestAppContext| {
            win.update(cx, |pane, _, cx| {
                let changed = Entry::new("f1.txt".into(), false, false, 1, None);
                pane.patch_listing(dir.path(), vec![("f1.txt".into(), Some(changed))], cx);
            })
            .unwrap();
        };
        let wait = |cx: &mut gpui_kit::TestAppContext, time| {
            cx.executor().advance_clock(time);
            cx.run_until_parked();
            win.update(cx, |pane, _, _| (pane.git.is_empty(), pane.git_later.is_some())).unwrap()
        };
        win.update(cx, |pane, _, _| pane.git = stale.clone()).unwrap();
        patch(cx);
        assert_eq!(wait(cx, GIT_DEBOUNCE * 2 / 3), (false, true));
        patch(cx);
        assert_eq!(wait(cx, GIT_DEBOUNCE * 2 / 3), (false, true), "the second change starts the wait again");
        assert_eq!(wait(cx, GIT_DEBOUNCE), (true, false));

        // Changes that never pause do not put it off for good.
        win.update(cx, |pane, _, _| pane.git = stale.clone()).unwrap();
        let step = GIT_DEBOUNCE / 2;
        let steps = (0..100).take_while(|_| {
            patch(cx);
            !wait(cx, step).0
        });
        assert!(step * steps.count() as u32 <= GIT_DEBOUNCE_MAX);

        // Asked for directly, it does not wait and replaces the timer.
        win.update(cx, |pane, _, _| pane.git = stale).unwrap();
        patch(cx);
        win.update(cx, |pane, _, cx| pane.refresh_git(cx)).unwrap();
        assert_eq!(wait(cx, Duration::ZERO), (true, false));
    }

    #[gpui_kit::test]
    fn archive_is_looked_up_on_a_worker_then_opened(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&zip, "inside.txt", b"hello", "secret").unwrap();
        let win = pane_with(0, dir.path(), cx);
        let open = |cx: &mut gpui_kit::TestAppContext| {
            win.update(cx, |pane, window, cx| {
                pane.listing.entries = Arc::new(vec![Entry::new("a.zip".into(), false, false, 1, None)]);
                pane.listing.rebuild();
                pane.open_row(0, window, cx);
                assert_eq!(pane.path, dir.path(), "not on the window's thread");
            })
            .unwrap();
        };
        open(cx);
        cx.run_until_parked();
        assert_eq!(win.update(cx, |pane, _, _| pane.path.clone()).unwrap(), zip);

        // The pane went elsewhere meanwhile: it is not pulled away.
        let other = tempfile::tempdir().unwrap();
        win.update(cx, |pane, window, cx| pane.navigate(dir.path().into(), window, cx)).unwrap();
        cx.run_until_parked();
        open(cx);
        win.update(cx, |pane, window, cx| pane.navigate(other.path().into(), window, cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(win.update(cx, |pane, _, _| pane.path.clone()).unwrap(), other.path());
    }

    #[test]
    fn late_shortcut_target_does_not_pull_the_pane_away() {
        let dir = || Some(PathBuf::from("/target"));
        assert_eq!(shortcut_action(dir(), true, false), ShortcutAction::Enter("/target".into()));
        assert_eq!(shortcut_action(dir(), false, false), ShortcutAction::Ignore);
        assert_eq!(shortcut_action(None, true, true), ShortcutAction::Launch);
        assert_eq!(shortcut_action(None, false, false), ShortcutAction::Launch);
        assert_eq!(shortcut_action(None, false, true), ShortcutAction::Ignore, "a file chooser moved on");
    }

    fn numbered(count: usize) -> Vec<Entry> {
        (0..count).map(|i| Entry::new(format!("f{i}.txt"), false, false, 10, None)).collect()
    }

    /// A pane on an empty folder filled with `count` made-up entries.
    fn pane_with(count: usize, dir: &Path, cx: &mut gpui_kit::TestAppContext) -> WindowHandle<FilePane> {
        crate::test_support::init_app(cx);
        let win = cx.add_window(|w, c| FilePane::new(dir.to_path_buf(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            pane.listing.entries = Arc::new(numbered(count));
            pane.listing.rebuild();
        })
        .unwrap();
        win
    }

    #[gpui_kit::test]
    fn background_sort_keeps_the_cursor_moved_meanwhile(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(ASYNC_REBUILD_MIN, dir.path(), cx);
        win.update(cx, |pane, _, cx| {
            pane.set_cursor(5, false, cx);
            // The name column is sorted already: this turns the order around.
            pane.sort_by(COL_NAME, cx);
            assert!(pane._rebuild_task.is_some(), "sorted on a worker");
            pane.set_cursor(20, false, cx);
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            assert!(pane._rebuild_task.is_none());
            assert_eq!(pane.cursor_entry().unwrap().name, "f20.txt");
            assert_eq!(pane.cursor, Some(ASYNC_REBUILD_MIN - 21));
            assert_eq!(pane.anchor, pane.cursor);
            assert_eq!(pane.selected, HashSet::from(["f20.txt".to_string()]));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn patch_growing_past_the_async_limit_keeps_the_rows_usable(cx: &mut gpui_kit::TestAppContext) {
        for frozen in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let win = pane_with(ASYNC_REBUILD_MIN - 1, dir.path(), cx);
            win.update(cx, |pane, window, cx| {
                pane.freeze_order = frozen;
                pane.set_cursor(5, false, cx);
                assert!(Arc::ptr_eq(&pane.listing.entries, &pane.listing.view), "the case that used to drop `view`");
                let new = |name: &str| (name.to_string(), Some(Entry::new(name.into(), false, false, 1, None)));
                pane.patch_listing(dir.path(), vec![new("new1.txt"), new("new2.txt")], cx);
                assert_eq!(pane.listing.entries.len(), ASYNC_REBUILD_MIN + 1);
                assert!(pane._rebuild_task.is_some(), "sorted on a worker");

                // Until the worker is done the old rows stay on screen and work.
                assert_eq!(pane.listing.rows.len(), ASYNC_REBUILD_MIN - 1);
                assert!((0..pane.listing.rows.len()).all(|r| pane.listing.entry(r).is_some()));
                assert_eq!(pane.cursor_entry().unwrap().name, "f5.txt");
                pane.on_select_same_ext(&SelectSameExt, window, cx);
                assert_eq!(pane.selected.len(), ASYNC_REBUILD_MIN - 1);
                pane.on_invert_selection(&InvertSelection, window, cx);
                assert!(pane.selected.is_empty());
                pane.on_select_all(&SelectAll, window, cx);
                assert_eq!(pane.selected.len(), ASYNC_REBUILD_MIN - 1);
            })
            .unwrap();
            cx.run_until_parked();
            win.update(cx, |pane, _, _| {
                assert!(pane._rebuild_task.is_none());
                assert_eq!(pane.listing.rows.len(), ASYNC_REBUILD_MIN + 1);
                assert!(pane.listing.row_of("new1.txt").is_some() && pane.listing.row_of("new2.txt").is_some());
                assert_eq!(pane.cursor_entry().unwrap().name, "f5.txt");
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn stale_row_indices_are_skipped(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(3, dir.path(), cx);
        win.update(cx, |pane, window, cx| {
            pane.listing.view = Arc::new(numbered(1));
            assert_eq!(pane.listing.entry(0).unwrap().name, "f0.txt");
            assert!(pane.listing.entry(1).is_none());
            pane.on_select_all(&SelectAll, window, cx);
            assert_eq!(pane.selected, HashSet::from(["f0.txt".to_string()]));
            pane.on_invert_selection(&InvertSelection, window, cx);
            assert!(pane.selected.is_empty());
            pane.cursor = Some(2);
            pane.on_select_same_ext(&SelectSameExt, window, cx);
            assert!(pane.selected.is_empty(), "no item under the cursor, nothing to compare with");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn password_retry_extracts_into_the_original_folder(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let root = tempfile::tempdir().unwrap();
        let (first, second) = (root.path().join("first"), root.path().join("second"));
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let zip = first.join("locked.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&zip, "inside.txt", b"hello", "secret").unwrap();

        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), first.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.run_until_parked();
        // The jobs run on threads of their own.
        let wait = |vcx: &mut gpui_kit::VisualTestContext, done: &dyn Fn(&mut gpui_kit::VisualTestContext) -> bool| {
            for _ in 0..500 {
                vcx.run_until_parked();
                if done(vcx) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        let asked = |vcx: &mut gpui_kit::VisualTestContext| vcx.update(|window, cx| window.has_active_dialog(cx));

        // The pane has gone elsewhere by the time the password is asked for.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| {
                p.unpack(vec![zip.clone()], false, window, cx);
                p.navigate(second.clone(), window, cx);
            })
        });
        assert!(wait(vcx, &asked), "asks for the password");

        // A wrong password first: the folder must outlive every retry.
        vcx.simulate_input("wrong");
        vcx.simulate_keystrokes("enter");
        assert!(wait(vcx, &asked), "asks again after a wrong password");
        vcx.simulate_input("secret");
        vcx.simulate_keystrokes("enter");
        let out = first.join("inside.txt");
        assert!(wait(vcx, &|_| out.is_file() || second.join("inside.txt").exists()), "extracted");
        assert!(out.is_file(), "into the folder it was started in");
        assert!(!second.join("inside.txt").exists(), "not into the folder open now");
        assert_eq!(pane.read_with(vcx, |p, _| p.path.clone()), second);
    }

    #[gpui_kit::test]
    fn big_read_ahead_listing_is_sorted_on_a_worker(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let big = root.path().join("big");
        std::fs::create_dir(&big).unwrap();
        for name in ["a.txt", "b.txt"] {
            std::fs::write(big.join(name), "x").unwrap();
        }
        let win = pane_with(0, root.path(), cx);
        win.update(cx, |pane, window, cx| {
            read_ahead_put(&big, numbered(ASYNC_REBUILD_MIN));
            pane.navigate(big.clone(), window, cx);
            assert!(pane._rebuild_task.is_some(), "not sorted on the window's thread");
            assert!(pane.listing.rows.is_empty() && pane.first_rows_pending());
        })
        .unwrap();
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            // The quiet refresh brought what is on disk; the cursor waits on
            // the first row as in any folder just opened.
            assert_eq!(pane.listing.rows.len(), 2);
            assert_eq!(pane.cursor, Some(0));
            assert!(!pane.first_rows_pending());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn typed_filter_is_applied_after_a_pause(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let win = pane_with(FILTER_DEBOUNCE_MIN, dir.path(), cx);
        win.update(cx, |pane, _, cx| {
            pane.filter_typed("f99".into(), cx);
            assert_eq!(pane.listing.rows.len(), FILTER_DEBOUNCE_MIN, "waits for a pause");
            pane.filter_typed("f999".into(), cx);
        })
        .unwrap();
        cx.executor().advance_clock(FILTER_DEBOUNCE);
        cx.run_until_parked();
        win.update(cx, |pane, _, cx| {
            assert_eq!(pane.listing.rows.len(), 1);
            // Enter does not wait, and neither does clearing the filter.
            pane.filter_typed("f99".into(), cx);
            pane.flush_filter(cx);
            assert_eq!(pane.listing.rows.len(), 11);
            pane.filter_typed(String::new(), cx);
            assert_eq!(pane.listing.rows.len(), FILTER_DEBOUNCE_MIN);
            // A small folder follows every key.
            pane.listing.entries = Arc::new(numbered(20));
            pane.listing.rebuild();
            pane.filter_typed("f19".into(), cx);
            assert_eq!(pane.listing.rows.len(), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn drag_hint_belongs_to_the_pane_under_the_mouse(cx: &mut gpui_kit::TestAppContext) {
        let (left_dir, right_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let left = pane_with(0, left_dir.path(), cx).entity(cx).unwrap().entity_id();
        let right = cx.new(|_| ()).entity_id();
        let files = [right_dir.path().join("a.txt")];
        cx.update(|cx| {
            let target = |cx: &App| cx.try_global::<DragActionHint>().and_then(|h| h.target.clone());
            // The empty area of the left pane; the same folder is also a row
            // of the right pane and a tab: neither may drop the hint.
            show_drag_hint(&files, left_dir.path(), Some(left), false, true, cx);
            leave_pane_drag_hint(right, cx);
            update_drag_hint(&files, left_dir.path(), false, false, true, cx);
            assert_eq!(target(cx).as_deref(), Some(left_dir.path()));
            leave_pane_drag_hint(left, cx);
            assert_eq!(target(cx), None);
            // A tab's hint outlives the pane the drag has left.
            update_drag_hint(&files, left_dir.path(), true, false, true, cx);
            leave_pane_drag_hint(left, cx);
            assert_eq!(target(cx).as_deref(), Some(left_dir.path()));
            update_drag_hint(&files, left_dir.path(), false, false, true, cx);
            assert_eq!(target(cx), None);
        });
    }

    #[gpui_kit::test]
    fn dragging_over_the_empty_area_names_the_folder_and_escape_cancels(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::create_dir(path.join("sub")).unwrap();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();

        // Rows: the folder, then the file.
        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let at = |x: f32, line: f32| point(list.origin.x + px(x), list.origin.y + px(row_h * line));
        let none = Modifiers::default();
        let target = |vcx: &mut gpui_kit::VisualTestContext| {
            vcx.update(|_, cx| cx.try_global::<DragActionHint>().and_then(|h| h.target.clone()))
        };
        vcx.simulate_mouse_move(at(50., 1.5), None, none);
        vcx.simulate_mouse_down(at(50., 1.5), MouseButton::Left, none);
        vcx.simulate_mouse_move(at(65., 1.5), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "the name of the file starts a drag");

        vcx.simulate_mouse_move(at(65., 4.5), MouseButton::Left, none);
        assert_eq!(target(vcx), Some(path.clone()), "the empty area is the folder of the pane");
        vcx.simulate_mouse_move(at(65., 0.5), MouseButton::Left, none);
        assert_eq!(target(vcx), Some(path.join("sub")), "a folder under the mouse comes first");
        assert_eq!(pane.read_with(vcx, |p, _| p.spring_target.clone()), Some(path.join("sub")));

        vcx.update(|window, cx| pane.update(cx, |p, cx| p.on_clear_selection(&ClearSelection, window, cx)));
        assert!(!vcx.update(|_, cx| cx.has_active_drag()));
        assert_eq!(target(vcx), None);
        pane.read_with(vcx, |p, _| {
            assert_eq!(p.spring_target, None);
            assert_eq!(p.selected, HashSet::from(["a.txt".to_string()]), "only the drag is cancelled");
        });
        vcx.simulate_mouse_up(at(65., 0.5), MouseButton::Left, none);
        assert!(path.join("a.txt").is_file(), "nothing was dropped");
    }

    #[gpui_kit::test]
    fn audit7_watch(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("audit7-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let names = ["note.txt", "Report.DOCX", "Смета.xlsx"];
        for n in names {
            std::fs::write(d.join(n), "original").unwrap();
        }
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let result = win
            .update(cx, |pane, _, c| {
                assert_eq!(pane.listing.rows.len(), 3);
                let mut observed = Vec::new();
                for n in names {
                    let p = d.join(n);
                    std::fs::write(&p, "edited").unwrap();
                    pane.patch_listing(&d, vec![(n.to_string(), fs::entry_of(&p))], c);
                    let count = |pane: &FilePane| pane.listing.entries.iter().filter(|e| e.name == n).count();
                    let changed = count(pane);
                    std::fs::remove_file(&p).unwrap();
                    pane.patch_listing(&d, vec![(n.to_string(), fs::entry_of(&p))], c);
                    let deleted = count(pane);
                    observed.push((changed, deleted));
                }
                observed
            })
            .unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(result, vec![(1, 0); 3]);
    }

    #[gpui_kit::test]
    fn freeze_order_keeps_rows_and_appends_new_entries(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("folderfox-freeze-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("b.txt"), "b").unwrap();
        std::fs::write(d.join("d.txt"), "d").unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let names = |p: &FilePane| {
            p.listing
                .rows
                .iter()
                .filter_map(|&i| p.listing.view.get(i).map(|e| e.name.clone()))
                .collect::<Vec<_>>()
        };
        win.update(cx, |pane, _, c| {
            assert_eq!(names(pane), vec!["b.txt", "d.txt"]);
            pane.toggle_freeze_order(c);
            assert!(pane.is_order_frozen());
            std::fs::write(d.join("a.txt"), "a").unwrap();
            std::fs::write(d.join("c.txt"), "c").unwrap();
            pane.patch_listing(
                &d,
                vec![
                    ("b.txt".into(), fs::entry_of(&d.join("b.txt"))),
                    ("a.txt".into(), fs::entry_of(&d.join("a.txt"))),
                    ("c.txt".into(), fs::entry_of(&d.join("c.txt"))),
                ],
                c,
            );
            let after = names(pane);
            assert_eq!(&after[..2], ["b.txt", "d.txt"], "existing rows keep their order");
            assert!(after[2..].contains(&"a.txt".to_string()) && after[2..].contains(&"c.txt".to_string()));
            pane.toggle_freeze_order(c);
            assert!(!pane.is_order_frozen());
            assert_eq!(names(pane), vec!["a.txt", "b.txt", "c.txt", "d.txt"]);
        })
        .unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[gpui_kit::test]
    fn first_escape_clears_non_empty_filter_even_with_selection(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(crate::settings::General::default());
            crate::motion::init(cx);
            crate::place_names::init(cx);
            crate::tags::init(cx);
            crate::prop_chooser::init(cx);
            icons::IconCache::init(cx);
            crate::preview::ThumbCache::init(cx);
        });
        let d = std::env::temp_dir().join(format!("folderfox-esc-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("alpha.txt"), "1").unwrap();
        std::fs::write(d.join("beta.txt"), "2").unwrap();
        let win = cx.add_window(|w, c| FilePane::new(d.clone(), w, c));
        cx.run_until_parked();
        let _ = win.update(cx, |pane, w, c| {
            assert_eq!(pane.listing.rows.len(), 2);
            pane.set_filter("alpha".into(), c);
            assert_eq!(pane.listing.rows.len(), 1);
            // Select the visible matching row, then press Escape once.
            pane.selected.insert("alpha.txt".into());
            pane.on_clear_selection(&ClearSelection, w, c);
            assert!(pane.listing.filter.is_empty(), "first Escape must clear active filter");
            assert_eq!(pane.listing.rows.len(), 2, "all rows must return immediately");
        });
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nested_new_folder_and_file_paths_create_parents() {
        use super::super::{NameMode, make_name, parse_path_chain};
        assert_eq!(parse_path_chain("a/b/c/").unwrap(), vec!["a", "b", "c"]);
        assert_eq!(parse_path_chain("a\\b\\c").unwrap(), vec!["a", "b", "c"]);
        assert_eq!(parse_path_chain("src/utils/helper.rs").unwrap(), vec!["src", "utils", "helper.rs"]);
        for bad in ["", "/abs", "a//b", "a/./b", "a/../b", "../escape", "C:/x", "C:\\x", "C:x", "a/\0"] {
            assert!(parse_path_chain(bad).is_none(), "{bad:?} must be refused");
        }
        let dir = tempfile::tempdir().unwrap();
        make_name(0, &NameMode::NewFolder, dir.path(), "a/b/c/").unwrap();
        assert!(dir.path().join("a/b/c").is_dir());
        let kind = crate::new_file::Kind::Builtin(0);
        make_name(0, &NameMode::NewFile(kind), dir.path(), "a/b/c.txt").unwrap();
        assert!(dir.path().join("a/b/c.txt").is_file());
        assert!(make_name(0, &NameMode::NewFolder, dir.path(), "../escape").is_err());
        assert!(!dir.path().parent().unwrap().join("escape").exists());
    }

    #[gpui_kit::test]
    fn new_folder_creates_and_renames_inline_and_invalid_keeps_open(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let default_folder = tr("Новая папка").to_string();

        let pane_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let slot = pane_slot.clone();
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(path.clone(), window, cx));
            *slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = pane_slot.borrow().clone().unwrap();
        vcx.run_until_parked();

        // New folder is created on disk at once and inline rename opens in its row.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.on_new_folder(&NewFolder, window, cx));
        });
        vcx.run_until_parked();

        assert!(dir.path().join(&default_folder).is_dir(), "NewFolder must create the folder on disk at once");
        let input = pane.read_with(vcx, |p, _| {
            assert!(p.name_dialog.is_none(), "local NewFolder uses inline rename, not a dialog");
            let inline = p.inline_rename.as_ref().expect("inline rename must open");
            assert_eq!(inline.original, default_folder);
            inline.input.clone()
        });

        // An empty/whitespace name keeps inline rename open.
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value("   ", window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        pane.read_with(vcx, |p, _| {
            assert!(p.inline_rename.is_some(), "invalid name must keep inline rename open");
        });
        assert!(dir.path().join(&default_folder).is_dir(), "invalid rename must not touch the created folder");

        // Enter with a valid name renames the folder on disk.
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value("CreatedByTest", window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        assert!(dir.path().join("CreatedByTest").is_dir(), "Enter must rename the created folder on disk");
        assert!(!dir.path().join(&default_folder).exists());
        pane.read_with(vcx, |p, _| {
            assert!(p.inline_rename.is_none(), "inline rename must close after commit");
        });

        // Escape cancels inline rename without deleting the newly created item.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.on_new_folder(&NewFolder, window, cx));
        });
        vcx.run_until_parked();
        assert!(dir.path().join(&default_folder).is_dir());
        vcx.update(|window, cx| {
            let input = pane.read(cx).inline_rename.as_ref().expect("inline rename").input.clone();
            input.update(cx, |s, cx| s.set_value("CancelledName", window, cx));
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(dir.path().join(&default_folder).is_dir(), "Escape must keep the created folder");
        assert!(!dir.path().join("CancelledName").exists());
        pane.read_with(vcx, |p, _| assert!(p.inline_rename.is_none(), "Escape must close inline rename"));
        assert!(
            vcx.update(|window, cx| pane.read(cx).focus_handle().is_focused(window)),
            "Escape must keep focus on the pane"
        );
    }

    #[gpui_kit::test]
    fn inline_rename_nested_path_creates_parents_and_rejects_traversal(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let default_folder = tr("Новая папка").to_string();

        let pane_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let slot = pane_slot.clone();
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(path.clone(), window, cx));
            *slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = pane_slot.borrow().clone().unwrap();
        vcx.run_until_parked();

        // Inline rename of a newly created folder to a nested relative path.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.on_new_folder(&NewFolder, window, cx));
        });
        vcx.run_until_parked();
        let input = pane.read_with(vcx, |p, _| {
            let inline = p.inline_rename.as_ref().expect("inline rename must open");
            assert_eq!(inline.dir, dir.path());
            assert_eq!(inline.original_path, dir.path().join(&default_folder));
            inline.input.clone()
        });
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value("sub/nested", window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();

        assert!(dir.path().join("sub/nested").is_dir(), "nested inline rename must create parent folders");
        assert!(!dir.path().join(&default_folder).exists());
        pane.read_with(vcx, |p, _| {
            assert!(p.inline_rename.is_none(), "inline rename must close after nested commit");
            assert_eq!(p.selected, HashSet::from(["sub".to_string()]));
        });

        // A newly created file can likewise move into a nested path.
        let kind = crate::new_file::Kind::Builtin(0);
        let default_file = crate::new_file::default_name(&kind);
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.new_file(kind.clone(), window, cx));
        });
        vcx.run_until_parked();
        assert!(dir.path().join(&default_file).is_file());
        let input = pane.read_with(vcx, |p, _| {
            p.inline_rename.as_ref().expect("file inline rename must open").input.clone()
        });
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value("notes/sub/note.txt", window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(dir.path().join("notes/sub/note.txt").is_file(), "nested file inline rename must create parents");
        assert!(!dir.path().join(&default_file).exists());

        // Traversal is refused and keeps the inline rename open without touching disk.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.on_new_folder(&NewFolder, window, cx));
        });
        vcx.run_until_parked();
        let input = pane.read_with(vcx, |p, _| {
            p.inline_rename.as_ref().expect("second folder inline rename must open").input.clone()
        });
        let escape_name = format!("folderfox_escape_{}", std::process::id());
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value(format!("../{escape_name}"), window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(!dir.path().parent().unwrap().join(&escape_name).exists(), "traversal must not escape the folder");
        assert!(dir.path().join(&default_folder).is_dir(), "invalid nested name must leave the created folder");
        pane.read_with(vcx, |p, _| {
            assert!(p.inline_rename.is_some(), "invalid nested path must keep inline rename open");
        });
    }

    #[gpui_kit::test]
    fn inline_rename_does_not_touch_foreign_item_after_navigation(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let dir_a = dir.path().join("a");
        let dir_b = dir.path().join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let default_folder = tr("Новая папка").to_string();
        let foreign = dir_b.join(&default_folder);
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(foreign.join("keep.txt"), "foreign").unwrap();

        let pane_slot: std::rc::Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let slot = pane_slot.clone();
        let opened = dir_a.clone();
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened.clone(), window, cx));
            *slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = pane_slot.borrow().clone().unwrap();
        vcx.run_until_parked();

        // Create in dir_a and start inline rename, then navigate to dir_b which
        // already has a folder with the same original name.
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.on_new_folder(&NewFolder, window, cx));
        });
        vcx.run_until_parked();
        let input = pane.read_with(vcx, |p, _| {
            let inline = p.inline_rename.as_ref().expect("inline rename must open");
            assert_eq!(inline.dir, dir_a);
            assert_eq!(inline.original, default_folder);
            inline.input.clone()
        });
        vcx.update(|window, cx| {
            input.update(cx, |s, cx| {
                s.set_value("RenamedAway", window, cx);
                s.focus(window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            pane.update(cx, |p, cx| p.navigate(dir_b.clone(), window, cx));
        });
        vcx.run_until_parked();

        pane.read_with(vcx, |p, _| {
            assert!(p.inline_rename.is_none(), "navigation must drop inline rename");
        });
        assert!(foreign.is_dir(), "dir_b's same-named folder must remain untouched");
        assert_eq!(std::fs::read_to_string(foreign.join("keep.txt")).unwrap(), "foreign");
        assert!(!dir_b.join("RenamedAway").exists(), "no foreign item may be renamed");
        assert!(dir_a.join(&default_folder).is_dir(), "dir_a's created folder stays under its original name");
        assert!(!dir_a.join("RenamedAway").exists());
    }

    #[gpui_kit::test]
    fn parent_row_is_never_selected_or_a_file_target(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(|cx| {
            cx.set_global(crate::settings::General {
                show_parent_row: true,
                ..crate::settings::General::default()
            })
        });
        let root = std::env::temp_dir().join(format!("folderfox-parent-row-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let child = root.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("a.txt"), "x").unwrap();
        let win = cx.add_window(|window, cx| FilePane::new(child.clone(), window, cx));
        cx.run_until_parked();
        win.update(cx, |pane, window, cx| {
            use super::super::*;
            assert!(pane.listing.has_parent_row(), "parent row must be at the top");
            let first = pane.listing.entry(0).expect("parent row");
            assert_eq!(first.name, PARENT_ROW_NAME);
            assert!(is_parent_entry(first));
            // SelectAll must skip the synthetic parent row.
            pane.on_select_all(&SelectAll, window, cx);
            let paths = pane.selected_paths();
            assert_eq!(paths, vec![child.join("a.txt")]);
            assert!(!paths.iter().any(|p| p.ends_with("..")));
            // Clicking or extending onto the parent row never selects it.
            pane.set_cursor(0, false, cx);
            assert!(!pane.selected.contains(PARENT_ROW_NAME));
            assert!(pane.selected_paths().is_empty());
            assert!(pane.selected_entries().is_empty());
            assert!(pane.cursor_item().is_none());
            pane.toggle_row(0, cx);
            assert!(pane.selected_paths().is_empty());
            pane.set_cursor(0, true, cx);
            assert!(!pane.selected.contains(PARENT_ROW_NAME));
            // Enter on ".." navigates to the parent folder.
            pane.set_cursor(0, false, cx);
            assert_eq!(pane.path, child);
            pane.on_open(&Open, window, cx);
            assert_eq!(pane.path, root);
        })
        .unwrap();
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui_kit::test]
    fn history_jump_transitions_stacks_and_cap_history(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let root = std::env::temp_dir().join(format!("folderfox-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs: Vec<PathBuf> = ["a", "b", "c", "d"]
            .iter()
            .map(|name| root.join(name))
            .collect();
        for d in &dirs {
            std::fs::create_dir_all(d).unwrap();
        }
        let (a, b, c, d) = (dirs[0].clone(), dirs[1].clone(), dirs[2].clone(), dirs[3].clone());
        let win = cx.add_window(|window, cx| FilePane::new(a.clone(), window, cx));
        cx.run_until_parked();
        win.update(cx, |pane, window, cx| {
            use super::super::*;
            pane.navigate(b.clone(), window, cx);
            pane.navigate(c.clone(), window, cx);
            pane.navigate(d.clone(), window, cx);
            assert_eq!(pane.path, d);
            assert_eq!(pane.back_history(), vec![c.clone(), b.clone(), a.clone()]);
            assert!(pane.forward_history().is_empty());

            pane.jump_back(2, cx);
            assert_eq!(pane.path, b);
            assert_eq!(pane.back_history(), vec![a.clone()]);
            assert_eq!(pane.forward_history(), vec![c.clone(), d.clone()]);
            assert_eq!(pane.forward, vec![d.clone(), c.clone()]);

            pane.jump_forward(1, cx);
            assert_eq!(pane.path, c);
            assert_eq!(pane.back_history(), vec![b.clone(), a.clone()]);
            assert_eq!(pane.forward_history(), vec![d.clone()]);
            assert_eq!(pane.forward, vec![d.clone()]);

            pane.jump_forward(1, cx);
            assert_eq!(pane.path, d);
            assert_eq!(pane.back_history(), vec![c.clone(), b.clone(), a.clone()]);
            assert!(pane.forward_history().is_empty());

            // Jumping past the start clamps at the oldest and preserves order.
            pane.jump_back(99, cx);
            assert_eq!(pane.path, a);
            assert!(pane.back_history().is_empty());
            assert_eq!(pane.forward_history(), vec![b.clone(), c.clone(), d.clone()]);

            // The menu helper caps what it lists, most recent first.
            pane.back = (0..HISTORY_MENU_MAX + 5).map(|i| PathBuf::from(format!("/back/{i}"))).collect();
            let back = pane.back_history();
            assert_eq!(back.len(), HISTORY_MENU_MAX);
            assert_eq!(back[0], PathBuf::from(format!("/back/{}", HISTORY_MENU_MAX + 4)));
            pane.forward = (0..HISTORY_MENU_MAX + 5)
                .map(|i| PathBuf::from(format!("/fwd/{i}")))
                .collect();
            let fwd = pane.forward_history();
            assert_eq!(fwd.len(), HISTORY_MENU_MAX);
            assert_eq!(fwd[0], PathBuf::from(format!("/fwd/{}", HISTORY_MENU_MAX + 4)));
        })
        .unwrap();
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&root);
    }
}

    use super::{Change, Pending, WATCH_PATCH_MAX, apply_band_selection, classify, git_status, glob_match};
    use std::collections::HashSet;

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn band_selection_plain_replaces_selection() {
        let base = set(&["a", "b"]);
        let in_band = vec!["b".to_string(), "c".to_string()];
        assert_eq!(apply_band_selection(&base, &in_band, false, false), set(&["b", "c"]));
    }

    #[test]
    fn band_selection_shift_adds_to_base() {
        let base = set(&["a", "b"]);
        let in_band = vec!["b".to_string(), "c".to_string()];
        assert_eq!(apply_band_selection(&base, &in_band, false, true), set(&["a", "b", "c"]));
    }

    #[test]
    fn band_selection_ctrl_flips_items_in_band() {
        let base = set(&["a", "b"]);
        let in_band = vec!["b".to_string(), "c".to_string()];
        let got = apply_band_selection(&base, &in_band, true, false);
        assert_eq!(got, set(&["a", "c"]), "already selected items in the band must be removed");
        assert!(got.contains("c"), "unselected items in the band must be added");
        assert!(got.contains("a"), "items outside the band keep their base state");
        assert!(!got.contains("b"));
    }

    #[test]
    fn sanitize_filename_replaces_invalid_characters() {
        use super::sanitize_filename;
        assert_eq!(sanitize_filename(r#"План: "A/B\C|D"*?<>.txt"#), "План - 'A-B-C-D'.txt");
        assert_eq!(sanitize_filename("a  :  b::c"), "a - b - - c");
        assert_eq!(sanitize_filename("a:b"), "a - b");
    }

    #[test]
    fn sanitize_filename_preserves_valid_names_and_trims_suffixes() {
        use super::sanitize_filename;
        assert_eq!(sanitize_filename(".тест  1.tar.gz"), ".тест  1.tar.gz");
        assert_eq!(sanitize_filename("file. . ? "), "file");
        assert_eq!(sanitize_filename("*?<>... "), "");
        assert_eq!(sanitize_filename(""), "");
    }

    #[test]
    fn disambiguate_middle_name_separates_similar_long_filenames() {
        let a = "Договор на разработку 12 декабря 2026 года.txt";
        let b = "Договор на разработку 18 декабря 2026 года.txt";
        let visible = [a, b];
        let da = super::disambiguate_middle_name(a, &visible, 28).expect("must disambiguate colliding name a");
        let db = super::disambiguate_middle_name(b, &visible, 28).expect("must disambiguate colliding name b");
        assert_ne!(da, db, "colliding long filenames must render differently");
        assert!(da.contains("12") && db.contains("18"), "diff segment must stay visible: {da:?} vs {db:?}");
        assert!(da.ends_with(".txt") && db.ends_with(".txt"));
        // Non-colliding name returns None so native GPUI ellipsis handles it.
        assert!(super::disambiguate_middle_name("Уникальный_файл_очень_длинного_названия_2026.pdf", &visible, 28).is_none());
    }

    #[test]
    fn changing_now_expires_old_entries_and_caps_the_list() {
        use super::{
            CHANGING_NOW_MAX, CHANGING_NOW_TTL, ChangingEntry, active_changing_names_at, note_changing_now,
            prune_changing_now,
        };
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let old = now.checked_sub(CHANGING_NOW_TTL + Duration::from_secs(1)).unwrap();
        let mut entries: Vec<ChangingEntry> = Vec::new();
        note_changing_now(&mut entries, "old.txt".into(), old);
        note_changing_now(&mut entries, "old.txt".into(), old);
        assert_eq!(entries.len(), 1, "the same name stays one entry");
        note_changing_now(&mut entries, "fresh.txt".into(), now);
        assert_eq!(active_changing_names_at(&entries, now), vec!["fresh.txt".to_string()]);
        assert!(prune_changing_now(&mut entries, now));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "fresh.txt");
        assert!(!prune_changing_now(&mut entries, now));
        for i in 0..(CHANGING_NOW_MAX + 10) {
            note_changing_now(&mut entries, format!("f{i}.txt"), now);
        }
        assert_eq!(entries.len(), CHANGING_NOW_MAX);
        assert_eq!(entries.first().unwrap().name, "f10.txt");
        assert_eq!(entries.last().unwrap().name, format!("f{}.txt", CHANGING_NOW_MAX + 9));
    }

    #[test]
    fn read_ahead_cache_hits_expires_and_invalidates() {
        use super::{
            READ_AHEAD_TTL, read_ahead_get_at, read_ahead_invalidate, read_ahead_put_at, read_ahead_take,
        };
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        let base = std::env::temp_dir().join(format!("folderfox-read-ahead-{}", std::process::id()));
        let dir = base.join("hit");
        let entries = vec![crate::fs::Entry::new("a.txt".into(), false, false, 1, None)];
        let now = Instant::now();
        read_ahead_put_at(&dir, Arc::new(entries), now);
        let hit = read_ahead_get_at(&dir, now + Duration::from_secs(5)).expect("cache hit before TTL");
        assert_eq!(hit.len(), 1);
        read_ahead_invalidate(&dir);
        assert!(
            read_ahead_get_at(&dir, now + Duration::from_secs(5)).is_none(),
            "invalidation drops the cached listing"
        );
        read_ahead_put_at(&dir, Arc::new(Vec::new()), now);
        assert!(
            read_ahead_get_at(&dir, now + READ_AHEAD_TTL).is_none(),
            "entry expires at TTL"
        );
        let other = base.join("take");
        read_ahead_put_at(&other, Arc::new(Vec::new()), now);
        assert!(read_ahead_take(&other).is_some());
        assert!(read_ahead_take(&other).is_none());
    }

    #[test]
    fn frozen_watch_patch_keeps_order_and_appends_new_entries() {
        let mk = |name: &str, size: u64| crate::fs::Entry {
            name: name.into(),
            name_lower: name.to_lowercase(),
            is_dir: false,
            link: false,
            broken: false,
            encrypted: false,
            sync_state: crate::fs::CloudSyncState::None,
            size,
            modified: None,
            hidden: false,
            system: false,
            ext: "txt".into(),
            extra: None,
        };
        let base = vec![mk("b.txt", 1), mk("d.txt", 2)];
        let patched = super::apply_watch_patch_mode(
            &base,
            vec![
                ("b.txt".into(), Some(mk("b.txt", 9))),
                ("a.txt".into(), Some(mk("a.txt", 3))),
                ("d.txt".into(), None),
            ],
            true,
        );
        let names: Vec<&str> = patched.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b.txt", "a.txt"]);
        assert_eq!(patched[0].size, 9);
    }

    #[test]
    fn apply_watch_patch_adds_updates_and_removes_entries() {
        let mk = |name: &str, size: u64| crate::fs::Entry {
            name: name.into(),
            name_lower: name.to_lowercase(),
            is_dir: false,
            link: false,
            broken: false,
            encrypted: false,
            sync_state: crate::fs::CloudSyncState::None,
            size,
            modified: None,
            hidden: false,
            system: false,
            ext: "txt".into(),
            extra: None,
        };
        let base = vec![mk("keep.txt", 1), mk("update.txt", 2), mk("remove.txt", 3)];
        let patched = super::apply_watch_patch(
            &base,
            vec![
                ("update.txt".into(), Some(mk("update.txt", 99))),
                ("remove.txt".into(), None),
                ("added.txt".into(), Some(mk("added.txt", 7))),
            ],
        );
        let map: std::collections::HashMap<_, _> = patched.into_iter().map(|e| (e.name, e.size)).collect();
        assert_eq!(map.get("keep.txt"), Some(&1));
        assert_eq!(map.get("update.txt"), Some(&99));
        assert_eq!(map.get("added.txt"), Some(&7));
        assert!(!map.contains_key("remove.txt"));
    }

    #[test]
    fn pending_changes_stay_small_in_a_burst() {
        let mut p = Pending::default();
        p.add((0..10).map(|i| Change::Name(format!("f{i}"))));
        assert_eq!(p.take(), ((0..10).map(|i| format!("f{i}")).collect(), false));
        // More names than a patch takes: one rescan, no names kept.
        p.add((0..WATCH_PATCH_MAX + 50).map(|i| Change::Name(format!("f{i}"))));
        assert!(p.names.is_empty() && p.rescan);
        p.add([Change::Name("late".into())]);
        assert!(p.names.is_empty());
        assert_eq!(p.take(), (HashSet::new(), true));
        assert_eq!(p.take(), (HashSet::new(), false), "taken once");
    }

    #[test]
    fn rows_are_indexed_by_key() {
        use super::*;
        let entries: Vec<Entry> = ["b.txt", "a.txt", ".hidden", "dir"]
            .iter()
            .map(|n| Entry::new(n.to_string(), *n == "dir", n.starts_with('.'), 1, None))
            .collect();
        let out = compute_rows(RebuildInput {
            entries: Arc::new(entries),
            filter: String::new(),
            tag_query: None,
            tags: None,
            base_path: PathBuf::new(),
            spec: FilterSpec::default(),
            group: Group::None,
            collapsed: HashSet::new(),
            dir_sizes: HashMap::new(),
            show_hidden: false,
            show_system: false,
            parent_row: false,
            sort_col: COL_NAME,
            sort_desc: false,
            sort_secondary: None,
            freeze: false,
        });
        // Folders first, then by name; hidden left out and not indexed.
        let names: Vec<&str> = out.rows.iter().map(|&i| out.view[i].name.as_str()).collect();
        assert_eq!(names, ["dir", "a.txt", "b.txt"]);
        assert_eq!(out.row_index.get("a.txt"), Some(&1));
        assert!(!out.row_index.contains_key(".hidden"));
    }

    #[test]
    fn multi_sort_orders_by_primary_then_secondary() {
        use super::*;
        let entries: Vec<Entry> = vec![
            Entry::new("a.txt".into(), false, false, 10, None),
            Entry::new("b.txt".into(), false, false, 30, None),
            Entry::new("c.log".into(), false, false, 20, None),
            Entry::new("d.log".into(), false, false, 5, None),
            Entry::new("folder".into(), true, false, 1, None),
        ];
        let rows_for = |sort_col: usize, sort_desc: bool, sort_secondary: Option<(usize, bool)>| {
            let out = compute_rows(RebuildInput {
                entries: Arc::new(entries.clone()),
                filter: String::new(),
                tag_query: None,
                tags: None,
                base_path: PathBuf::new(),
                spec: FilterSpec::default(),
                group: Group::None,
                collapsed: HashSet::new(),
                dir_sizes: HashMap::new(),
                show_hidden: false,
                show_system: false,
                parent_row: false,
                sort_col,
                sort_desc,
                sort_secondary,
                freeze: false,
            });
            out.rows.iter().map(|&i| out.view[i].name.clone()).collect::<Vec<_>>()
        };
        // Type ascending, then Size descending (not name order inside a type).
        let desc_size = rows_for(COL_TYPE, false, Some((COL_SIZE, true)));
        assert_eq!(desc_size, ["folder", "c.log", "d.log", "b.txt", "a.txt"]);
        // Flipping the secondary direction reverses the tie-break.
        let asc_size = rows_for(COL_TYPE, false, Some((COL_SIZE, false)));
        assert_eq!(asc_size, ["folder", "d.log", "c.log", "a.txt", "b.txt"]);
        // Without the secondary the ties fall back to natural name order.
        let name_ties = rows_for(COL_TYPE, false, None);
        assert_eq!(name_ties, ["folder", "c.log", "d.log", "a.txt", "b.txt"]);
    }

    #[test]
    fn header_clicks_toggle_and_clear_secondary_sort() {
        use super::*;
        let (mut col, mut desc, mut secondary) = (COL_NAME, false, None);
        let click = |col: usize, shift: bool, sort_col: &mut usize, sort_desc: &mut bool, sec: &mut Option<(usize, bool)>| {
            apply_header_sort(sort_col, sort_desc, sec, col, shift);
        };
        // Shift+click on a second column starts a secondary sort.
        click(COL_SIZE, true, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_NAME, false, Some((COL_SIZE, false))));
        // Shift+click on that secondary column flips its direction.
        click(COL_SIZE, true, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_NAME, false, Some((COL_SIZE, true))));
        // Shift+click on a third column replaces the secondary sort.
        click(COL_TYPE, true, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_NAME, false, Some((COL_TYPE, false))));
        // Shift+click on the primary toggles it and keeps the secondary.
        click(COL_NAME, true, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_NAME, true, Some((COL_TYPE, false))));
        // Plain click on the primary toggles it and clears the secondary.
        click(COL_NAME, false, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_NAME, false, None));
        // Plain click on another column makes it primary ascending, no secondary.
        click(COL_SIZE, true, &mut col, &mut desc, &mut secondary);
        click(COL_MODIFIED, false, &mut col, &mut desc, &mut secondary);
        assert_eq!((col, desc, secondary), (COL_MODIFIED, false, None));
    }

    #[test]
    fn watch_events_become_changes() {
        use notify::event::{AccessKind, CreateKind, Event, EventKind, Flag, RemoveKind};
        use std::path::PathBuf;
        let dir = PathBuf::from("/d");
        let ev = |kind, paths: &[&str]| Ok(Event { kind, paths: paths.iter().map(PathBuf::from).collect(), attrs: Default::default() });
        // Our own read of the folder must not cause another read.
        assert!(classify(&dir, ev(EventKind::Access(AccessKind::Any), &["/d"])).is_empty());
        assert_eq!(classify(&dir, ev(EventKind::Create(CreateKind::File), &["/d/a"])), vec![Change::Name("a".into())]);
        assert_eq!(classify(&dir, ev(EventKind::Remove(RemoveKind::Folder), &["/d"])), vec![Change::Rescan]);
        assert!(classify(&dir, ev(EventKind::Modify(notify::event::ModifyKind::Any), &["/d"])).is_empty());
        let mut overflow = Event::new(EventKind::Other);
        overflow = overflow.set_flag(Flag::Rescan);
        assert_eq!(classify(&dir, Ok(overflow)), vec![Change::Rescan]);
    }

    #[test]
    fn git_marks_ignored_entries() {
        let dir = std::env::temp_dir().join(format!("folderfox-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["vendor", "var/cache"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for (f, text) in [
            (".gitignore", "vendor/\n*.log\nvar/cache/\n"),
            ("vendor/a.php", "x"),
            ("app.log", "x"),
            ("var/cache/c", "x"),
            ("var/keep", "x"),
            ("main.php", "x"),
        ] {
            std::fs::write(dir.join(f), text).unwrap();
        }
        let ok = crate::gitcmd::git(&dir).args(["init", "-q"]).status();
        if !ok.is_ok_and(|s| s.success()) {
            return; // no git here
        }
        let status = git_status(&dir);
        assert_eq!(status.get("vendor"), Some(&'!'), "{status:?}");
        assert_eq!(status.get("app.log"), Some(&'!'), "{status:?}");
        // Only something inside is ignored: var itself is untracked.
        assert_eq!(status.get("var"), Some(&'?'), "{status:?}");
        assert_eq!(status.get("main.php"), Some(&'?'), "{status:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    fn g(p: &str, t: &str) -> bool {
        glob_match(&p.chars().collect::<Vec<_>>(), &t.chars().collect::<Vec<_>>())
    }

    #[test]
    fn globs() {
        assert!(g("*.jpg", "photo.jpg"));
        assert!(!g("*.jpg", "photo.jpeg"));
        assert!(g("img_??.*", "img_01.png"));
        assert!(g("*", ""));
        assert!(!g("a*b", "acd"));
    }

    #[test]
    fn batch_rename_clamps_width_and_isolates_dirs() {
        use std::path::PathBuf;
        let items = vec![
            (PathBuf::from("/dir_a/x.txt"), None),
            (PathBuf::from("/dir_b/y.txt"), None),
        ];
        // Giant width clamps to 16 digits; identical names in separate folders do not collide.
        let (plan, err) = super::build_rename_plan(&items, "item_{n:9999999999}", "", "", false, 0);
        assert!(err.is_none());
        assert_eq!(plan[0].1, "item_0000000000000001");
        assert_eq!(plan[1].1, "item_0000000000000002");

        let cross = vec![
            (PathBuf::from("/dir_a/x.txt"), None),
            (PathBuf::from("/dir_b/x.txt"), None),
        ];
        let (plan, err) = super::build_rename_plan(&cross, "same.txt", "", "", false, 0);
        assert!(err.is_none(), "different directories must not collide: {err:?}");
        assert_eq!(plan[0].1, "same.txt");

        let same_dir = vec![
            (PathBuf::from("/dir_a/x.txt"), None),
            (PathBuf::from("/dir_a/y.txt"), None),
        ];
        let (_, err) = super::build_rename_plan(&same_dir, "same.txt", "", "", false, 0);
        assert!(err.is_some());
    }

    #[test]
    fn stages_archive_entries_for_external_drag() {
        let tmp = tempfile::tempdir().unwrap();
        let arc = tmp.path().join("pack.zip");
        let files: [(&str, &[u8]); 2] = [("dir/a.txt", b"alpha"), ("b.txt", b"beta")];
        folderfox_archive::zip_arc::write_memory_entries(&arc, &files).unwrap();
        let paths = vec![arc.join("dir/a.txt"), arc.join("b.txt")];
        assert!(paths.iter().all(|p| super::fs::archive::is_inside(p)));

        let base = tmp.path().join("stage");
        let staged = crate::dragout::stage_archive_entries_in(&base, &paths, crate::dragout::DRAG_STAGE_LIMIT)
            .expect("entries should be staged");
        assert_eq!(staged.len(), 2);
        let names: Vec<String> = staged
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert_eq!(std::fs::read_to_string(&staged[0]).unwrap(), "alpha");
        assert_eq!(std::fs::read_to_string(&staged[1]).unwrap(), "beta");
        assert!(staged.iter().all(|p| p.starts_with(&base)));

        // Over the size limit: refused without creating another staging folder.
        let before: Vec<_> = std::fs::read_dir(&base).unwrap().collect();
        assert!(crate::dragout::stage_archive_entries_in(&base, &paths, 4).is_none());
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), before.len());

        // Encrypted archive without the password: refused cleanly.
        let enc = tmp.path().join("secret.zip");
        folderfox_archive::zip_arc::write_aes256_entry(&enc, "secret.txt", b"classified", "pw-42").unwrap();
        assert!(crate::dragout::stage_archive_entries_in(&base, &[enc.join("secret.txt")], crate::dragout::DRAG_STAGE_LIMIT).is_none());
    }

    #[test]
    fn prune_staging_removes_old_dirs_only() {
        use std::time::{Duration, SystemTime};
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("folderfox-drag");
        let old = base.join("ff-drag-old");
        let fresh = base.join("ff-drag-fresh");
        let foreign = base.join("unrelated");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::create_dir_all(&foreign).unwrap();
        std::fs::write(old.join("a.txt"), "old").unwrap();
        std::fs::write(fresh.join("b.txt"), "fresh").unwrap();

        // Cutoff in the past: nothing is older than it yet.
        crate::dragout::prune_staging_before(&base, SystemTime::now() - Duration::from_secs(3600));
        assert!(old.exists() && fresh.exists() && foreign.exists());

        // Cutoff in the future: every existing staging folder is stale, foreign untouched.
        crate::dragout::prune_staging_before(&base, SystemTime::now() + Duration::from_secs(3600));
        assert!(!old.exists());
        assert!(!fresh.exists());
        assert!(foreign.exists());
    }

#[cfg(test)]
mod drag_preview_and_details_tests {
    use super::super::*;
    use core::prelude::v1::test;
    use std::rc::Rc;

    #[test]
    fn drag_preview_visual_covers_file_folder_and_multi() {
        let base = Path::new("/tmp/drag-preview-tests");
        let file = Entry::new("photo.png".into(), false, false, 12, None);
        let file_path = base.join("photo.png");
        match DragVisual::from_entry(base, &file, file_path.clone(), 1) {
            DragVisual::Single(item) => {
                assert_eq!(item.path, file_path);
                assert!(matches!(item.fallback, IconName::File));
                assert!(!item.is_dir);
                assert!(item.allow_thumb, "images may show a cached thumbnail");
            }
            _ => panic!("one file should use a single-item visual"),
        }
        let folder = Entry::new("Photos".into(), true, false, 0, None);
        match DragVisual::from_entry(base, &folder, base.join("Photos"), 1) {
            DragVisual::Single(item) => {
                assert!(matches!(item.fallback, IconName::Folder));
                assert!(item.is_dir);
                assert!(!item.allow_thumb, "folders never ask the thumbnail cache");
            }
            _ => panic!("one folder should use a single-item visual"),
        }
        match DragVisual::from_entry(base, &file, file_path, 3) {
            DragVisual::Multiple { first: Some(item), count } => {
                assert_eq!(count, 3);
                assert_eq!(item.path, base.join("photo.png"));
            }
            _ => panic!("several files should use a multiple-item visual with a count"),
        }
        let paths = [PathBuf::from("/x/a.txt"), PathBuf::from("/x/b.txt")];
        match DragVisual::from_paths(&paths, &[false, false]) {
            DragVisual::Multiple { first: Some(item), count: 2 } => {
                assert_eq!(item.path, paths[0]);
                assert!(matches!(item.fallback, IconName::File));
            }
            _ => panic!("several shelf paths should use a multiple-item visual"),
        }
        match DragVisual::from_paths(&[], &[]) {
            DragVisual::Icon(Lucide::Files) => {}
            _ => panic!("an empty shelf drag should fall back to the Files icon"),
        }
    }

    #[test]
    fn details_rows_stretch_only_when_the_name_fills_the_width() {
        assert!(FilePane::details_row_fills_width(None));
        assert!(!FilePane::details_row_fills_width(Some(400.)));
    }

    #[gpui_kit::test]
    fn details_row_drags_from_any_column_and_empty_space_belongs_to_the_pane(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let none = Modifiers::default();
        let row_y = list.origin.y + px(row_h * 0.5);

        // A press on the Type column drags the row, not just its name.
        let on_column = point(list.origin.x + px(650.), row_y);
        vcx.simulate_mouse_down(on_column, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(on_column.x + px(18.), on_column.y), MouseButton::Left, none);
        assert!(
            vcx.update(|_, cx| cx.has_active_drag()),
            "dragging any column of a Details row drags the files"
        );
        vcx.simulate_mouse_up(point(on_column.x + px(18.), on_column.y), MouseButton::Left, none);
        vcx.update(|window, cx| cx.stop_active_drag(window));
        vcx.run_until_parked();

        // The empty area past the last column is background: it clears the
        // selection and starts a rubber band instead of selecting the row.
        let beyond_row = point(list.origin.x + px(1000.), row_y);
        vcx.simulate_mouse_down(beyond_row, MouseButton::Left, none);
        pane.read_with(vcx, |p, _| {
            assert!(p.selected.is_empty(), "a press past the last column hits the pane background");
            assert!(p.band.is_some(), "the pane background press arms a band");
        });
        vcx.simulate_mouse_up(beyond_row, MouseButton::Left, none);
        vcx.run_until_parked();
    }

    #[gpui_kit::test]
    fn context_menu_opens_on_row_and_background_without_double_lease(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "x").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1100.), px(800.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let none = Modifiers::default();

        // Right-click a Details row: the pane is borrowed inside `update_in`
        // when the menu is built, so re-reading the entity would panic.
        let row_at = point(list.origin.x + px(80.), list.origin.y + px(row_h * 0.5));
        vcx.simulate_mouse_down(row_at, MouseButton::Right, none);
        vcx.simulate_mouse_up(row_at, MouseButton::Right, none);
        vcx.run_until_parked();
        vcx.run_until_parked();
        pane.read_with(vcx, |p, _| {
            assert!(p.ctx_menu.is_some(), "right-clicking a row must open the context menu");
            assert_eq!(p.selected_paths(), vec![path.join("a.txt")]);
        });

        // Close the row menu, then right-click the empty background below it.
        pane.update(vcx, |p, cx| {
            p.ctx_menu = None;
            cx.notify();
        });
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        let empty_at = point(list.origin.x + px(80.), list.origin.y + px(row_h * 4.5));
        vcx.simulate_mouse_down(empty_at, MouseButton::Right, none);
        vcx.simulate_mouse_up(empty_at, MouseButton::Right, none);
        vcx.run_until_parked();
        vcx.run_until_parked();
        pane.read_with(vcx, |p, _| {
            assert!(p.ctx_menu.is_some(), "right-clicking the background must open the context menu");
            assert!(p.selected.is_empty(), "background right-click clears the selection");
        });
    }

    #[gpui_kit::test]
    fn multi_select_drag_from_non_name_column_carries_both_paths(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("a.txt"), "a").unwrap();
        std::fs::write(path.join("b.txt"), "b").unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let (pane_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.run_until_parked();
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        vcx.run_until_parked();

        let (list, row_h) = pane.read_with(vcx, |p, _| (p.list_geometry().0, p.row_height()));
        let (row_a, row_b) = pane.read_with(vcx, |p, _| {
            let find = |name: &str| {
                (0..p.listing.rows.len())
                    .find(|&r| p.listing.entry(r).is_some_and(|e| e.name == name))
                    .unwrap_or_else(|| panic!("row {name}"))
            };
            (find("a.txt"), find("b.txt"))
        });
        let row_y = |row: usize| list.origin.y + px(row_h * (row as f32 + 0.5));
        let col_x = list.origin.x + px(650.);

        let ctrl = Modifiers { control: true, ..Modifiers::default() };
        vcx.simulate_click(point(col_x, row_y(row_a)), ctrl);
        vcx.simulate_click(point(col_x, row_y(row_b)), ctrl);
        vcx.run_until_parked();
        let mut want = vec![path.join("a.txt"), path.join("b.txt")];
        want.sort();
        pane.read_with(vcx, |p, _| {
            let mut got = p.selected_paths();
            got.sort();
            assert_eq!(got, want, "Ctrl+click must select both rows");
        });

        let none = Modifiers::default();
        let start = point(col_x, row_y(row_b));
        vcx.simulate_mouse_down(start, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(start.x + px(18.), start.y), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "dragging a selected row starts a drag");
        let mut dragged = last_drag_paths_for_test();
        dragged.sort();
        assert_eq!(dragged, want, "a multi-selection drag must carry every selected path");
        vcx.simulate_mouse_up(point(start.x + px(18.), start.y), MouseButton::Left, none);
        vcx.update(|window, cx| cx.stop_active_drag(window));
        vcx.run_until_parked();
    }
}

#[cfg(test)]
mod wave3_ux_tests {
    use super::super::*;
    use core::prelude::v1::test;

    #[test]
    fn free_folder_and_file_names_number_on_conflict() {
        assert_eq!(free_folder_name("Новая папка", &[]), "Новая папка");
        let existing = vec!["Новая папка".to_string(), "Новая папка (2)".to_string()];
        assert_eq!(free_folder_name("Новая папка", &existing), "Новая папка (3)");
        assert_eq!(free_file_name("Новый файл.txt", &[]), "Новый файл.txt");
        assert_eq!(
            free_file_name("Новый файл.txt", &["Новый файл.txt".to_string()]),
            "Новый файл (2).txt"
        );
        assert_eq!(
            free_file_name("Новый файл.txt", &["Новый файл.txt".to_string(), "Новый файл (2).txt".to_string()]),
            "Новый файл (3).txt"
        );
    }

    #[test]
    fn compressed_size_ratio_formats_in_size_column() {
        assert_eq!(fs::compression_pct(1000, 420), Some(42));
        assert_eq!(fs::compression_pct(0, 420), None);
        assert_eq!(fs::format_compressed_size(1000, 420), "1000 Б (42%)");
        let mut e = Entry::new("a.bin".into(), false, false, 1000, None);
        e.set_compressed_size(Some(420));
        assert_eq!(e.compressed_size(), Some(420));
        assert_eq!(e.size, 1000);
    }

    #[gpui_kit::test]
    fn archive_size_label_shows_compressed_ratio(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let win = cx.add_window(|w, c| FilePane::new(dir.path().to_path_buf(), w, c));
        cx.run_until_parked();
        win.update(cx, |pane, _, _| {
            let mut e = Entry::new("a.bin".into(), false, false, 1000, None);
            assert_eq!(pane.size_label(&e), "1000 Б");
            e.set_compressed_size(Some(420));
            assert_eq!(pane.size_label(&e), "1000 Б (42%)");
            let mut zero = Entry::new("empty.bin".into(), false, false, 0, None);
            zero.set_compressed_size(Some(42));
            assert_eq!(pane.size_label(&zero), "0 Б");
            let folder = Entry::new("sub".into(), true, false, 1000, None);
            assert_eq!(pane.size_label(&folder), "");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn inline_rename_blur_does_not_steal_focus_and_same_dir_reload_keeps_typing(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let slot: Rc<std::cell::RefCell<Option<Entity<FilePane>>>> = Default::default();
        let other_slot: Rc<std::cell::RefCell<Option<FocusHandle>>> = Default::default();
        let (pane_slot, fh_slot, opened) = (slot.clone(), other_slot.clone(), root.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| FilePane::new(opened, window, cx));
            *pane_slot.borrow_mut() = Some(pane.clone());
            *fh_slot.borrow_mut() = Some(cx.focus_handle());
            gpui_kit::component::Root::new(pane, window, cx)
        });
        let pane = slot.borrow().clone().unwrap();
        let other = other_slot.borrow().clone().unwrap();
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // Create a folder -> inline rename starts and focuses the inline input.
        pane.update_in(vcx, |p, window, cx| p.on_new_folder(&NewFolder, window, cx));
        vcx.run_until_parked();
        let (input, created_name) = pane.read_with(vcx, |p, _| {
            let r = p.inline_rename.as_ref().expect("inline rename started");
            (r.input.clone(), r.original.clone())
        });
        input.update_in(vcx, |s, window, cx| s.set_value("StillTyping", window, cx));

        // Same-folder reload (watcher/network poll/background op) must keep the
        // inline rename open and preserve what the user typed so far.
        pane.update(vcx, |p, cx| p.reload(cx));
        vcx.run_until_parked();
        pane.read_with(vcx, |p, cx| {
            let r = p.inline_rename.as_ref().expect("same-dir reload keeps inline rename");
            assert_eq!(r.input.read(cx).value().as_str(), "StillTyping");
        });

        // Focusing another control triggers Blur -> commits rename WITHOUT
        // stealing focus back to the pane.
        vcx.update(|window, cx| window.focus(&other, cx));
        vcx.run_until_parked();
        let (other_focused, pane_focused) = vcx.update(|window, cx| {
            let pane_fh = pane.read(cx).focus_handle();
            (other.is_focused(window), pane_fh.is_focused(window))
        });
        assert!(other_focused, "Blur commit must keep focus on the newly focused control");
        assert!(!pane_focused, "Blur commit must not steal focus back to the file pane");
        assert!(root.join("StillTyping").is_dir(), "Blur commit renamed the folder");
        assert!(!root.join(&created_name).exists());
    }
}

