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
        let left = visible_split(0.15, w);
        assert_eq!(left * w, PANE_MIN_W);
        let after = visible_split(left + 46. / 800., w);
        assert!(((after - left) * 800. - 46.).abs() < 0.001);
        assert_eq!(w - visible_split(0.85, w) * w - SPLITTER_W, PANE_MIN_W);
        assert_eq!(visible_split(0.5, 485.) * 485., 240.);
        assert_eq!(visible_split(0.5, 900.), 0.5);
        let h = visible_bottom_height(280., 332., false);
        assert_eq!(h, 189.);
        assert_eq!(visible_bottom_height(h - 45. / 1.25, 332., false), 153.);
        assert_eq!(visible_bottom_height(280., 332., true), 159.);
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
