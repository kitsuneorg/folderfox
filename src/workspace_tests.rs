//! Tests split out of `workspace.rs`.

use super::*;

#[cfg(test)]
mod env_expansion_tests {
    use super::{expand_env_vars, is_uri_input};
    use core::prelude::v1::test;

    #[test]
    fn tab_custom_title_trims_and_clears_blank() {
        assert_eq!(super::tab_custom_title("  Work  "), Some("Work".to_string()));
        assert_eq!(super::tab_custom_title("   \t"), None);
        assert_eq!(super::tab_custom_title(""), None);
    }

    #[test]
    fn expands_known_vars_and_keeps_unknown_and_malformed() {
        let name = format!("FOLDERFOX_ENV_TEST_{}", std::process::id());
        let empty = format!("FOLDERFOX_ENV_EMPTY_{}", std::process::id());
        unsafe {
            std::env::set_var(&name, "/tmp/expanded");
            std::env::set_var(&empty, "");
        }
        assert_eq!(expand_env_vars(&format!("%{name}%/file")), "/tmp/expanded/file");
        assert_eq!(expand_env_vars(&format!("%{name}%\\file")), "/tmp/expanded\\file");
        assert_eq!(
            expand_env_vars(&format!("%{name}%/%NOPE_FF%")),
            "/tmp/expanded/%NOPE_FF%"
        );
        assert_eq!(expand_env_vars("%FOLDERFOX_SURELY_MISSING_XYZ%\\a"), "%FOLDERFOX_SURELY_MISSING_XYZ%\\a");
        // Malformed references never panic and stay as typed.
        assert_eq!(expand_env_vars("100% unclosed"), "100% unclosed");
        assert_eq!(expand_env_vars("trail %"), "trail %");
        assert_eq!(expand_env_vars("a %% b"), "a %% b");
        assert_eq!(expand_env_vars("%%"), "%%");
        assert_eq!(expand_env_vars("%%PATH%%"), "%%PATH%%");
        assert_eq!(expand_env_vars("%UNKNOWN"), "%UNKNOWN");
        assert_eq!(expand_env_vars(""), "");
        assert_eq!(expand_env_vars("plain/path"), "plain/path");
        // An empty value disappears; an empty name stays as typed.
        assert_eq!(expand_env_vars(&format!("a%{empty}%b")), "ab");
        // Case-insensitive lookup on Windows.
        #[cfg(windows)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            "/tmp/expanded/file"
        );
        #[cfg(unix)]
        assert_eq!(
            expand_env_vars(&format!("%{lower}%/file", lower = name.to_ascii_lowercase())),
            format!("%{}%/file", name.to_ascii_lowercase()),
            "Unix environment names are case-sensitive"
        );
        unsafe {
            std::env::remove_var(&name);
            std::env::remove_var(&empty);
        }
    }

    #[test]
    fn uris_are_recognized_so_percent_stays_typed() {
        for uri in [
            "cloud://nas/%TEMP%",
            "trash:///",
            "disk:///",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            "sftp://user:p%ss@host/%PATH%",
        ] {
            assert!(is_uri_input(uri), "{uri}");
        }
        for local in [r"C:\%USERPROFILE%\x", "/tmp/%HOME%", r"\\server\share\%TEMP%", "~/a/%X%"] {
            assert!(!is_uri_input(local), "{local}");
        }
    }
}

#[cfg(test)]
mod scale_window_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn drag_starts_at_visible_size() {
        let w = 800. / 1.25;
        let left = visible_split(0.15, w, SPLITTER_W);
        assert_eq!(left * w, PANE_MIN_W);
        let after = visible_split(left + 46. / 800., w, SPLITTER_W);
        assert!(((after - left) * 800. - 46.).abs() < 0.001);
        assert_eq!(w - visible_split(0.85, w, SPLITTER_W) * w - SPLITTER_W, PANE_MIN_W);
        assert_eq!(visible_split(0.5, 485., SPLITTER_W) * 485., 240.);
        assert_eq!(visible_split(0.5, 900., SPLITTER_W), 0.5);
        let h = visible_bottom_height(280., 332., false, SPLITTER_W);
        assert_eq!(h, 189.);
        assert_eq!(visible_bottom_height(h - 45. / 1.25, 332., false, SPLITTER_W), 153.);
        assert_eq!(visible_bottom_height(280., 332., true, SPLITTER_W), 159.);
    }

    fn b(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn default_size_is_seventy_percent() {
        let s = window_size_for(size(px(2560.), px(1440.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (1792., 1008.));
        let s = window_size_for(size(px(1280.), px(720.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (900., 600.));
        let s = window_size_for(size(px(800.), px(500.)));
        assert_eq!((f32::from(s.width), f32::from(s.height)), (800., 500.));
    }

    #[test]
    fn saved_bounds_are_clamped() {
        let d = [b(0., 0., 1920., 1080.)];
        assert_eq!(fit_rect(b(100., 100., 800., 600.), &d), b(100., 100., 800., 600.));
        assert_eq!(fit_rect(b(0., 0., 3000., 2000.), &d), b(0., 0., 1920., 1080.));
        // Off-screen: centred on the display.
        assert_eq!(fit_rect(b(5000., 3000., 800., 600.), &d), b(560., 240., 800., 600.));
        // Partly off the right edge: pulled back.
        assert_eq!(fit_rect(b(1500., 100., 800., 600.), &d), b(1120., 100., 800., 600.));
    }

    #[test]
    fn compare_pane_entries_counts_unique_pairs_and_file_dir_collision() {
        use crate::pane::Mark;
        use std::time::{Duration, UNIX_EPOCH};
        let t0 = Some(UNIX_EPOCH + Duration::from_secs(1_000));
        let t1 = Some(UNIX_EPOCH + Duration::from_secs(1_010));
        let mk = |name: &str, is_dir: bool, size: u64, modified| CompareEntry {
            entry_key: name.to_string(),
            name: name.to_string(),
            is_dir,
            size,
            modified,
        };

        // Identical size+mtime and shared subfolder -> 0 top-level differences.
        let same = compare_pane_entries(
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t0)],
            &[mk("same.txt", false, 42, t0), mk("sub", true, 0, t1)],
        );
        assert_eq!((same.only_left, same.only_right, same.differing_pairs), (0, 0, 0));
        assert!(same.left_marks.is_empty() && same.right_marks.is_empty());

        // 1 left-only, 1 right-only, 1 newer/older pair (counted ONCE, not twice!),
        // and 1 file-vs-dir collision (marked Differs on both sides, counted ONCE).
        let diff = compare_pane_entries(
            &[
                mk("only_l.txt", false, 1, t0),
                mk("shared.txt", false, 10, t1),
                mk("clash", false, 10, t0),
            ],
            &[
                mk("only_r.txt", false, 2, t0),
                mk("shared.txt", false, 10, t0),
                mk("clash", true, 0, t0),
            ],
        );
        assert_eq!(diff.only_left, 1);
        assert_eq!(diff.only_right, 1);
        assert_eq!(diff.differing_pairs, 2, "each conflicting pair must be counted once");
        assert_eq!(diff.left_marks.get("shared.txt"), Some(&Mark::Newer));
        assert_eq!(diff.right_marks.get("shared.txt"), Some(&Mark::Older));
        assert_eq!(diff.left_marks.get("clash"), Some(&Mark::Differs));
        assert_eq!(diff.right_marks.get("clash"), Some(&Mark::Differs));
    }

    #[test]
    fn region_cycle_and_compact_crumbs_behave_predictably() {
        assert_eq!(cycle_region_index(None, 4, true), Some(0));
        assert_eq!(cycle_region_index(None, 4, false), Some(3));
        assert_eq!(cycle_region_index(Some(3), 4, true), Some(0));
        assert_eq!(cycle_region_index(Some(0), 4, false), Some(3));
        assert_eq!(cycle_region_index(None, 0, true), None);

        let crumbs: Vec<(String, PathBuf)> = ["/", "home", "dev", "work", "folderfox", "src"]
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s.to_string(), PathBuf::from(format!("/p{i}"))))
            .collect();
        let compact = compact_crumbs(&crumbs, 4);
        assert_eq!(compact.len(), 4);
        assert_eq!(compact[0].0, "/");
        assert_eq!(compact[1].0, "…");
        assert_eq!(compact[1].1, PathBuf::from("/p3"));
        assert_eq!(compact[2].0, "folderfox");
        assert_eq!(compact[3].0, "src");
    }

    #[test]
    fn restore_keeps_virtual_and_network_paths() {
        for p in [
            "cloud://nas/Documents",
            "smb://nas/media",
            "trash:///",
            "disk:///home/me",
            "downloads:///",
            "recent:///",
            "folderfox:home",
            r"\\server\share\folder",
            "/mnt/network/dir",
            "/definitely/missing/local/folder",
        ] {
            let path = PathBuf::from(p);
            assert_eq!(super::restore_session_path(path.clone()), path);
        }
    }

    #[test]
    fn virtual_targets_resolve_without_filesystem_checks() {
        for p in ["cloud://nas/Documents", "trash:///", "disk:///home/me", "downloads:///", "folderfox:home"] {
            let spec = super::resolve_virtual_target(Path::new(p)).expect(p);
            assert_eq!(spec.left, PathBuf::from(p));
        }
        assert!(super::resolve_virtual_target(Path::new("/definitely/missing/local/folder")).is_none());
        let (ready, local) = super::split_targets(vec![
            PathBuf::from("cloud://nas/Documents"),
            PathBuf::from("/tmp/some-local-folder"),
        ]);
        assert_eq!(ready.len(), 1);
        assert_eq!(local, vec![PathBuf::from("/tmp/some-local-folder")]);
    }
}

#[cfg(test)]
mod hop_tests {
    use super::*;
    use core::prelude::v1::test;
    use std::collections::HashSet;

    #[test]
    fn hop_codes_use_home_row_first_singles_while_short() {
        assert!(generate_hop_codes(0).is_empty());
        assert_eq!(
            generate_hop_codes(9),
            vec!["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        );
        let all = generate_hop_codes(26);
        assert_eq!(all.len(), 26);
        assert!(all.iter().all(|code| code.len() == 1));
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), 26);
    }

    #[test]
    fn hop_codes_are_prefix_free() {
        let codes = generate_hop_codes(36);
        assert_eq!(codes.len(), 36);
        assert!(codes.iter().all(|code| code.len() == 2));
        assert_eq!(codes[0], "aa");
        assert_eq!(codes[1], "as");
        assert_eq!(codes[2], "ad");
        // After all 26 second letters the first letter moves to the next home-row key.
        assert_eq!(codes[26], "sa");

        for count in [1, 5, 9, 10, 26, 27, 36, 60, 200, 676] {
            let codes = generate_hop_codes(count);
            assert_eq!(codes.len(), count);
            assert_eq!(codes.iter().collect::<HashSet<_>>().len(), count, "{count}");
            for i in 0..codes.len() {
                for j in 0..codes.len() {
                    if i != j {
                        assert!(
                            !codes[j].starts_with(&codes[i]),
                            "{count}: {:?} is a prefix of {:?}",
                            codes[i],
                            codes[j]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hop_prefix_matching_narrows_and_executes_exact_hint() {
        let codes = generate_hop_codes(36);
        assert_eq!(hop_matches(&codes, "").len(), 36);
        assert_eq!(hop_matches(&codes, "a").len(), 26);
        assert_eq!(hop_matches(&codes, "s").len(), 10);
        assert_eq!(hop_matches(&codes, "aa"), vec![0]);
        assert!(hop_matches(&codes, "zz").is_empty());

        assert_eq!(hop_step(&codes, "", 'a'), HopStep::Narrow("a".into()));
        assert_eq!(hop_step(&codes, "a", 's'), HopStep::Execute(1));
        // After "s" only 10 hints exist in this 36-target set; "sz" is not one.
        assert_eq!(hop_step(&codes, "s", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", 'z'), HopStep::Ignore);
        assert_eq!(hop_step(&codes, "", '1'), HopStep::Ignore);

        // Single-letter codes execute at once when the target list is short.
        let single = generate_hop_codes(9);
        assert_eq!(hop_step(&single, "", 'f'), HopStep::Execute(3));
        assert_eq!(hop_step(&single, "", 'x'), HopStep::Ignore);
    }
}

#[cfg(test)]
mod tab_strip_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_strip_shrinks_tabs_and_preserves_window_controls() {
        let wide = tab_strip_layout(px(1200.), 2, false);
        assert!(!wide.overflow);
        assert_eq!(wide.tab, crate::ui::s(220.));
        for pills in [false, true] {
            for (width, count) in [(640., 6), (420., 20), (1120., 15)] {
                let layout = tab_strip_layout(px(width), count, pills);
                assert!(layout.overflow);
                assert!(layout.row + crate::ui::s(60.) <= px(width - 148.));
                assert!(layout.tab >= crate::ui::s(132.));
                assert!(layout.tab <= crate::ui::s(220.));
            }
        }
    }

    #[test]
    fn clipboard_paths_are_parsed_and_detected_as_full_paths() {
        // Unix absolute paths, surrounding whitespace and quotes.
        assert_eq!(parse_clipboard_path("  /tmp/a b  "), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("\"/home/user/My Docs\""), Some(PathBuf::from("/home/user/My Docs")));
        assert_eq!(parse_clipboard_path("\r\n'/tmp/x'\n"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(parse_clipboard_path("/"), Some(PathBuf::from("/")));

        // file:// URIs, including percent escapes and localhost.
        assert_eq!(parse_clipboard_path("file:///tmp/a%20b"), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(parse_clipboard_path("FILE:///tmp/%D1%84"), Some(PathBuf::from("/tmp/ф")));
        assert_eq!(parse_clipboard_path("file://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(
            parse_clipboard_path("file:///C:/Users/Me/My%20File.txt"),
            Some(PathBuf::from("C:/Users/Me/My File.txt"))
        );
        assert_eq!(
            parse_clipboard_path("file://server/share/My%20Dir"),
            Some(PathBuf::from(r"\\server\share\My Dir"))
        );

        // Windows drive and UNC paths.
        assert_eq!(parse_clipboard_path(r"C:\Users\Test"), Some(PathBuf::from(r"C:\Users\Test")));
        assert_eq!(parse_clipboard_path(r"d:/work/dir"), Some(PathBuf::from(r"d:/work/dir")));
        assert_eq!(
            parse_clipboard_path(r"\\server\share\dir"),
            Some(PathBuf::from(r"\\server\share\dir"))
        );

        // Cloud and network URIs.
        for uri in [
            "cloud://nas/Docs",
            "sftp://user@host/srv",
            "webdav://host/x",
            "s3://bucket/key",
            "immich://x/y",
            "cloudreve://host/dir",
        ] {
            assert_eq!(parse_clipboard_path(uri), Some(PathBuf::from(uri)), "{uri}");
            assert!(is_full_path_paste(uri), "{uri}");
        }

        // Ordinary text and relative fragments are not full paths.
        for plain in ["", "   ", "hello world", "src/main.rs", "https://example.com/x", "C:relative", "foo: bar"] {
            assert_eq!(parse_clipboard_path(plain), None, "{plain:?}");
            assert!(!is_full_path_paste(plain), "{plain:?}");
        }
        assert_eq!(parse_clipboard_path("/tmp/a\n/tmp/b"), None);

        assert!(is_full_path_paste("/tmp"));
        assert!(is_full_path_paste(r"C:\Windows"));
        assert!(is_full_path_paste(r"\\server\share"));
        assert!(is_full_path_paste("file:///tmp/x"));
        assert!(is_full_path_paste("  \"/tmp/x\"  "));
    }
}

#[cfg(test)]
mod split_active_tests {
    use super::*;
    use core::prelude::v1::test;
    use folderfox_core::split_tree::SplitAxis;

    #[gpui_kit::test]
    fn clicking_a_row_in_a_nested_split_makes_its_pane_active(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name);
        for name in ["a", "b", "c"] {
            std::fs::create_dir(dir(name)).unwrap();
            std::fs::write(dir(name).join(format!("{name}.txt")), name).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first) = (slot.clone(), dir("a"));
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(first)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1600.), px(900.)));
        // Focus events are only sent in an active window.
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        for (name, axis) in [("b", SplitAxis::Horizontal), ("c", SplitAxis::Vertical)] {
            vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.split_active_pane(axis, dir(name), false, window, cx)));
            vcx.run_until_parked();
        }
        let panes: Vec<Entity<FilePane>> = ws.read_with(vcx, |ws, _| {
            ws.tabs[ws.active].layout.all_panes().into_iter().cloned().collect()
        });
        let [a, b, c] = panes.as_slice() else { panic!("three panes") };
        for p in &panes {
            p.update(vcx, |p, cx| p.show_table(cx));
        }
        vcx.run_until_parked();

        // (the active pane, the one F5 and F6 work with, the address bar)
        let state = |vcx: &mut gpui_kit::VisualTestContext| {
            ws.read_with(vcx, |ws, cx| {
                let tab = &ws.tabs[ws.active];
                (tab.active().clone(), tab.inactive().cloned().unwrap(), PathBuf::from(ws.address.read(cx).value().to_string()))
            })
        };
        assert_eq!(state(vcx), (c.clone(), b.clone(), dir("c")), "the pane just opened, then the one it was split from");

        let click = |pane: &Entity<FilePane>, button: MouseButton, vcx: &mut gpui_kit::VisualTestContext| {
            let at = pane.read_with(vcx, |p, _| p.row_point(0));
            vcx.simulate_mouse_down(at, button, Modifiers::default());
        };
        click(a, MouseButton::Left, vcx);
        assert_eq!(state(vcx), (a.clone(), c.clone(), dir("a")), "active from the press on");
        vcx.simulate_mouse_up(a.read_with(vcx, |p, _| p.row_point(0)), MouseButton::Left, Modifiers::default());
        vcx.run_until_parked();
        assert_eq!(state(vcx), (a.clone(), c.clone(), dir("a")));
        a.read_with(vcx, |p, _| assert_eq!(p.selected_paths(), [dir("a").join("a.txt")]));

        // F5 copies from the pane clicked into the one active before it.
        vcx.simulate_keystrokes("f5");
        for _ in 0..500 {
            vcx.run_until_parked();
            if dir("c").join("a.txt").is_file() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(dir("c").join("a.txt").is_file(), "copied into the pane active before");
        assert!(!dir("b").join("a.txt").exists() && !dir("a").join("c.txt").exists());

        // The right button and the focus alone (Tab, a dialog closing) count too.
        click(b, MouseButton::Right, vcx);
        assert_eq!(state(vcx), (b.clone(), a.clone(), dir("b")));
        vcx.update(|window, cx| c.update(cx, |p, cx| p.focus(window, cx)));
        vcx.run_until_parked();
        assert_eq!(state(vcx), (c.clone(), b.clone(), dir("c")));

        // Closing the active pane goes back to the one active before it.
        let id = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.close_split_pane(id, window, cx)));
        vcx.run_until_parked();
        assert_eq!(state(vcx), (b.clone(), a.clone(), dir("b")));
    }
    /// A window whose only tab shows `a | (b / c)`, `c` active.
    fn three_panes<'a>(
        root: &Path,
        cx: &'a mut gpui_kit::TestAppContext,
    ) -> (Entity<Workspace>, &'a mut gpui_kit::VisualTestContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        for name in ["a", "b", "c", "d"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first) = (slot.clone(), root.join("a"));
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(first)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1600.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        for (name, axis) in [("b", SplitAxis::Horizontal), ("c", SplitAxis::Vertical)] {
            let dir = root.join(name);
            vcx.update(|window, cx| ws.update(cx, |ws, cx| assert!(ws.split_active_pane(axis, dir, false, window, cx))));
            vcx.run_until_parked();
        }
        (ws, vcx)
    }

    /// The folders shown in the open tab in tree order, and the active one.
    fn shown(ws: &Entity<Workspace>, vcx: &mut gpui_kit::VisualTestContext) -> (String, String) {
        ws.read_with(vcx, |ws, cx| {
            let name = |p: &Entity<FilePane>| fs::display_name(&p.read(cx).path);
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.all_panes().iter().all(|p| ws.pane_subs.contains_key(&p.entity_id())));
            assert_eq!(ws.pane_subs.len(), ws.all_panes().len(), "subscriptions of closed panes are dropped");
            (tab.layout.all_panes().into_iter().map(name).collect(), name(tab.active()))
        })
    }

    fn act(
        ws: &Entity<Workspace>,
        vcx: &mut gpui_kit::VisualTestContext,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
    ) -> (String, String) {
        vcx.update(|window, cx| ws.update(cx, |ws, cx| f(ws, window, cx)));
        vcx.run_until_parked();
        shown(ws, vcx)
    }

    fn is(panes: &str, active: &str) -> (String, String) {
        (panes.into(), active.into())
    }

    #[gpui_kit::test]
    fn commands_work_with_three_panes(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        assert_eq!(shown(&ws, vcx), is("abc", "c"));

        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_switch_side(&SwitchSide, w, cx)), is("abc", "a"));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_switch_side(&SwitchSide, w, cx)), is("abc", "b"));
        // The other one is `a`, active before.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_swap_panes(&SwapPanes, w, cx)), is("bac", "a"));

        // A copy of the tab has the same three panes and is on its own.
        let copy = act(&ws, vcx, |ws, w, cx| ws.duplicate_tab(ws.active, w, cx));
        assert_eq!(copy, is("bac", "a"));
        ws.read_with(vcx, |ws, _| assert_eq!((ws.tabs.len(), ws.active, ws.all_panes().len()), (2, 1, 6)));
        // Closed and opened again.
        act(&ws, vcx, |ws, w, cx| ws.close_tab(1, w, cx));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_reopen_tab(&ReopenTab, w, cx)), is("bac", "a"));
        act(&ws, vcx, |ws, w, cx| ws.close_tab(1, w, cx));

        // The first pane is closed: nothing holds it any more.
        let first = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.first().downgrade());
        let id = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.ids()[0]);
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.close_split_pane(id, w, cx)), is("ac", "a"));
        assert!(first.upgrade().is_none(), "the closed pane is still held");

        // The other pane goes to the folder of the active one.
        let (panes, _) = act(&ws, vcx, |ws, w, cx| ws.on_sync_other_pane(&SyncOtherPane, w, cx));
        assert_eq!(panes, "aa");
        // Off and on again.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_toggle_dual(&ToggleDual, w, cx)), is("a", "a"));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_toggle_dual(&ToggleDual, w, cx)), is("aa", "a"));
        // The command closes a pane of a pair too, but never the last one.
        for _ in 0..2 {
            let end = act(&ws, vcx, |ws, w, cx| ws.close_split_pane(ws.tabs[ws.active].layout.active_id(), w, cx));
            assert_eq!(end, is("a", "a"));
        }
    }

    #[gpui_kit::test]
    fn focus_regions_and_tabs_on_each_side_with_three_panes(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        act(&ws, vcx, |ws, w, cx| {
            let id = ws.tabs[0].layout.ids()[0];
            ws.activate_split_pane(id, w, cx);
        });
        for next in ["b", "c"] {
            assert_eq!(act(&ws, vcx, |ws, w, cx| ws.cycle_focus_region(true, w, cx)), is("abc", next));
        }
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.cycle_focus_region(false, w, cx)), is("abc", "b"));

        // Tabs on each side: the first pane left, the rest right; the active one stays shown.
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.set_per_pane(true, w, cx)), is("ab", "b"));
        ws.read_with(vcx, |ws, _| assert_eq!(ws.side_tabs.each_ref().map(Vec::len), [1, 2]));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.on_swap_panes(&SwapPanes, w, cx)), is("ba", "a"));
        let id = ws.read_with(vcx, |ws, _| ws.tabs[0].layout.active_id());
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.close_split_pane(id, w, cx)), is("ba", "a"), "a side always has a pane");
        act(&ws, vcx, |ws, w, cx| ws.set_per_pane(false, w, cx));
        ws.read_with(vcx, |ws, _| assert_eq!((ws.tabs.len(), ws.all_panes().len()), (2, 3)));
    }

    #[gpui_kit::test]
    fn session_brings_the_split_tree_back(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = three_panes(root.path(), cx);
        let dir = root.path().join("d");
        act(&ws, vcx, |ws, w, cx| ws.navigate(dir, w, cx));
        let saved = ws.read_with(vcx, |ws, cx| ws.session(cx));
        let text = serde_json::to_string(&saved).unwrap();
        let saved: Session = serde_json::from_str(&text).unwrap();
        // What an older build opens: the active pane and the one it works with.
        let name = |p: &Path| fs::display_name(p);
        let tab = &saved.tabs[0];
        assert_eq!((name(&tab.left), tab.right.as_deref().map(name), tab.right_active), ("b".into(), Some("d".into()), true));

        let again = saved.clone();
        let restored = act(&ws, vcx, |ws, w, cx| {
            ws.tabs.clear();
            ws.restore_saved(again, w, cx);
            ws.forget_closed_panes();
        });
        assert_eq!(restored, is("abd", "d"));
        ws.read_with(vcx, |ws, cx| {
            let now = ws.session(cx).tabs[0].layout.clone().unwrap();
            let old = saved.tabs[0].layout.clone().unwrap();
            assert_eq!(now, old, "folders, shares and Back / Forward");
            assert_eq!(ws.tabs[0].layout.columns(), 2);
        });

        // A named workspace is the same thing under a name.
        let named = ws.read_with(vcx, |ws, cx| ws.capture_named_workspace("w", cx));
        assert_eq!(act(&ws, vcx, |ws, w, cx| ws.apply_named_workspace(&named, w, cx)), is("abd", "d"));

        // A file of v0.6.4: two panes, the share for all tabs.
        let path = |n: &str| serde_json::to_string(&root.path().join(n)).unwrap();
        let old = format!(r#"{{"active":0,"split":0.3,"tabs":[{{"left":{},"right":{},"right_active":true}}]}}"#, path("a"), path("b"));
        let old: Session = serde_json::from_str(&old).unwrap();
        let restored = act(&ws, vcx, |ws, w, cx| {
            ws.tabs.clear();
            ws.restore_saved(old, w, cx);
            ws.forget_closed_panes();
        });
        assert_eq!(restored, is("ab", "b"));
        ws.read_with(vcx, |ws, _| assert_eq!(ws.tabs[0].layout.dual_ratio(), Some(0.3)));
    }

    #[gpui_kit::test]
    fn tab_completes_address_bar_and_switches_panes_without_blurring(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let dir = |name: &str| root.path().join(name);
        for name in ["alpha", "beta"] {
            std::fs::create_dir(dir(name)).unwrap();
        }
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, start) = (slot.clone(), root.path().to_path_buf());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(start)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // 1. Address bar: Tab must complete the suggestion and keep focus inside the input.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.address_editing = true;
                let prefix = root.path().join("alp").to_string_lossy().into_owned();
                ws.address.update(cx, |input, cx| input.set_value(prefix, window, cx));
                ws.suggest = vec![dir("alpha")];
                ws.suggest_ix = None;
                ws.address.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert!(ws.address_editing, "Tab must not blur/collapse the address bar");
            let val = ws.address.read(cx).value().to_string();
            assert!(val.contains("alpha"), "Tab must complete suggestion, got: {val}");
        });

        // 2. Single-pane Workspace: Tab from outside FilePane must refocus active FilePane.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.address_editing = false;
                ws.hop_focus.focus(window, cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let pane = ws.read(cx).pane().clone();
            assert!(
                pane.read(cx).focus_handle().is_focused(window),
                "Tab in single-pane Workspace must focus active FilePane instead of walking buttons"
            );
        });

        // 3. Split Workspace: Tab switches to the other pane, Shift+Tab switches back.
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.split_active_pane(SplitAxis::Horizontal, dir("beta"), false, window, cx)));
        vcx.run_until_parked();
        let before = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        vcx.simulate_keystrokes("tab");
        vcx.run_until_parked();
        let after = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        assert_ne!(before, after, "Tab in split Workspace must switch active pane");
        vcx.simulate_keystrokes("shift-tab");
        vcx.run_until_parked();
        let back = ws.read_with(vcx, |ws, _| ws.tabs[ws.active].layout.active_id());
        assert_eq!(back, before, "Shift+Tab in split Workspace must switch back");
    }

    fn open_ws(
        cx: &mut gpui_kit::TestAppContext,
        tabs: Vec<TabSpec>,
    ) -> (Entity<Workspace>, &mut gpui_kit::VisualTestContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let ws_slot = slot.clone();
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(tabs), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        (ws, vcx)
    }

    #[gpui_kit::test]
    fn every_enabled_command_is_reachable_across_all_locations(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "hello").unwrap();
        let locations = [
            ("Local", root.path().to_path_buf()),
            ("Home", PathBuf::from(fs::HOME)),
            ("Git", crate::git_ui::page(root.path())),
            ("Disk", crate::disk_usage::page_of_root(root.path())),
            ("Downloads", PathBuf::from(crate::downloads_ui::URI)),
            ("Trash", PathBuf::from(crate::trash::URI)),
            ("Recent", PathBuf::from(crate::recent_files::URI)),
        ];
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let defs = crate::keymap::actions();

        for (name, path) in locations {
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.navigate(path.clone(), window, cx);
                    ws.focus_active(window, cx);
                });
            });
            vcx.run_until_parked();

            let ctx = ws.read_with(vcx, |ws, cx| ws.command_ctx(cx));
            for def in &defs {
                if crate::commands::availability(def.id, &ctx).is_enabled() {
                    let reachable = vcx.update(|window, cx| window.is_action_available(&*(def.make)(), cx));
                    assert!(
                        reachable,
                        "enabled command `{}` is NOT reachable on location `{name}` ({path:?})",
                        def.id
                    );
                }
            }
        }
    }

    #[gpui_kit::test]
    fn root_focus_bounces_back_to_active_pane(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.root_focus.focus(window, cx);
            });
        });
        vcx.run_until_parked();

        let pane_focused = vcx.update(|window, cx| {
            ws.read(cx).pane().read(cx).focus_handle().is_focused(window)
        });
        assert!(pane_focused, "focus on Workspace root must immediately return to active FilePane");
    }

    #[gpui_kit::test]
    fn ctrl_f6_skips_hidden_preview_on_embedded_pages(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        // Open Preview, then navigate to Git/Disk/Downloads where Preview is hidden.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.on_toggle_preview(&TogglePreview, window, cx);
                assert!(ws.preview.is_some());
            });
        });
        vcx.run_until_parked();

        for page in [
            crate::git_ui::page(root.path()),
            crate::disk_usage::page_of_root(root.path()),
            PathBuf::from(crate::downloads_ui::URI),
        ] {
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| ws.navigate(page.clone(), window, cx));
            });
            vcx.run_until_parked();

            for _ in 0..6 {
                vcx.update(|window, cx| {
                    ws.update(cx, |ws, cx| ws.cycle_focus_region(true, window, cx));
                });
                vcx.run_until_parked();
                let preview_focused = vcx.update(|window, cx| {
                    ws.read(cx)
                        .preview
                        .as_ref()
                        .is_some_and(|p| p.read(cx).focus_handle().is_focused(window))
                });
                assert!(!preview_focused, "Ctrl+F6 must never focus hidden Preview on {page:?}");
            }
        }
    }

    #[gpui_kit::test]
    fn embedded_pages_block_new_folder_compare_and_recent_leak(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file.txt"), "data").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        // Visit every virtual page and check that none leaks into ws.recent or opens NewFolder dialog.
        for page in [
            crate::git_ui::page(root.path()),
            crate::disk_usage::page_of_root(root.path()),
            PathBuf::from(crate::downloads_ui::URI),
            PathBuf::from(crate::trash::URI),
            PathBuf::from(crate::recent_files::URI),
        ] {
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| {
                    ws.navigate(page.clone(), window, cx);
                });
            });
            vcx.run_until_parked();

            vcx.update(|window, cx| {
                let pane = ws.read(cx).pane().clone();
                pane.update(cx, |p, cx| p.on_new_folder(&pane::NewFolder, window, cx));
                assert!(
                    !window.has_active_dialog(cx),
                    "NewFolder must NOT open dialog on {page:?}"
                );
            });
        }

        ws.read_with(vcx, |ws, _| {
            for p in &ws.recent {
                assert!(
                    crate::location::Location::parse(p).caps().has(crate::location::LocationCaps::CAN_RECENT),
                    "virtual page leaked into ws.recent: {p:?}"
                );
            }
        });

        // Dual pane with Local + Git: ComparePanes must refuse without mutating selection.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.navigate(root.path().to_path_buf(), window, cx);
                ws.on_toggle_dual(&ToggleDual, window, cx);
                if let Some(right) = ws.tabs[ws.active].right.clone() {
                    right.update(cx, |p, cx| p.navigate(crate::git_ui::page(root.path()), window, cx));
                }
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.on_compare(&ComparePanes, window, cx);
                let left_sel = ws.tabs[ws.active].left.read(cx).selection_count();
                assert_eq!(left_sel, 0, "incompatible ComparePanes must not mutate left selection");
            });
        });
    }

    #[gpui_kit::test]
    fn named_workspace_preserves_archive_and_shell_tabs(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let zip_path = root.path().join("demo.zip");
        std::fs::write(&zip_path, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let archive_sub = zip_path.join("sub");
        let shell_path = PathBuf::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\Phone");

        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let saved = NamedWorkspace {
            name: "ArchiveAndPhone".into(),
            color: None,
            tabs: vec![
                session::SessionTab { left: archive_sub.clone(), ..Default::default() },
                session::SessionTab { left: shell_path.clone(), ..Default::default() },
            ],
            active: 0,
            split: Some(0.5),
            preview: false,
            per_pane: false,
            side_tabs: [Vec::new(), Vec::new()],
            side_active: [0, 0],
        };

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.apply_named_workspace(&saved, window, cx));
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 2);
            assert_eq!(ws.tabs[0].left.read(cx).path, archive_sub, "archive tab must survive named workspace restore");
            assert_eq!(ws.tabs[1].left.read(cx).path, shell_path, "Shell/MTP tab must survive named workspace restore");
        });
    }

    #[gpui_kit::test]
    fn reset_ui_layout_restores_hidden_chrome(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        vcx.update(|window, cx| {
            let mut g = crate::settings::General::get(cx);
            g.ui.show_sidebar = false;
            g.ui.show_status_bar = false;
            g.ui.command_bar = false;
            crate::settings::set_general(g, cx);
            ws.update(cx, |ws, cx| {
                ws.focus_mode = true;
                ws.rail_collapsed = true;
                ws.on_reset_ui_layout(&ResetUiLayout, window, cx);
            });
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            let ui = crate::settings::General::get(cx).ui;
            assert!(!ws.focus_mode);
            assert!(!ws.rail_collapsed);
            assert!(ui.show_sidebar && ui.show_status_bar && ui.command_bar);
        });
    }

    #[gpui_kit::test]
    fn back_forward_across_pages_preserves_page_views_and_focus(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let git_page = crate::git_ui::page(root.path());
        let disk_page = crate::disk_usage::page_of_root(root.path());

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.navigate(git_page.clone(), window, cx);
                ws.navigate(disk_page.clone(), window, cx);
            });
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            assert!(ws.pane().read(cx).disk_view().is_some());
            assert!(ws.pane().read(cx).git_view().is_none());
        });

        // Back to Git: git_view must be restored and disk_view dropped.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.go_back(window, cx)));
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            assert!(ws.pane().read(cx).git_view().is_some(), "Back to Git must recreate git_view");
            assert!(ws.pane().read(cx).disk_view().is_none());
        });

        // Back to Local, then Forward to Git.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.go_back(window, cx)));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.pane().read(cx).path, root.path());
            assert!(ws.pane().read(cx).git_view().is_none());
        });

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.pane().update(cx, |p, cx| p.go_forward(window, cx)));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert!(ws.pane().read(cx).git_view().is_some(), "Forward to Git must recreate git_view");
        });
    }

    #[gpui_kit::test]
    fn open_palette_and_empty_trash_execute_without_double_lease_panic(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        // Actually dispatch OpenPalette through Workspace::on_palette (regression test for double_lease_panic).
        vcx.update(|window, cx| {
            ws.read(cx).pane().read(cx).focus_handle().focus(window, cx);
            window.dispatch_action(Box::new(OpenPalette), cx);
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert!(
                gpui_kit::component::WindowExt::has_active_dialog(window, cx),
                "OpenPalette must open the palette dialog without panicking"
            );
            window.close_dialog(cx);
        });
        vcx.run_until_parked();

        // Actually invoke FilePane::trash_empty inside a FilePane::update (regression test for double_lease_panic).
        vcx.update(|window, cx| {
            let pane = ws.read(cx).pane().clone();
            pane.update(cx, |p, cx| p.trash_empty(window, cx));
        });
        vcx.run_until_parked();
    }

    #[gpui_kit::test]
    fn ctrl_f6_uses_same_sidebar_collapse_as_render_when_git_hides_preview(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let git_uri = crate::git_ui::page(root.path());

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.on_toggle_preview(&TogglePreview, window, cx);
                ws.navigate(git_uri.clone(), window, cx);
            });
        });
        vcx.run_until_parked();

        // At 750 logical px with Preview toggled on (but hidden on Git),
        // `chrome_layout` must agree that preview does NOT steal width and
        // collapse the sidebar (so sidebar visibility matches render and Ctrl+F6).
        ws.read_with(vcx, |ws, cx| {
            let ui = crate::settings::General::get(cx).ui;
            let chrome = ws.chrome_layout(750., &ui, cx);
            assert!(!chrome.preview_visible, "preview must be hidden on Git page");
            assert!(chrome.sidebar && !chrome.effective_rail, "hidden preview must not collapse sidebar at 750px");
        });
    }

    /// First visible row selection helper for the headless smoke matrix.
    fn select_first_row(ws: &Entity<Workspace>, vcx: &mut gpui_kit::VisualTestContext, expect: &std::path::Path) {
        let pane = ws.read_with(vcx, |ws, _| ws.pane().clone());
        pane.update(vcx, |p, cx| p.show_table(cx));
        vcx.run_until_parked();
        let at = pane.read_with(vcx, |p, _| p.row_point(0));
        vcx.simulate_click(at, Modifiers::default());
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.pane().read(cx).selected_paths(), vec![expect.to_path_buf()]);
        });
    }

    #[test]
    fn command_availability_matrix_covers_every_location_and_search_overlay() {
        use crate::commands::{CommandCtx, availability};
        use crate::location::{Location, LocationCaps, ViewCtx};

        let tmp = tempfile::tempdir().unwrap();
        let samples = Location::samples(tmp.path());
        assert!(samples.len() >= 11, "samples must cover all Location variants");

        for loc in samples {
            for searching in [false, true] {
                for selection in [0usize, 1] {
                    let mut ctx = CommandCtx::for_location(loc.clone());
                    ctx.caps = ViewCtx { loc: &loc, searching }.caps();
                    ctx.searching = searching;
                    ctx.selection_count = selection;
                    let on_disk = ctx.caps.has(LocationCaps::ON_DISK);
                    ctx.selected_local_file_count = if on_disk { selection } else { 0 };
                    ctx.in_trash = loc.is_trash() && !searching;
                    let caps = ctx.caps;
                    let label = format!("{loc:?} searching={searching} selection={selection}");
                    let av = |id: &str| availability(id, &ctx).is_enabled();

                    assert_eq!(av("NewFolder"), caps.has(LocationCaps::MKDIR), "{label}: NewFolder");
                    assert_eq!(av("PasteFiles"), caps.has(LocationCaps::PASTE), "{label}: PasteFiles");
                    assert_eq!(av("ShowProperties"), caps.has(LocationCaps::ON_DISK), "{label}: ShowProperties");

                    let row_selection = caps.has(LocationCaps::ROWS) && selection > 0;
                    assert_eq!(av("Open"), row_selection, "{label}: Open");
                    assert_eq!(av("QuickLook"), ctx.ui.feat_quicklook && row_selection, "{label}: QuickLook");
                    assert_eq!(av("CopyPath"), row_selection, "{label}: CopyPath");
                    assert_eq!(av("CopyNames"), row_selection, "{label}: CopyNames");
                    assert_eq!(av("OpenInNewTab"), row_selection, "{label}: OpenInNewTab");
                    assert_eq!(av("OpenInNewWindow"), row_selection, "{label}: OpenInNewWindow");
                    assert_eq!(av("OpenInOtherPane"), caps.has(LocationCaps::ROWS), "{label}: OpenInOtherPane");
                    assert_eq!(av("SelectNext"), caps.has(LocationCaps::ROWS), "{label}: SelectNext");
                    assert_eq!(av("ToggleHidden"), caps.has(LocationCaps::ROWS), "{label}: ToggleHidden");

                    let local_dir = caps.has(LocationCaps::ON_DISK) && !searching;
                    let local_action = local_dir && row_selection;
                    for id in [
                        "ExtractHere",
                        "ExtractToFolder",
                        "DuplicateFiles",
                        "MoveToNewFolder",
                        "RotateImageCw",
                        "RotateImageCcw",
                        "QuickConvert",
                        "OpenTagPicker",
                    ] {
                        assert_eq!(av(id), local_action, "{label}: {id}");
                    }
                    assert_eq!(av("BatchRenameOpen"), !ctx.in_trash && local_action, "{label}: BatchRenameOpen");
                    assert_eq!(
                        av("FindDuplicates"),
                        ctx.ui.feat_dupes && caps.has(LocationCaps::WALK) && !searching,
                        "{label}: FindDuplicates"
                    );
                    assert_eq!(
                        av("OpenTerminal"),
                        ctx.ui.feat_terminal
                            && !matches!(&loc, Location::Shell(_) | Location::Gvfs { .. } | Location::Cloud { .. }),
                        "{label}: OpenTerminal"
                    );

                    // Trash keeps rows for restore/permanent delete but blocks clipboard and rename.
                    if ctx.in_trash {
                        assert!(!av("CopyFiles") && !av("CutFiles"), "{label}: trash blocks clipboard");
                        assert!(!av("Rename"), "{label}: trash blocks rename");
                        assert!(!av("CreateArchive"), "{label}: trash blocks archive creation");
                    } else {
                        assert_eq!(av("CopyFiles"), row_selection, "{label}: CopyFiles");
                        assert_eq!(av("CutFiles"), row_selection, "{label}: CutFiles");
                        assert_eq!(av("Rename"), row_selection, "{label}: Rename");
                        assert_eq!(av("CreateArchive"), row_selection, "{label}: CreateArchive");
                    }
                    let delete = matches!(&loc, Location::DiskUsage(_)) || row_selection;
                    assert_eq!(av("DeleteToTrash"), delete, "{label}: DeleteToTrash");
                    assert_eq!(av("DeletePermanently"), delete, "{label}: DeletePermanently");

                    assert_eq!(av("OpenDiskUsage"), ctx.ui.feat_disk_usage, "{label}: OpenDiskUsage");
                    assert_eq!(av("OpenLocalSend"), ctx.ui.feat_localsend, "{label}: OpenLocalSend");
                    assert_eq!(av("AddToShelf"), ctx.ui.feat_shelf && row_selection, "{label}: AddToShelf");
                    assert_eq!(av("PinFolder"), !loc.is_home(), "{label}: PinFolder");
                    assert!(!av("CompareFiles"), "{label}: CompareFiles needs two files");
                    assert!(!av("MoveToOther"), "{label}: single pane MoveToOther");
                    assert!(!av("ComparePanes"), "{label}: single pane ComparePanes");
                    assert!(!av("SwapPanes"), "{label}: single pane SwapPanes");
                    assert!(!av("CloseSplitPane"), "{label}: single pane CloseSplitPane");
                    assert!(
                        av("SyncOtherPane") && av("Refresh") && av("CopyOrRefresh") && av("Undo") && av("Redo"),
                        "{label}: always-available commands must stay enabled"
                    );

                    if searching {
                        assert!(caps.has(LocationCaps::ROWS), "{label}: search overlay presents rows");
                        assert!(
                            !caps.has(LocationCaps::MKDIR) && !caps.has(LocationCaps::PASTE),
                            "{label}: search overlay strips folder mutations"
                        );
                    }
                }
            }
        }
    }

    #[gpui_kit::test]
    fn esc_closes_dialog_before_embedded_settings(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let folder = root.path().to_path_buf();

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.on_open_settings(&OpenSettings, window, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| assert!(ws.settings_view.is_some(), "embedded Settings must open"));

        // A modal over Settings: Esc must close only the modal, keeping Settings open.
        vcx.update(|window, cx| {
            crate::ui::CenteredDialog::open_centered(window, cx, |dialog, _, _| {
                dialog.title("Smoke dialog").child("over settings")
            });
        });
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        assert!(
            vcx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)),
            "modal must be open above Settings"
        );

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(
            !vcx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)),
            "Esc must close the active dialog first"
        );
        ws.read_with(vcx, |ws, cx| {
            assert!(ws.settings_view.is_some(), "dialog Esc must not close embedded Settings");
            assert_eq!(ws.pane().read(cx).path, folder, "dialog Esc must not navigate away");
        });

        // With no dialog left, the next Esc closes Settings itself.
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| assert!(ws.settings_view.is_none(), "Esc with no dialog closes Settings"));
    }

    #[gpui_kit::test]
    fn esc_layers_filter_before_selection(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("keep.txt");
        std::fs::write(&file, "keep").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        select_first_row(&ws, vcx, &file);

        vcx.simulate_keystrokes("ctrl-f");
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| assert!(ws.pane().read(cx).filter_open, "Ctrl+F opens the filter field"));

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            let p = ws.pane().read(cx);
            assert!(!p.filter_open, "first Esc collapses the filter input layer");
            assert_eq!(p.selection_count(), 1, "Esc on the filter layer must keep file selection");
        });

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.pane().read(cx).selection_count(), 0, "next Esc clears selection");
        });
    }

    #[gpui_kit::test]
    fn delete_and_backspace_in_inputs_never_delete_selected_files(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("keep.txt");
        std::fs::write(&file, "keep").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        select_first_row(&ws, vcx, &file);

        // Address bar input focused: Delete/Backspace edit text, never files.
        vcx.simulate_keystrokes("ctrl-l");
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| assert!(ws.address_editing, "Ctrl+L focuses the address bar input"));
        vcx.simulate_keystrokes("backspace delete");
        vcx.run_until_parked();
        assert!(file.is_file(), "Delete/Backspace in address bar must not delete selected files");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        ws.read_with(vcx, |ws, cx| assert_eq!(ws.pane().read(cx).selection_count(), 1));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();

        // Filter input focused: same protection.
        vcx.simulate_keystrokes("ctrl-f");
        vcx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        vcx.run_until_parked();
        vcx.simulate_keystrokes("delete backspace");
        vcx.run_until_parked();
        assert!(file.is_file(), "Delete/Backspace in filter input must not delete selected files");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        assert!(
            !vcx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)),
            "no delete confirmation dialog should open while typing in an input"
        );
    }

    #[gpui_kit::test]
    fn chrome_focus_bounces_to_active_pane_for_rename(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("rename-me.txt");
        std::fs::write(&file, "data").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        select_first_row(&ws, vcx, &file);

        // Focusing non-input chrome (root focus handle) must redirect to the active pane.
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.root_focus.focus(window, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let pane = ws.read(cx).pane();
            assert!(
                pane.read(cx).focus_handle().is_focused(window),
                "chrome focus must bounce back to the active pane"
            );
        });

        // F2 after chrome focus still reaches the active pane Rename action.
        vcx.simulate_keystrokes("f2");
        vcx.run_until_parked();
        assert!(
            vcx.update(|window, cx| gpui_kit::component::WindowExt::has_active_dialog(window, cx)),
            "F2 after chrome focus must open the Rename dialog on the active pane"
        );
        vcx.update(|window, cx| gpui_kit::component::WindowExt::close_dialog(window, cx));
        vcx.run_until_parked();
    }

    #[gpui_kit::test]
    fn refused_virtual_paste_keeps_cut_marks_and_source(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("cut.txt");
        std::fs::write(&source, "keep").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        select_first_row(&ws, vcx, &source);

        vcx.update(|_, cx| {
            crate::ops::set_clipboard_for_test(std::slice::from_ref(&source), true);
            cx.set_global(crate::pane::CutMarks(std::collections::HashSet::from([source.clone()])));
        });
        let targets = [
            PathBuf::from(fs::HOME),
            PathBuf::from(crate::recent_files::URI),
            PathBuf::from(crate::trash::URI),
        ];
        for target in targets {
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| ws.navigate(target.clone(), window, cx));
            });
            vcx.run_until_parked();
            vcx.update(|window, cx| {
                let pane = ws.read(cx).pane().clone();
                pane.update(cx, |p, cx| p.on_paste(&crate::pane::PasteFiles, window, cx));
            });
            vcx.run_until_parked();

            assert!(source.is_file(), "source file must remain after refused paste into {target:?}");
            assert_eq!(std::fs::read_to_string(&source).unwrap(), "keep");
            let marked = vcx.update(|_, cx| {
                cx.try_global::<crate::pane::CutMarks>().is_some_and(|marks| marks.0.contains(&source))
            });
            assert!(marked, "cut marks must remain after refused paste into {target:?}");
            assert_eq!(
                crate::ops::clipboard_get(),
                Some((vec![source.clone()], true)),
                "cut clipboard must remain intact after refused paste into {target:?}"
            );
        }
        vcx.update(|_, _| crate::ops::clear_clipboard_for_test());
    }

    #[gpui_kit::test]
    fn archive_entry_drop_on_trash_is_refused_and_archive_stays_intact(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let zip_path = root.path().join("drop.zip");
        let bytes = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        std::fs::write(&zip_path, bytes).unwrap();
        let entry = zip_path.join("secret.txt");
        let trash = PathBuf::from(crate::trash::URI);

        let probed = crate::location::Location::probe(&entry);
        assert!(matches!(probed, crate::location::Location::ArchiveEntry { .. }), "probe must classify archive entry");
        let trash_loc = crate::location::Location::parse(&trash);
        assert!(trash_loc.is_trash(), "trash URI must parse as Trash");
        assert_eq!(
            crate::location::transfer_plan(
                None,
                std::slice::from_ref(&entry),
                &trash,
                &trash_loc,
                crate::location::TransferMods::default(),
                false
            ),
            Err(crate::location::TransferRefusal::TrashRequiresLocal),
            "archive entry must never be recycled"
        );

        let (_ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);
        let before = std::fs::read(&zip_path).unwrap();
        vcx.update(|window, cx| {
            crate::pane::drop_files(vec![entry.clone()], trash.clone(), window, cx);
        });
        vcx.run_until_parked();
        assert_eq!(std::fs::read(&zip_path).unwrap(), before, "refused drop must not rewrite the archive");
        assert!(zip_path.is_file());
    }

    #[gpui_kit::test]
    fn f5_refresh_on_embedded_pages_keeps_page_views(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "data").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(root.path().to_path_buf())]);

        for (kind, page) in [
            ("git", crate::git_ui::page(root.path())),
            ("disk", crate::disk_usage::page_of_root(root.path())),
        ] {
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| ws.navigate(page.clone(), window, cx));
            });
            vcx.run_until_parked();
            ws.read_with(vcx, |ws, cx| {
                let p = ws.pane().read(cx);
                assert_eq!(p.path, page, "{kind}: navigated to page");
                if kind == "git" {
                    assert!(p.git_view().is_some(), "git: Git view exists");
                } else {
                    assert!(p.disk_view().is_some(), "disk: Disk view exists");
                }
            });

            let before_refresh = ws.read_with(vcx, |ws, cx| {
                let p = ws.pane().read(cx);
                if kind == "disk" {
                    p.disk_view().expect("disk view").read(cx).test_rescan_count()
                } else {
                    p.test_refresh_count()
                }
            });
            vcx.update(|window, cx| {
                ws.update(cx, |ws, cx| ws.focus_active(window, cx));
            });
            vcx.simulate_keystrokes("f5");
            vcx.run_until_parked();

            ws.read_with(vcx, |ws, cx| {
                let p = ws.pane().read(cx);
                let after_refresh = if kind == "disk" {
                    p.disk_view().expect("disk view").read(cx).test_rescan_count()
                } else {
                    p.test_refresh_count()
                };
                assert_eq!(
                    after_refresh,
                    before_refresh + 1,
                    "{kind}: F5 must actually refresh the embedded page view"
                );
                assert_eq!(p.path, page, "{kind}: F5 must not navigate away from the embedded page");
                if kind == "git" {
                    assert!(p.git_view().is_some(), "{kind}: F5 must keep the Git page view");
                } else {
                    assert!(p.disk_view().is_some(), "{kind}: F5 must keep the Disk page view");
                }
            });
        }
    }

    #[gpui_kit::test]
    fn closing_active_tab_restores_focus_to_surviving_tab(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(first), TabSpec::folder(second)]);

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.activate(1, window, cx);
                assert_eq!(ws.active, 1);
            });
        });
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.on_close_tab(&CloseTab, window, cx));
        });
        vcx.run_until_parked();

        let focused = vcx.update(|window, cx| {
            let ws_ref = ws.read(cx);
            assert_eq!(ws_ref.active, 0, "closing the active second tab must activate the surviving first tab");
            assert_eq!(ws_ref.tabs.len(), 1);
            ws_ref.pane().read(cx).focus_handle().is_focused(window)
        });
        assert!(focused, "focus must land on the surviving tab's pane");
    }

    #[gpui_kit::test]
    fn exiting_search_preserves_base_directory(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_path_buf();
        let file = base.join("kept.txt");
        std::fs::write(&file, "keep").unwrap();
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(base.clone())]);

        vcx.update(|window, cx| {
            let pane = ws.read(cx).pane().clone();
            pane.update(cx, |pane, cx| {
                pane.search("kept".to_string(), window, cx);
                assert!(pane.is_search());
                assert_eq!(pane.path, base);
            });
        });

        vcx.update(|_, cx| {
            let pane = ws.read(cx).pane().clone();
            pane.update(cx, |pane, cx| pane.leave_search(cx));
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            let pane = ws.pane().read(cx);
            assert_eq!(pane.path, base, "exiting search must keep the base directory");
            assert!(!pane.is_search());
            assert!(
                pane.visible_entries().iter().any(|e| e.name == "kept.txt"),
                "the base directory files must be listed again after search"
            );
        });
    }

    #[gpui_kit::test]
    fn f5_copy_from_local_to_git_pane_is_refused_without_mutating_files(cx: &mut gpui_kit::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().to_path_buf();
        let source = base.join("source.txt");
        std::fs::write(&source, "payload").unwrap();
        let git_page = crate::git_ui::page(&base);
        let (ws, vcx) = open_ws(cx, vec![TabSpec::folder(base.clone())]);
        select_first_row(&ws, vcx, &source);

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                ws.on_toggle_dual(&ToggleDual, window, cx);
                if let Some(right) = ws.tabs[ws.active].right.clone() {
                    right.update(cx, |pane, cx| pane.navigate(git_page.clone(), window, cx));
                }
            });
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| {
                if ws.pane().read(cx).path != base {
                    ws.on_switch_side(&SwitchSide, window, cx);
                }
            });
        });
        vcx.run_until_parked();

        ws.read_with(vcx, |ws, cx| {
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split());
            assert_eq!(ws.pane().read(cx).path, base, "the local left pane stays active");
            assert_eq!(tab.right.as_ref().unwrap().read(cx).path, git_page);
        });

        let jobs_before = crate::ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).len();
        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.on_copy_or_refresh(&CopyOrRefresh, window, cx));
        });
        vcx.run_until_parked();

        let jobs_after = crate::ops::JOBS.lock().unwrap_or_else(|e| e.into_inner()).len();
        assert_eq!(jobs_after, jobs_before, "F5 into a Git page must be refused before enqueueing any ops job");
        assert!(source.is_file(), "F5 copy into a Git page must not delete the source");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "payload");
        let names: Vec<String> = std::fs::read_dir(&base)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["source.txt".to_string()], "no files may be copied into the Git page");
    }
}

#[cfg(test)]
mod split_drop_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn tab_drop_edge_finds_center_edges_and_outside() {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(1000.), px(600.)));
        let at = |x: f32, y: f32| point(px(x), px(y));
        assert_eq!(tab_drop_edge(at(600., 350.), bounds), None, "center 56% has no edge");
        assert_eq!(tab_drop_edge(at(150., 350.), bounds), Some(TabDropEdge::Left));
        assert_eq!(tab_drop_edge(at(1050., 350.), bounds), Some(TabDropEdge::Right));
        assert_eq!(tab_drop_edge(at(600., 70.), bounds), Some(TabDropEdge::Top));
        assert_eq!(tab_drop_edge(at(600., 620.), bounds), Some(TabDropEdge::Bottom));
        // Corners choose the closest edge (normalized thresholds differ: 220 px vs 132 px).
        assert_eq!(tab_drop_edge(at(150., 60.), bounds), Some(TabDropEdge::Top));
        assert_eq!(tab_drop_edge(at(1050., 620.), bounds), Some(TabDropEdge::Bottom));
        // Outside the bounds is never a drop edge.
        assert_eq!(tab_drop_edge(at(99., 350.), bounds), None);
        assert_eq!(tab_drop_edge(at(600., 651.), bounds), None);
        assert_eq!(tab_drop_edge(at(50., 10.), bounds), None);
        assert_eq!(tab_drop_edge(at(1300., 900.), bounds), None);
    }

    #[gpui_kit::test]
    fn dropping_a_tab_on_an_edge_splits_and_closes_the_source_tab(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first_path, second_path) = (slot.clone(), first.clone(), second.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| {
                Workspace::build(
                    Some(vec![TabSpec::folder(first_path.clone()), TabSpec::folder(second_path.clone())]),
                    window,
                    cx,
                )
            });
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        vcx.update(|window, cx| ws.update(cx, |ws, cx| ws.activate(0, window, cx)));
        vcx.run_until_parked();
        assert_eq!(ws.read_with(vcx, |ws, _| ws.tabs.len()), 2);

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.drop_tab_to_split(1, 0, TabDropEdge::Right, window, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1, "the dragged source tab closes after moving into the split");
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split(), "dropping on an edge splits the active tab");
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(paths, vec![first.clone(), second.clone()], "left keeps the active tab, right shows the dragged one");
            assert_eq!(ws.closed_tabs.last().map(|t| t.left.clone()), Some(second.clone()));
        });
    }

    #[gpui_kit::test]
    fn dropping_the_only_tab_on_an_edge_splits_without_closing_it(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let only = root.path().join("only");
        std::fs::create_dir(&only).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, only_path) = (slot.clone(), only.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(only_path.clone())]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        vcx.update(|window, cx| {
            ws.update(cx, |ws, cx| ws.drop_tab_to_split(0, 0, TabDropEdge::Bottom, window, cx));
        });
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1);
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split());
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(paths, vec![only.clone(), only.clone()]);
            assert!(ws.closed_tabs.is_empty());
        });
    }

    #[gpui_kit::test]
    fn dragging_an_inactive_tab_to_an_edge_splits_the_previously_active_tab(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, first_path, second_path) = (slot.clone(), first.clone(), second.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| {
                Workspace::build(
                    Some(vec![TabSpec::folder(first_path.clone()), TabSpec::folder(second_path.clone())]),
                    window,
                    cx,
                )
            });
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.simulate_resize(size(px(1400.), px(900.)));
        vcx.update(|window, cx| {
            window.activate_window();
            ws.update(cx, |ws, cx| ws.activate(0, window, cx));
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(ws.read_with(vcx, |ws, _| ws.active), 0, "tab 0 starts active before dragging inactive tab 1");
        let tab = vcx.debug_bounds("tab-1").expect("second tab is drawn");
        let area = vcx.debug_bounds("tab-split-area").expect("pane area is drawn");
        let none = Modifiers::default();
        let start = tab.center();
        // A real press activates tab 2 before the drag starts; the split must
        // still use tab 1 (previously active) and tab 2 (dragged) without
        // duplicating tab 2.
        vcx.simulate_mouse_down(start, MouseButton::Left, none);
        vcx.simulate_mouse_move(point(start.x + px(24.), start.y + px(28.)), MouseButton::Left, none);
        assert!(vcx.update(|_, cx| cx.has_active_drag()), "the tab drag must start");
        let edge = point(area.origin.x + area.size.width - px(18.), area.origin.y + area.size.height * 0.5);
        vcx.simulate_mouse_move(edge, MouseButton::Left, none);
        vcx.simulate_mouse_up(edge, MouseButton::Left, none);
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, cx| {
            assert_eq!(ws.tabs.len(), 1, "the dragged source tab closes after moving into the split");
            let tab = &ws.tabs[ws.active];
            assert!(tab.layout.is_split(), "dropping on an edge splits the previously active tab");
            let paths: Vec<PathBuf> = tab.layout.all_panes().iter().map(|p| p.read(cx).path.clone()).collect();
            assert_eq!(
                paths,
                vec![first.clone(), second.clone()],
                "the previously active tab stays on the left and the dragged tab opens on the right"
            );
            assert_eq!(ws.closed_tabs.last().map(|t| t.left.clone()), Some(second.clone()));
        });
    }
}

#[cfg(test)]
mod onboarding_tests {
    use super::{latest_changelog_section, parse_semver, should_prompt_default_fm, should_show_whats_new};
    use core::prelude::v1::test;

    #[test]
    fn changelog_parser_reads_top_release_and_caps_bullets() {
        let markdown = "# Changelog\n\nIntro.\n\n## [1.2.3] - 2026-01-02\n\n### Fixed\n\n- **First** `item`\n- Second item\n\n## [1.2.2] - 2026-01-01\n\n- Old item\n";
        let (heading, bullets) = latest_changelog_section(markdown).unwrap();
        assert_eq!(heading, "[1.2.3] - 2026-01-02");
        assert_eq!(bullets, vec!["First item".to_string(), "Second item".to_string()]);

        let mut many = String::from("## [9.0.0] - 2026-01-01\n\n");
        for i in 0..20 {
            many.push_str(&format!("- item {i}\n"));
        }
        let (_, bullets) = latest_changelog_section(&many).unwrap();
        assert_eq!(bullets.len(), 12, "release highlights are capped");
        assert_eq!(bullets[0], "item 0");
        assert_eq!(bullets[11], "item 11");
        assert!(latest_changelog_section("# No release heading\n- bullet").is_none());

        let (ru_heading, ru_bullets) = latest_changelog_section(include_str!("../CHANGELOG.ru.md")).unwrap();
        assert!(!ru_heading.is_empty());
        assert!(!ru_bullets.is_empty());
        let (en_heading, en_bullets) = latest_changelog_section(include_str!("../CHANGELOG.md")).unwrap();
        assert!(!en_heading.is_empty());
        assert!(!en_bullets.is_empty());
    }

    #[test]
    fn whats_new_only_shows_after_upgrade_when_enabled() {
        assert_eq!(parse_semver("0.8.0"), Some((0, 8, 0)));
        assert_eq!(parse_semver("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("2.3.4+build"), Some((2, 3, 4)));
        assert_eq!(parse_semver("bad"), None);
        assert_eq!(parse_semver("1.2"), None);

        // Brand-new install: empty last_seen and no existing config stays quiet.
        assert!(!should_show_whats_new("", "0.8.0", true, false), "a brand-new install stays quiet");
        // Legacy existing profile upgrading from a version without last_seen_version.
        assert!(should_show_whats_new("", "0.8.0", true, true));
        assert!(!should_show_whats_new("", "0.8.0", false, true), "the setting can turn it off");
        // Upgrades, same version and downgrades.
        assert!(should_show_whats_new("0.7.2", "0.8.0", true, false));
        assert!(should_show_whats_new("0.7.2", "0.8.0", true, true));
        assert!(!should_show_whats_new("0.8.0", "0.8.0", true, true));
        assert!(!should_show_whats_new("0.8.0", "0.7.2", true, true), "a downgrade never shows What's New");
        assert!(!should_show_whats_new("0.7.2", "0.8.0", false, true), "the setting can turn it off");
        assert!(!should_show_whats_new("not-a-version", "0.8.0", true, true));
    }

    #[test]
    fn default_fm_prompt_only_for_new_windows_profiles() {
        assert!(should_prompt_default_fm(false, false, true));
        assert!(!should_prompt_default_fm(true, false, true), "already prompted once");
        assert!(!should_prompt_default_fm(false, true, true), "already the default");
        assert!(!should_prompt_default_fm(false, false, false), "Windows-only opt-in");
    }
}

#[cfg(test)]
mod input_history_tests {
    use super::InputHistory;
    use core::prelude::v1::test;

    #[test]
    fn push_dedups_moves_repeats_to_end_and_caps_entries() {
        let mut h = InputHistory::default();
        h.push("a");
        h.push("b");
        h.push("a");
        assert_eq!(h.entries, ["b", "a"]);
        for i in 0..60 {
            h.push(&format!("v{i}"));
        }
        assert_eq!(h.entries.len(), 50);
        assert_eq!(h.entries.first().map(String::as_str), Some("v10"));
        assert_eq!(h.entries.last().map(String::as_str), Some("v59"));
        h.push("   ");
        assert_eq!(h.entries.len(), 50);
    }

    #[test]
    fn address_glob_query_detects_masks_and_skips_paths_and_uris() {
        use super::is_address_glob_query;
        assert!(is_address_glob_query("*.jpg"));
        assert!(is_address_glob_query("*invoice*"));
        assert!(is_address_glob_query("report_?.pdf"));
        assert!(!is_address_glob_query(""));
        assert!(!is_address_glob_query("plain"));
        assert!(!is_address_glob_query("/tmp/*.jpg"));
        assert!(!is_address_glob_query(r"C:\Photos\*.png"));
        assert!(!is_address_glob_query("https://example.com/?q=1"));
        assert!(!is_address_glob_query("@work*"));
        assert!(!is_address_glob_query(">ls *.rs"));
    }

    #[test]
    fn prev_next_walk_and_restore_the_draft() {
        let mut h = InputHistory::default();
        h.push("one");
        h.push("two");
        h.push("three");
        assert_eq!(h.prev("draft").as_deref(), Some("three"));
        assert_eq!(h.prev("three").as_deref(), Some("two"));
        assert_eq!(h.prev("two").as_deref(), Some("one"));
        assert_eq!(h.prev("one"), None);
        assert_eq!(h.next().as_deref(), Some("two"));
        assert_eq!(h.next().as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("draft"));
        assert_eq!(h.next(), None);
        // Editing (or reset) starts again from the newest entry with a fresh draft.
        h.reset();
        assert_eq!(h.next(), None);
        assert_eq!(h.prev("new draft").as_deref(), Some("three"));
        assert_eq!(h.next().as_deref(), Some("new draft"));
    }

    #[test]
    fn empty_history_never_navigates() {
        let mut h = InputHistory::default();
        assert_eq!(h.prev("x"), None);
        assert_eq!(h.next(), None);
        h.push("");
        assert!(h.entries.is_empty());
    }
}

#[cfg(test)]
mod embedded_tool_tests {
    use super::{Entity, NewTab, OpenOrganizer, Rc, TabSpec, Workspace};
    use gpui_kit::AppContext as _;

    #[gpui_kit::test]
    fn esc_and_tab_shortcuts_close_embedded_tool_opened_from_keyboard(cx: &mut gpui_kit::TestAppContext) {
        crate::test_support::init_app(cx);
        cx.update(crate::shelf::init);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let (ws_slot, opened) = (slot.clone(), path.clone());
        let (_root, vcx) = cx.add_window_view(move |window, cx| {
            let ws = cx.new(|cx| Workspace::build(Some(vec![TabSpec::folder(opened)]), window, cx));
            *ws_slot.borrow_mut() = Some(ws.clone());
            gpui_kit::component::Root::new(ws, window, cx)
        });
        let ws = slot.borrow().clone().unwrap();
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();

        // Focus starts on the file pane; opening Organizer from keyboard must move
        // focus onto Workspace so the very first Escape closes it without a click.
        ws.update_in(vcx, |ws, window, cx| ws.on_open_organizer(&OpenOrganizer, window, cx));
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |ws, _| ws.tool_view.is_some()), "organizer opened embedded");

        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| {
            assert!(ws.tool_view.is_none(), "first Escape must close the embedded tool");
        });
        let pane_focused = vcx.update(|window, cx| {
            let pane_fh = ws.read(cx).pane().read(cx).focus_handle();
            pane_fh.is_focused(window)
        });
        assert!(pane_focused, "closing embedded tool must restore focus to the active pane");

        // Opening a new tab via keyboard (`Ctrl+T` / `NewTab`) while an embedded
        // tool is active must close the overlay so the new tab is visible.
        ws.update_in(vcx, |ws, window, cx| ws.on_open_organizer(&OpenOrganizer, window, cx));
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |ws, _| ws.tool_view.is_some()));
        ws.update_in(vcx, |ws, window, cx| ws.on_new_tab(&NewTab, window, cx));
        vcx.run_until_parked();
        ws.read_with(vcx, |ws, _| {
            assert!(ws.tool_view.is_none(), "NewTab must close embedded tool overlay");
            assert_eq!(ws.tabs.len(), 2);
        });
    }
}
