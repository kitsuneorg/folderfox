//! Tests for `FilePane`: new folder, inline rename, history jumps and pure helpers.

mod grid_edit_tests {
    use super::super::*;
    use core::prelude::v1::test;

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
            folder_sort: crate::settings::FolderSortMode::AlwaysFirst,
            freeze: false,
            sorted: None,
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
                folder_sort: crate::settings::FolderSortMode::AlwaysFirst,
                freeze: false,
                sorted: None,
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
            (PathBuf::from("/dir_a/x.txt"), None, false),
            (PathBuf::from("/dir_b/y.txt"), None, false),
        ];
        // Giant width clamps to 16 digits; identical names in separate folders do not collide.
        let (plan, err) = super::build_rename_plan(&items, "item_{n:9999999999}", "", "", false, 0);
        assert!(err.is_none());
        assert_eq!(plan[0].1, "item_0000000000000001");
        assert_eq!(plan[1].1, "item_0000000000000002");

        let cross = vec![
            (PathBuf::from("/dir_a/x.txt"), None, false),
            (PathBuf::from("/dir_b/x.txt"), None, false),
        ];
        let (plan, err) = super::build_rename_plan(&cross, "same.txt", "", "", false, 0);
        assert!(err.is_none(), "different directories must not collide: {err:?}");
        assert_eq!(plan[0].1, "same.txt");

        let same_dir = vec![
            (PathBuf::from("/dir_a/x.txt"), None, false),
            (PathBuf::from("/dir_a/y.txt"), None, false),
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

#[test]
fn a_filter_over_the_kept_order_equals_a_fresh_sort() {
    use super::*;
    let entries = Arc::new(
        (0..200)
            .map(|i| Entry::new(format!("item {}", (i * 37) % 101), i % 7 == 0, i % 11 == 0, (i % 5) as u64, None))
            .collect::<Vec<_>>(),
    );
    let input = |entries: &Arc<Vec<Entry>>, filter: &str, sort_col: usize, sorted| RebuildInput {
        entries: entries.clone(),
        filter: filter.into(),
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
        sort_desc: true,
        sort_secondary: None,
        folder_sort: crate::settings::FolderSortMode::AlwaysFirst,
        freeze: false,
        sorted,
    };
    for col in [COL_NAME, COL_SIZE] {
        let kept = compute_rows(input(&entries, "", col, None)).sorted;
        assert!(kept.is_some());
        let fresh = compute_rows(input(&entries, "1", col, None));
        let reused = compute_rows(input(&entries, "1", col, kept.clone()));
        assert_eq!(fresh.rows, reused.rows);
        assert_eq!(fresh.longest, reused.longest);
        // Changed entries: the old order is not used.
        let mut changed = entries.clone();
        Arc::make_mut(&mut changed).truncate(50);
        let after = compute_rows(input(&changed, "1", col, kept));
        assert_eq!(after.rows, compute_rows(input(&changed, "1", col, None)).rows);
    }
}
