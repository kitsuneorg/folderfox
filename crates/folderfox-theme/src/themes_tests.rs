//! Tests of the colour themes.

use super::*;

fn all_presets() -> impl Iterator<Item = &'static Preset> {
    PRESETS.iter().chain(LEGACY_PRESETS.iter())
}

#[test]
fn hex_roundtrip() {
    for p in all_presets() {
        for c in p.colors {
            assert_eq!(hex(color(c)), format!("{c:06x}"), "{}", p.key);
        }
    }
    assert_eq!(parse("#FF8000").map(hex).as_deref(), Some("ff8000"));
    assert!(parse("12345").is_none() && parse("zzzzzz").is_none());
}

#[test]
fn muted_text_reads_on_every_surface() {
    // Dimmed text on the background, the panel and the hover colour of
    // every preset: WCAG AA for normal text, no rounding.
    for p in all_presets() {
        let [bg, panel, _, muted, _, hover] = p.colors;
        for (surface, what) in [(bg, "background"), (panel, "panel"), (hover, "hover")] {
            let r = crate::design::tokens::contrast_ratio(muted, surface);
            assert!(r >= 4.5, "{}: muted on {what} is {r:.2}", p.key);
        }
    }
}

#[test]
fn all_themes_meet_wcag_aa_accent_contrast() {
    let fallback = crate::design::tokens::DesignTokens::CARBON.accent;
    for p in all_presets() {
        let accent = p.accent.unwrap_or(fallback);
        let target = if matches!(p.key, "contrast" | "contrast-dark") { 7.0 } else { 4.5 };
        for (surface, what) in [
            (p.colors[0], "background"),
            (p.colors[1], "surface"),
            (p.colors[5], "hover"),
        ] {
            let r = crate::design::tokens::contrast_ratio(accent, surface);
            assert!(
                r >= target,
                "{}: accent {accent:06x} on {what} {surface:06x} is {r:.2} (need {target:.1})",
                p.key
            );
        }
        assert!(p.accent.is_some(), "{} has no accent", p.key);
    }
}

#[test]
fn preset_keys_are_unique() {
    let mut keys: Vec<_> = all_presets().map(|p| p.key).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), PRESETS.len() + LEGACY_PRESETS.len());
    assert_eq!(PRESETS.len(), 6);
    // Only WinUI brings a shape and states of its own.
    for p in all_presets() {
        let winui = p.key.starts_with("winui-");
        assert_eq!((p.design.is_some(), p.states.is_some()), (winui, winui), "{}", p.key);
    }
    assert!(PRESETS.iter().all(|p| !p.community));
    assert!(PRESETS.iter().any(|p| p.key == "contrast-dark" && p.dark));
    assert!(LEGACY_PRESETS.len() == 41);
}

#[test]
fn user_theme_json() {
    let t = parse_theme(r##"{"name":"Nord","mode":"dark","colors":{"bg":"#2e3440","fg":"eceff4","accent":"#88c0d0"}}"##).unwrap();
    assert_eq!((t.name.as_str(), t.dark, t.colors[0], t.colors[2], t.accent), ("Nord", true, 0x2e3440, 0xeceff4, Some(0x88c0d0)));
    // Missing roles come from the default dark preset.
    assert_eq!(t.colors[1], PRESETS.iter().find(|p| p.dark).unwrap().colors[1]);
    let light = parse_theme(r#"{"name":"L","mode":"light"}"#).unwrap();
    assert!(!light.dark && light.accent.is_none());
}

#[test]
fn invalid_theme_json() {
    assert!(parse_theme("not json").is_err());
    assert!(parse_theme(r#"{"mode":"dark"}"#).is_err());
    assert!(parse_theme(r#"{"name":"A","mode":"grey"}"#).is_err());
    assert!(parse_theme(r##"{"name":"A","mode":"dark","colors":{"bg":"#12"}}"##).is_err());
    assert!(parse_theme(r#"{"name":"A","mode":"dark","colors":{"bg":5}}"#).is_err());
}

#[test]
fn export_preserves_unrelated_files_and_updates_only_the_matching_theme() {
    let dir = tempfile::tempdir().unwrap();
    let save = |name: &str, dark, accent| {
        export_in(dir.path(), &UserTheme {
            name: name.into(),
            dark,
            colors: PRESETS[0].colors,
            accent: Some(accent),
            states: None,
            design: None,
            ui_font: None,
            mono_font: None,
        }).unwrap()
    };
    let dark = save("a/b", true, 1);
    let light = save("a/b", false, 2);
    let other = save("a:b", true, 3);
    assert_eq!(save("a/b", false, 4), light);
    for (path, accent) in [(dark, 1), (light, 4), (other, 3)] {
        assert_eq!(parse_theme(&std::fs::read_to_string(path).unwrap()).unwrap().accent, Some(accent));
    }
    let invalid = dir.path().join("Mine.json");
    std::fs::write(&invalid, "not a theme").unwrap();
    assert_ne!(save("Mine", true, 5), invalid);
    assert_eq!(std::fs::read_to_string(invalid).unwrap(), "not a theme");
}

#[test]
fn exported_theme_parses_back() {
    let colors = PRESETS[0].colors;
    let theme = UserTheme {
        name: "My".into(),
        dark: true,
        colors,
        accent: Some(0x112233),
        states: None,
        design: None,
        ui_font: None,
        mono_font: None,
    };
    let t = parse_theme(&theme_json(&theme)).unwrap();
    assert_eq!((t.colors, t.accent, t.name.as_str()), (colors, Some(0x112233), "My"));
    assert_eq!(file_stem("a/b:c"), "a_b_c");
}

#[test]
fn all_presets_have_readable_foreground() {
    for p in all_presets() {
        let [bg, panel, fg, _, _, hover] = p.colors;
        for (surface, what) in [(bg, "background"), (panel, "panel"), (hover, "hover")] {
            let r = crate::design::tokens::contrast_ratio(fg, surface);
            assert!(r >= 4.5, "{}: fg on {what} is {r:.2}", p.key);
        }
        assert!(bg != panel && panel != hover && bg != hover, "{}: surfaces are not distinct", p.key);
    }
    assert!(LEGACY_PRESETS.iter().any(|p| p.community && p.dark));
    assert!(LEGACY_PRESETS.iter().any(|p| p.community && !p.dark));
}

#[test]
fn zed_json_imports_dark_and_light_themes() {
    let text = r##"{
            "themes": [
                {"name":"Zed Dark","appearance":"dark","style":{
                    "background":"#1e1e2e","surface.background":"#181825","text":"#cdd6f4",
                    "text.muted":"#a6adc8","border":"#45475a","element.hover":"#313244","text.accent":"#89b4fa"
                }},
                {"name":"Zed Light","appearance":"light","style":{
                    "background":"#fafafa","panel.background":"#f0f0f0ff","text":"#383a42",
                    "text.muted":"#5f626d","border":"#d4d4d4","element.hover":"#e5e5e6","element.selected":"#4078f2"
                }},
                {"name":"Minimal","appearance":"dark","style":{"background":"#101010"}}
            ]
        }"##;
    let list = parse_zed_themes(text).unwrap();
    assert_eq!(list.len(), 3);
    assert!(list[0].dark && !list[1].dark && list[2].dark);
    assert_eq!(list[0].colors, [0x1e1e2e, 0x181825, 0xcdd6f4, 0xa6adc8, 0x45475a, 0x313244]);
    assert_eq!(list[0].accent, Some(0x89b4fa));
    assert_eq!(list[1].colors[1], 0xf0f0f0);
    assert_eq!(list[1].accent, Some(0x4078f2));
    assert_eq!(list[2].colors[0], 0x101010);
    assert_ne!(list[2].colors[1], list[2].colors[0]);
    assert_eq!(list[2].accent, None);
    assert!(parse_zed_themes(r#"{"themes":[]}"#).is_err());
    assert!(parse_zed_themes(r#"{"themes":[{"name":"A","appearance":"grey","style":{}}]}"#).is_err());
}

#[test]
fn tdesktop_palette_imports_hex_refs_and_cycles() {
    let text = r#"
            // line comment
            windowBg: #1c2733;
            dialogsBg: base;
            sideBarBg: #202b36;
            base: #17212b;
            windowFg: #ffffff;
            windowSubTextFg: #a0b0c0;
            dialogsDividerFg: #2f3b47;
            windowBgOver: #202b36aa;
            windowActiveTextFg: accent;
            accent: #5288c1;
            loopA: loopB;
            loopB: loopA;
            /* windowBg: #000000; */
        "#;
    let t = parse_tdesktop_palette("Telegram Dark", text).unwrap();
    assert!(t.dark);
    assert_eq!(t.colors[0], 0x1c2733);
    assert_eq!(t.colors[1], 0x17212b);
    assert_eq!(t.colors[2], 0xffffff);
    assert_eq!(t.colors[3], 0xa0b0c0);
    assert_eq!(t.colors[4], 0x2f3b47);
    assert_eq!(t.colors[5], 0x202b36);
    assert_eq!(t.accent, Some(0x5288c1));

    let light = parse_tdesktop_palette(
        "Telegram Light",
        "windowBg: #f5f5f5; windowFg: #111111; windowSubTextFg: #555555;",
    )
    .unwrap();
    assert!(!light.dark && light.colors[0] == 0xf5f5f5 && light.colors[2] == 0x111111);

    let cyclic = parse_tdesktop_palette(
        "Cycle",
        "windowBg: #101010; windowFg: loopA; loopA: loopB; loopB: loopA;",
    )
    .unwrap();
    assert_eq!(cyclic.colors[0], 0x101010);
    assert!(parse_tdesktop_palette("Empty", "just: nothing;").is_err());
}

#[test]
fn tdesktop_theme_zip_reads_colors_only() {
    use std::io::Write as _;
    let make = |entries: &[(&str, &[u8])]| {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, bytes) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(bytes).unwrap();
            }
            w.finish().unwrap();
        }
        cursor.into_inner()
    };
    let colors = b"windowBg: #101820; dialogsBg: #0c1218; windowFg: #f0f0f0; \
        windowSubTextFg: #b0b8c0; windowBgOver: #1a2430; windowActiveTextFg: #58a6ff;";
    let bytes = make(&[("background.jpg", &[0u8; 4096]), ("colors.tdesktop-theme", colors)]);
    let t = parse_tdesktop_theme_zip("Telegram Night", &bytes).unwrap();
    assert_eq!(t.name, "Telegram Night");
    assert!(t.dark);
    assert_eq!(t.colors[0], 0x101820);
    assert_eq!(t.colors[1], 0x0c1218);
    assert_eq!(t.colors[2], 0xf0f0f0);
    assert_eq!(t.colors[3], 0xb0b8c0);
    assert_eq!(t.colors[5], 0x1a2430);
    assert_eq!(t.accent, Some(0x58a6ff));

    let palette = make(&[("colors.tdesktop-palette", b"windowBg: #fafafa; windowFg: #111111;")]);
    let t = parse_tdesktop_theme_zip("Telegram Day", &palette).unwrap();
    assert!(!t.dark && t.colors[0] == 0xfafafa);
    assert!(parse_tdesktop_theme_zip("Empty", &make(&[("readme.txt", b"x")])).is_err());
}

#[test]
fn attheme_imports_signed_argb_colors() {
    let dark = "\
windowBackgroundWhite=-15066598
actionBarDefault=-14013910
windowBackgroundWhiteBlackText=-2039584
windowBackgroundWhiteGrayText=-6250336
divider=-13421773
listSelectorSDK21=-13619152
windowBackgroundWhiteBlueText4=-10967297
";
    let t = parse_attheme("Android Dark", dark).unwrap();
    assert!(t.dark);
    assert_eq!(t.colors, [0x1a1a1a, 0x2a2a2a, 0xe0e0e0, 0xa0a0a0, 0x333333, 0x303030]);
    assert_eq!(t.accent, Some(0x58a6ff));

    let light = "\
windowBackgroundWhite=-657931
actionBarDefault=-11890462
windowBackgroundWhiteBlackText=-15658735
windowBackgroundWhiteGrayText=-11184811
divider=-2236963
listSelectorSDK21=-1513240
windowBackgroundWhiteBlueText4=-14784779
";
    let t = parse_attheme("Android Light", light).unwrap();
    assert!(!t.dark);
    assert_eq!(t.colors, [0xf5f5f5, 0x4a90e2, 0x111111, 0x555555, 0xdddddd, 0xe8e8e8]);
    assert_eq!(t.accent, Some(0x1e66f5));
    assert!(parse_attheme("Empty", "unknown=1").is_err());
}

#[test]
fn light_v1_derives_hover_and_retains_explicit_states_on_export() {
    let source = r#"{
            "schema_version":1,"name":"Cloud","dark":false,
            "canvas":"f7f9fc","surface":"eef2f8","raised":"ffffff","border":"d9e0ea",
            "text":"1e2633","muted":"5e687d","accent":"e5714a","selection":"ffddee","danger":"882244"
        }"#;
    let t = parse_theme(source).unwrap();
    let [bg, _, fg, muted, _, hover] = t.colors;
    assert_ne!(bg, hover);
    for text in [fg, muted] {
        assert!(crate::design::tokens::contrast_ratio(text, hover) >= 4.5);
    }
    assert_eq!(t.states, Some(ThemeStates { raised: 0xffffff, selection: 0xffddee, danger: 0x882244 }));
    let mut colors = t.colors;
    colors[5] = 0xe9eff5;
    let theme = UserTheme {
        name: t.name.clone(),
        dark: t.dark,
        colors,
        accent: t.accent,
        states: t.states,
        design: None,
        ui_font: None,
        mono_font: None,
    };
    let saved = theme_json(&theme);
    let again = parse_theme(&saved).unwrap();
    assert_eq!(again.colors, colors);
    assert_eq!(again.states, t.states);
    assert_eq!(again.accent, t.accent);
}

#[test]
fn theme_schema_v2_parses_validates_and_roundtrips() {
    let source = r##"{
            "design_version": 2,
            "name": "Aurora Fox",
            "author": "ann",
            "mode": "dark",
            "colors": {
                "bg": "#101418", "panel": "#171d24", "fg": "#e8eef5",
                "muted": "#95a3b3", "border": "#2a3340", "hover": "#222b35",
                "accent": "#e5714a"
            },
            "surface": {
                "mode": "blur", "opacity": 0.5, "tint_top": "#112233",
                "tint_bottom": "445566", "rim": 0.2, "solid_files": true,
                "contrast_policy": "protect"
            },
            "layout": {
                "radius": 8.0, "islands_gap": 2.0, "density": "compact",
                "border_style": "crisp", "selection_style": "left_bar",
                "tab_style": "underline"
            },
            "states": { "raised": "#202832", "selection": "#34465c", "danger": "#f08b8b" }
        }"##;
    let theme = parse_theme(source).unwrap();
    assert_eq!(theme.name, "Aurora Fox");
    assert!(theme.dark);
    assert_eq!(theme.colors[0], 0x101418);
    assert_eq!(theme.accent, Some(0xe5714a));
    let design = theme.design.as_ref().unwrap();
    let surface = design.surface.as_ref().unwrap();
    assert_eq!(surface.mode, crate::design::style::SurfaceMode::Blur);
    assert_eq!(surface.opacity, 0.5);
    assert_eq!(surface.tint_top.as_deref(), Some("#112233"));
    assert_eq!(surface.tint_bottom.as_deref(), Some("445566"));
    assert_eq!(surface.contrast_policy, crate::design::style::ContrastPolicy::Protect);
    let layout = design.layout.as_ref().unwrap();
    assert_eq!(layout.radius, 8.0);
    assert_eq!(layout.density, crate::design::style::Density::Compact);
    assert_eq!(layout.selection_style, crate::design::style::SelectionStyle::LeftBar);
    assert_eq!(layout.tab_style, crate::design::style::DesignTabStyle::Underline);
    assert_eq!(theme.states, Some(ThemeStates { raised: 0x202832, selection: 0x34465c, danger: 0xf08b8b }));

    let value = theme_to_json_value(&theme, Some("ann"));
    assert!(value.get("schema_version").is_none(), "v2 must never emit schema_version");
    assert_eq!(value["design_version"], 2);
    assert_eq!(value["name"], "Aurora Fox");
    assert_eq!(value["author"], "ann");
    assert_eq!(value["mode"], "dark");
    assert_eq!(value["colors"]["accent"], "#e5714a");
    assert_eq!(value["surface"]["mode"], "blur");
    assert_eq!(value["layout"]["tab_style"], "underline");
    assert_eq!(value["states"]["raised"], "#202832");
    let reparsed = parse_theme(&value.to_string()).unwrap();
    assert_eq!(reparsed, theme);
}

#[test]
fn theme_schema_v2_rejects_bad_versions_fields_and_names() {
    let base = r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"}}"##;
    assert!(parse_theme(base).is_ok());

    assert!(
        parse_theme(&base.replace("\"design_version\":2", "\"design_version\":3"))
            .unwrap_err()
            .contains("unsupported design_version")
    );
    assert!(parse_theme(r#"{"design_version":2,"name":"Ok","mode":"dark","colors":{},"extra":1}"#).is_err());
    assert!(
        parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010","bogus":"#ffffff"}}"##)
            .is_err()
    );
    assert!(
        parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"surface":{"mode":"blur","nope":1}}"##)
            .is_err()
    );
    assert!(
        parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"surface":{"opacity":1.5}}"##)
            .is_err()
    );
    assert!(parse_theme(r##"{"design_version":2,"name":"Ok","mode":"dark","colors":{"bg":"#101010"},"layout":{"radius":20}}"##).is_err());

    let long_name = "x".repeat(41);
    let long = format!(r##"{{"design_version":2,"name":"{long_name}","mode":"dark","colors":{{"bg":"#101010"}}}}"##);
    assert!(parse_theme(&long).is_err());
    let forty = "x".repeat(40);
    let ok_forty = format!(r##"{{"design_version":2,"name":"{forty}","mode":"dark","colors":{{"bg":"#101010"}}}}"##);
    assert!(parse_theme(&ok_forty).is_ok());
    assert!(
        parse_theme(r##"{"design_version":2,"name":"Bad\u0007Name","mode":"dark","colors":{"bg":"#101010"}}"##)
            .is_err()
    );
    // ThemeFileV1 uses the same 1..=40 character cap.
    let v1_long = format!(
        r##"{{"schema_version":1,"name":"{long_name}","dark":true,"canvas":"101010","surface":"171717","raised":"202020","border":"303030","text":"eeeeee","muted":"999999","accent":"e5714a","selection":"333333","danger":"ff0000"}}"##
    );
    assert!(crate::design::tokens::ThemeFileV1::parse_json(&v1_long).is_err());
}

#[test]
fn install_catalog_json_rejects_accent_mismatch() {
    let json = r##"{"name":"Accent Test","mode":"dark","colors":{"bg":"#101418","panel":"#171d24","fg":"#e8eef5","muted":"#95a3b3","border":"#2a3340","hover":"#222b35","accent":"#e5714a"}}"##;
    let colors = [0x101418, 0x171d24, 0xe8eef5, 0x95a3b3, 0x2a3340, 0x222b35];
    assert!(install_catalog_json(json, "accent-test", true, colors, 0x00ff00).is_err());
    assert!(install_catalog_json(json, "accent-test", false, colors, 0xe5714a).is_err());
    assert!(install_catalog_json(json, "accent-test", true, [0; 6], 0xe5714a).is_err());
}

#[test]
fn migrates_legacy_presets_to_user_themes() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(migrate_legacy_preset_in(dir.path(), "carbon", true), None, "built-in stays built-in");
    assert!(!dir.path().join("migrated-carbon.json").exists());

    let nord = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
    assert_eq!(nord, format!("{USER_PREFIX}Nord"));
    let nord_file = dir.path().join("migrated-nord.json");
    let parsed = parse_theme(&std::fs::read_to_string(&nord_file).unwrap()).unwrap();
    assert_eq!(parsed.name, "Nord");
    assert!(parsed.dark);
    assert_eq!(parsed.colors, legacy_preset("nord", true).unwrap().colors);
    assert_eq!(parsed.accent, Some(0x88c0d0));

    let graphite = migrate_legacy_preset_in(dir.path(), "graphite", true).unwrap();
    assert_eq!(graphite, format!("{USER_PREFIX}Графит"));
    let parsed = parse_theme(&std::fs::read_to_string(dir.path().join("migrated-graphite.json")).unwrap()).unwrap();
    assert_eq!(parsed.colors, legacy_preset("graphite", true).unwrap().colors);

    assert_eq!(migrate_legacy_preset_in(dir.path(), "graphite", false), None, "wrong mode");
    assert_eq!(migrate_legacy_preset_in(dir.path(), "does-not-exist", true), None);
}

#[test]
fn migrate_legacy_preset_never_overwrites_existing_file_or_collides_name() {
    let dir = tempfile::tempdir().unwrap();
    let existing_path = dir.path().join("migrated-nord.json");
    let custom_json = r##"{"name":"Nord","mode":"dark","colors":{"bg":"#010203","panel":"#040506","fg":"#fefefe","muted":"#aaaaaa","border":"#333333","hover":"#111111","accent":"#ff0000"}}"##;
    std::fs::write(&existing_path, custom_json).unwrap();

    let key = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
    assert_eq!(key, "user:Nord (migrated)");
    assert_eq!(std::fs::read_to_string(&existing_path).unwrap(), custom_json);
    let new_path = dir.path().join("migrated-nord-2.json");
    assert!(new_path.is_file());
    let migrated = parse_theme(&std::fs::read_to_string(&new_path).unwrap()).unwrap();
    assert_eq!(migrated.name, "Nord (migrated)");

    // Running migration again reuses the identical migrated palette.
    let key2 = migrate_legacy_preset_in(dir.path(), "nord", true).unwrap();
    assert_eq!(key2, "user:Nord (migrated)");
    assert!(!dir.path().join("migrated-nord-3.json").exists());
}

#[test]
fn strict_hex_rejects_double_hash_and_plus_sign() {
    assert!(parse_theme(r###"{"name":"Bad","mode":"dark","colors":{"bg":"##112233"}}"###).is_err());
    assert!(parse_theme(r###"{"name":"Bad","mode":"dark","colors":{"bg":"+12345"}}"###).is_err());
}
