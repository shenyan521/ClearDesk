use super::dnd::url_shortcut_base_name;

#[test]
fn url_shortcut_names_prefer_the_browser_title() {
    assert_eq!(
        url_shortcut_base_name(Some("Rust: fast?.url"), "https://www.rust-lang.org/"),
        "Rust- fast-"
    );
    assert_eq!(
        url_shortcut_base_name(None, "https://example.com/docs/page.html?x=1"),
        "example.com - page.html"
    );
    assert_eq!(
        url_shortcut_base_name(None, "https://example.com"),
        "example.com"
    );
    assert_eq!(
        url_shortcut_base_name(Some("   "), "https://"),
        "新建 Internet 快捷方式"
    );
}

/// Peek search matches the shown name or the file name (its extension may be hidden), ignoring
/// case; namespace items match by their shown name only.
#[test]
fn peek_search_matches_names_and_hidden_extensions() {
    use super::peek::search_matches;
    let report = Some(r"c:\users\me\desktop\report 2026.pdf");
    assert!(search_matches("Report 2026", report, "port 20"));
    assert!(search_matches("Report 2026", report, ".pdf"));
    assert!(!search_matches("Report 2026", report, "docx"));
    assert!(search_matches(
        "会议记录.docx",
        Some(r"c:\d\会议记录.docx"),
        "记录"
    ));
    let bin = Some("::{645ff040-5081-101b-9f08-00aa002f954e}");
    assert!(search_matches("回收站", bin, "回收"));
    assert!(!search_matches("回收站", bin, "645"));
    assert!(search_matches("Shell item", None, "shell"));
    assert!(search_matches("会议记录.docx", None, "hyjl"));
    assert!(search_matches("会议记录.docx", None, "huiyi jilu"));
    assert!(search_matches("项目计划 2026.pdf", None, "xmjh 2026"));
    assert!(!search_matches("会议记录.docx", None, "hyjl 2027"));
}

mod ipc {
    use super::super::fence_options::{FenceProp, parse_fence_prop};
    use super::super::ipc::{
        AUTO_SNAPSHOT_PREFIX, MAX_NAME_CHARS, MIN_EXPIRY_MS, adjusted, auto_snapshot_slot,
        check_rule_conditions, checked_name, is_inbox_alias, patch_settings_path,
        prune_auto_snapshots, request_expiry, snapshot_dto, validate_rect,
        visible_settings_json,
    };
    use pecofence_core::geometry::WorkArea;
    use pecofence_core::{Cond, MAX_SNAPSHOTS, Settings, Snapshot, ViewLayout};
    use pecofence_ipc::{ErrorCode, Rect};
    use serde_json::json;
    use std::time::Duration;

    fn work(device: &str, left: i32, top: i32, w: i32, h: i32, dpi: u32) -> WorkArea {
        WorkArea {
            device_path: device.into(),
            gdi_name: String::new(),
            left,
            top,
            right: left + w,
            bottom: top + h,
            dpi,
            mon_left: left,
            mon_top: top,
            mon_right: left + w,
            mon_bottom: top + h + 40,
        }
    }

    fn two_monitors() -> Vec<WorkArea> {
        vec![
            work("primary", 0, 0, 1920, 1040, 96),
            // A 150 % monitor to the left, taller than the primary.
            work("left", -2560, -200, 2560, 1400, 144),
        ]
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn rect_validation_accepts_rects_centred_on_a_monitor() {
        let areas = two_monitors();
        assert_eq!(
            validate_rect(rect(100, 100, 300, 200), &areas)
                .unwrap()
                .device_path,
            "primary"
        );
        // Hanging off the edge is fine as long as the centre is on screen.
        assert_eq!(
            validate_rect(rect(-2700, 0, 400, 300), &areas)
                .unwrap()
                .device_path,
            "left"
        );
        // Minimum size scales with the monitor's DPI: 64x36 DIP is 96x54 px at 150 %.
        assert!(validate_rect(rect(-1000, 500, 64, 36), &areas).is_err());
        assert!(validate_rect(rect(-1000, 500, 96, 54), &areas).is_ok());
        assert!(validate_rect(rect(500, 500, 64, 36), &areas).is_ok());
    }

    #[test]
    fn rect_validation_rejects_overflow_offscreen_and_bad_sizes() {
        let areas = two_monitors();
        let err = validate_rect(rect(i32::MAX - 10, 0, 300, 200), &areas).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("overflow"), "{}", err.message);
        let err = validate_rect(rect(0, i32::MAX, 300, 200), &areas).unwrap_err();
        assert!(err.message.contains("overflow"), "{}", err.message);

        let err = validate_rect(rect(0, 0, 0, 200), &areas).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("positive"), "{}", err.message);
        assert!(validate_rect(rect(0, 0, 300, -1), &areas).is_err());

        // Centre below both monitors' work areas (on the primary's taskbar strip).
        let err = validate_rect(rect(100, 1030, 300, 200), &areas).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert_eq!(
            err.message,
            "rect centre is outside every monitor's work area"
        );
        let details = err.details.unwrap();
        assert_eq!(details["workAreas"].as_array().unwrap().len(), 2);
        assert_eq!(details["centre"], json!({ "x": 250, "y": 1130 }));
        // Far to the right of everything.
        assert!(validate_rect(rect(5000, 0, 300, 200), &areas).is_err());
        // Nothing connected.
        assert!(validate_rect(rect(0, 0, 300, 200), &[]).is_err());

        // Too small on the primary (36 px wide) and too large (over 8192 DIP).
        let err = validate_rect(rect(500, 500, 36, 100), &areas).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(
            err.message.contains("outside the allowed range"),
            "{}",
            err.message
        );
        assert!(validate_rect(rect(-4000, 500, 9000, 9000), &areas).is_err());
        // 8192 DIP at 150 % is 12288 px: allowed on the left monitor, whose work area holds
        // the centre (-1280, 500); the same size is over the limit on the 96 dpi primary.
        assert!(validate_rect(rect(-7424, -5644, 12288, 12288), &areas).is_ok());
        assert!(validate_rect(rect(-5184, -5624, 12288, 12288), &areas).is_err());
    }

    #[test]
    fn names_are_trimmed_and_length_limited() {
        assert_eq!(checked_name("title", "  Work  ").unwrap(), "Work");
        let err = checked_name("title", "   ").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("title"), "{}", err.message);
        let just_fits = "字".repeat(MAX_NAME_CHARS);
        assert_eq!(checked_name("rule name", &just_fits).unwrap(), just_fits);
        let too_long = "x".repeat(MAX_NAME_CHARS + 1);
        let err = checked_name("snapshot name", &too_long).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(err.message.contains("257"), "{}", err.message);
        assert_eq!(err.details.unwrap()["max"], json!(MAX_NAME_CHARS));
        // Surrounding whitespace does not count.
        let padded = format!("  {}  ", "y".repeat(MAX_NAME_CHARS));
        assert!(checked_name("title", &padded).is_ok());
        // parse_fence_prop("title") goes through the same check.
        let err = parse_fence_prop("title", &json!(too_long)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
    }

    #[test]
    fn tiny_timeouts_still_run_once() {
        assert_eq!(request_expiry(0), Duration::from_millis(MIN_EXPIRY_MS));
        assert_eq!(request_expiry(50), Duration::from_millis(MIN_EXPIRY_MS));
        assert_eq!(request_expiry(15_000), Duration::from_millis(15_000));
    }

    #[test]
    fn rules_need_a_condition() {
        let err = check_rule_conditions(&[]).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert!(
            err.message.contains("at least one condition"),
            "{}",
            err.message
        );
        // The hint once named `describe rules.add`, which the CLI does not have.
        assert!(
            err.hint
                .as_deref()
                .is_some_and(|h| h.contains("describe --schema Cond")),
            "{:?}",
            err.hint
        );
        assert!(check_rule_conditions(&[Cond::Ext(vec![".pdf".into()])]).is_ok());
    }

    #[test]
    fn inbox_alias_is_case_insensitive() {
        assert!(is_inbox_alias("inbox"));
        assert!(is_inbox_alias(" INBOX "));
        assert!(is_inbox_alias("Inbox"));
        assert!(!is_inbox_alias("inbox2"));
        assert!(!is_inbox_alias("桌面"));
    }

    #[test]
    fn settings_patch_sets_a_nested_bool() {
        let current = Settings::default();
        assert!(current.peek.enabled);
        let patched = patch_settings_path(&current, "peek.enabled", json!(false)).unwrap();
        assert!(!patched.peek.enabled);
        // Everything else untouched.
        assert_eq!(patched.peek.dim, current.peek.dim);
        assert_eq!(patched.icon_size, current.icon_size);
    }

    #[test]
    fn settings_patch_rejects_unknown_keys_with_the_valid_ones() {
        let err = patch_settings_path(&Settings::default(), "peek.nope", json!(1)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidPath);
        let allowed = err.details.unwrap()["allowed"].clone();
        assert!(
            allowed.as_array().unwrap().contains(&json!("enabled")),
            "{allowed}"
        );
        assert!(err.hint.unwrap().contains("peek"));

        let err = patch_settings_path(&Settings::default(), "nope", json!(1)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidPath);
        assert!(err.hint.unwrap().starts_with("Top-level keys"));
    }

    #[test]
    fn settings_patch_rejects_wrong_types_and_ranges() {
        let err =
            patch_settings_path(&Settings::default(), "peek.enabled", json!("yes")).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(
            err.details.unwrap()["expected"]
                .as_str()
                .unwrap()
                .contains("bool")
        );

        let err = patch_settings_path(&Settings::default(), "iconSize", json!(50)).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert_eq!(err.details.unwrap()["expected"], json!([32, 48, 64, 96]));

        // Numbers the app would clamp: the ranges it clamps to.
        for (path, value) in [
            ("snapping.gapPx", json!(1000)),
            ("snapping.gapPx", json!(-3)),
            ("icons.tintStrength", json!(5)),
            ("icons.tintStrength", json!(-1)),
        ] {
            let err = patch_settings_path(&Settings::default(), path, value).unwrap_err();
            assert_eq!(err.code, ErrorCode::ValidationFailed, "{path}");
        }
        let patched = patch_settings_path(&Settings::default(), "snapping.gapPx", json!(64));
        assert_eq!(patched.unwrap().snapping.gap_px, 64);
        // One already stored outside them does not block other paths.
        let mut stored = Settings::default();
        stored.snapping.gap_px = 1000;
        assert!(patch_settings_path(&stored, "peek.dim", json!(false)).is_ok());

        // Enum paths: the serde error names the variants.
        let err = patch_settings_path(&Settings::default(), "theme", json!("neon")).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        assert!(err.message.contains("expected one of"), "{}", err.message);
    }

    #[test]
    fn settings_patch_checks_and_normalizes_the_custom_peek_shortcut() {
        let current = Settings::default();
        let patched =
            patch_settings_path(&current, "peek.customHotkey", json!("ctrl + shift + f")).unwrap();
        assert_eq!(patched.peek.custom_hotkey.as_deref(), Some("Ctrl+Shift+F"));
        let cleared = patch_settings_path(&patched, "peek.customHotkey", json!("")).unwrap();
        assert_eq!(cleared.peek.configured_hotkey(), None);
        let after_edit = patch_settings_path(&cleared, "peek.dim", json!(false)).unwrap();
        assert_eq!(after_edit.peek.configured_hotkey(), None);
        for text in ["Ctrl+Space", "Win+L", "Shift+F", "Ctrl+Alt+Ä", "Ctrl+Alt"] {
            let err = patch_settings_path(&current, "peek.customHotkey", json!(text)).unwrap_err();
            assert_eq!(err.code, ErrorCode::ValidationFailed, "{text}");
            assert!(err.message.contains("cannot be used"), "{}", err.message);
        }
        // Back to the preset; an unusable value already in the file does not block other paths.
        let mut stored = current.clone();
        stored.peek.custom_hotkey = Some("nonsense".into());
        let patched = patch_settings_path(&stored, "peek.dim", json!(false)).unwrap();
        assert_eq!(patched.peek.custom_hotkey.as_deref(), Some("nonsense"));
        let patched = patch_settings_path(&stored, "peek.customHotkey", json!(null)).unwrap();
        assert_eq!(patched.peek.custom_hotkey, None);
        let mut custom = current.clone();
        custom.peek.custom_hotkey = Some("Ctrl+Shift+F".into());
        let patched = patch_settings_path(&custom, "peek.hotkey", json!("ctrlAltSpace")).unwrap();
        assert_eq!(patched.peek.custom_hotkey, None);
    }

    #[test]
    fn settings_patch_replaces_the_whole_object() {
        let wanted = Settings {
            icon_size: 64,
            peek: pecofence_core::PeekSettings {
                dim: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let value = serde_json::to_value(&wanted).unwrap();
        let patched = patch_settings_path(&Settings::default(), "", value).unwrap();
        assert_eq!(patched, wanted);

        let err = patch_settings_path(&Settings::default(), "", json!(true)).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
        let err = patch_settings_path(&Settings::default(), "", json!({})).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn fence_props_are_validated() {
        let err = parse_fence_prop("nope", &json!(1)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        let allowed = err.details.unwrap()["allowed"].clone();
        for p in [
            "title",
            "iconSize",
            "layout",
            "labelLines",
            "titleOnHover",
            "portalTitleIcon",
        ] {
            assert!(allowed.as_array().unwrap().contains(&json!(p)), "{allowed}");
        }

        let err = parse_fence_prop("iconSize", &json!(50)).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        assert_eq!(
            err.details.unwrap()["allowed"],
            json!(["32", "48", "64", "96"])
        );
        assert_eq!(
            parse_fence_prop("iconSize", &json!(64)).unwrap(),
            FenceProp::IconSize(64)
        );

        assert_eq!(
            parse_fence_prop("layout", &json!("list")).unwrap(),
            FenceProp::Layout(ViewLayout::List)
        );
        assert_eq!(
            parse_fence_prop("tint", &json!("#ABCDEF")).unwrap(),
            FenceProp::Tint(Some([0xAB, 0xCD, 0xEF]))
        );
        assert_eq!(
            parse_fence_prop("tint", &serde_json::Value::Null).unwrap(),
            FenceProp::Tint(None)
        );
        let err = parse_fence_prop("tint", &json!("red")).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidValue);
        // Issue #40: a tab's own bar colour, a title-row-only tint, an 18 DIP title.
        assert_eq!(
            parse_fence_prop("tabColor", &json!("#E74856")).unwrap(),
            FenceProp::TabColor(Some([0xE7, 0x48, 0x56]))
        );
        assert_eq!(
            parse_fence_prop("tabColor", &serde_json::Value::Null).unwrap(),
            FenceProp::TabColor(None)
        );
        assert_eq!(
            parse_fence_prop("tintTitleOnly", &json!(true)).unwrap(),
            FenceProp::TintTitleOnly(true)
        );
        assert_eq!(
            parse_fence_prop("titleSize", &json!("extraLarge")).unwrap(),
            FenceProp::TitleSize(Some(pecofence_core::TitleSize::ExtraLarge))
        );
        assert_eq!(
            parse_fence_prop("hideWhenEmpty", &json!(true)).unwrap(),
            FenceProp::HideWhenEmpty(true)
        );
        assert_eq!(
            parse_fence_prop("opacity", &json!("transparent")).unwrap(),
            FenceProp::Opacity(Some(0.0))
        );
        assert_eq!(
            parse_fence_prop("opacity", &json!("default")).unwrap(),
            FenceProp::Opacity(None)
        );
        for (value, on) in [
            ("default", None),
            ("hover", Some(true)),
            ("always", Some(false)),
        ] {
            assert_eq!(
                parse_fence_prop("titleOnHover", &json!(value)).unwrap(),
                FenceProp::TitleOnHover(on)
            );
        }
        assert_eq!(
            parse_fence_prop("titleOnHover", &json!(true))
                .unwrap_err()
                .details
                .unwrap()["allowed"],
            json!(["default", "hover", "always"])
        );
        assert_eq!(
            parse_fence_prop("labelLines", &json!(4)).unwrap_err().code,
            ErrorCode::InvalidValue
        );
        assert_eq!(
            parse_fence_prop("locked", &json!("true")).unwrap_err().code,
            ErrorCode::InvalidValue
        );
        assert_eq!(
            parse_fence_prop("title", &json!("  ")).unwrap_err().code,
            ErrorCode::InvalidValue
        );
    }

    fn snap(name: &str, ts: i64) -> Snapshot {
        Snapshot {
            automatic: false,
            id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            ts,
            layouts: Vec::new(),
        }
    }

    fn auto(name: &str, ts: i64) -> Snapshot {
        Snapshot { automatic: true, ..snap(name, ts) }
    }

    fn layout(devices: &[&str], fences: usize) -> pecofence_core::Layout {
        let geometry = pecofence_core::NormGeometry {
            monitor: devices[0].to_string(),
            x: 0.0,
            y: 0.0,
            w: 300.0,
            h: 200.0,
            work_w: 1920.0,
            work_h: 1032.0,
            anchor: pecofence_core::Anchor::LeftTop,
        };
        pecofence_core::Layout {
            shown: 0,
            fingerprint: devices
                .iter()
                .map(|d| pecofence_core::MonitorIdentity {
                    gdi_name: String::new(),
                    screen_px: [0, 0],
                    device_path: d.to_string(),
                    work_dip: [1920.0, 1032.0],
                    dpi: 96,
                })
                .collect(),
            fences: (0..fences)
                .map(|i| {
                    pecofence_core::Fence::new(
                        &format!("f{i}"),
                        pecofence_core::FenceKind::Virtual,
                        geometry.clone(),
                    )
                })
                .collect(),
        }
    }

    #[test]
    fn adjusted_ignores_the_one_pixel_dip_round_trip() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        assert_eq!(
            adjusted(r(10, 10, 300, 200), r(11, 9, 301, 199), "clamped"),
            None
        );
        let a = adjusted(r(2250, 40, 1360, 517), r(2250, 40, 1360, 458), "cellSnap").unwrap();
        assert_eq!(
            (a.applied.h, a.requested.h, a.reason.as_str()),
            (458, 517, "cellSnap")
        );
    }

    #[test]
    fn snapshot_counts_the_fences_a_restore_shows() {
        // One layout per monitor combination seen: the old sum (6 here) read like 3x the fences.
        let mut s = snap("before-cleanup", 1);
        s.layouts = vec![
            layout(&["\\\\.\\DISPLAY1"], 2),
            layout(&["\\\\.\\DISPLAY1", "\\\\.\\DISPLAY2"], 3),
            layout(&["\\\\.\\DISPLAY2"], 1),
        ];
        let at = |device: &str| work(device, 0, 0, 1920, 1032, 96);
        let elsewhere = [at("\\\\.\\DISPLAY9")];
        // Every monitor set shows the same fences, as the layout shown last has them.
        s.layouts[1].shown = 4;
        s.layouts[2].shown = 2;
        assert_eq!(snapshot_dto(&s, &elsewhere).fence_count, 3);
        // Snapshots from 0.1.3 kept fences per set: those of the current monitors' layout.
        for l in &mut s.layouts {
            l.shown = 0;
        }
        let now = [at("\\\\.\\DISPLAY2"), at("\\\\.\\DISPLAY1")];
        assert_eq!(snapshot_dto(&s, &now).fence_count, 3);
        // No layout for these monitors: a restore would start from the first one.
        assert_eq!(snapshot_dto(&s, &elsewhere).fence_count, 2);
        assert_eq!(snapshot_dto(&snap("x", 2), &now).fence_count, 0);
    }

    #[test]
    fn auto_snapshots_rotate_and_leave_user_snapshots_alone() {
        let mut list = vec![
            snap("mine", 1),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}a"), 2),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}b"), 3),
            snap("yours", 4),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}c"), 5),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}d"), 6),
        ];
        let oldest_auto = list[1].id;
        let evicted = prune_auto_snapshots(&mut list, 3, None);
        assert_eq!(evicted, vec![oldest_auto]);
        let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            ["mine", "auto-cli-b", "yours", "auto-cli-c", "auto-cli-d"]
        );
        assert!(prune_auto_snapshots(&mut list, 3, None).is_empty());
    }

    #[test]
    fn restoring_the_oldest_auto_snapshot_keeps_it() {
        // Three auto snapshots and a restore of the oldest: the slot for the restore's own
        // backup must evict the next oldest, not the snapshot being restored.
        let mut list = vec![
            snap("base", 1),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}a"), 2),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}b"), 3),
            auto(&format!("{AUTO_SNAPSHOT_PREFIX}c"), 4),
        ];
        let (oldest, next) = (list[1].id, list[2].id);
        assert!(auto_snapshot_slot(&mut list, Some(oldest)));
        assert!(
            list.iter().any(|s| s.id == oldest),
            "restore target evicted"
        );
        assert!(list.iter().all(|s| s.id != next));
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn auto_snapshot_makes_room_by_pruning_its_own_kind_only() {
        // Even below the rotation quota, a full list can reuse an automatic slot.
        let mut list: Vec<Snapshot> = (0..MAX_SNAPSHOTS - 2)
            .map(|i| snap(&format!("mine {i}"), i as i64))
            .collect();
        list.push(auto(&format!("{AUTO_SNAPSHOT_PREFIX}a"), 100));
        list.push(auto(&format!("{AUTO_SNAPSHOT_PREFIX}b"), 101));
        let before: Vec<uuid::Uuid> = list.iter().map(|s| s.id).collect();
        assert!(auto_snapshot_slot(&mut list, None));
        let after: Vec<uuid::Uuid> = list.iter().map(|s| s.id).collect();
        assert_eq!(after.len(), before.len() - 1);
        assert!(before[..MAX_SNAPSHOTS-2].iter().all(|id| after.contains(id)));

        // Three auto snapshots in a full list: the oldest goes, a slot opens, every user
        // snapshot survives.
        let mut list: Vec<Snapshot> = (0..MAX_SNAPSHOTS - 3)
            .map(|i| snap(&format!("mine {i}"), i as i64))
            .collect();
        let users: Vec<uuid::Uuid> = list.iter().map(|s| s.id).collect();
        list.push(auto(&format!("{AUTO_SNAPSHOT_PREFIX}a"), 100));
        let oldest_auto = list.last().unwrap().id;
        list.push(auto(&format!("{AUTO_SNAPSHOT_PREFIX}b"), 101));
        list.push(auto(&format!("{AUTO_SNAPSHOT_PREFIX}c"), 102));
        assert!(auto_snapshot_slot(&mut list, None));
        assert_eq!(list.len(), MAX_SNAPSHOTS - 1);
        assert!(list.iter().all(|s| s.id != oldest_auto));
        assert!(users.iter().all(|u| list.iter().any(|s| s.id == *u)));

        // Full list of user snapshots only: refused, untouched.
        let mut list: Vec<Snapshot> = (0..MAX_SNAPSHOTS)
            .map(|i| snap(&format!("mine {i}"), i as i64))
            .collect();
        let before: Vec<uuid::Uuid> = list.iter().map(|s| s.id).collect();
        assert!(!auto_snapshot_slot(&mut list, None));
        let after: Vec<uuid::Uuid> = list.iter().map(|s| s.id).collect();
        assert_eq!(after, before);

        // Plenty of room: nothing pruned beyond the rotation, slot granted.
        let mut list = vec![snap("mine", 1)];
        assert!(auto_snapshot_slot(&mut list, None));
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn page_auto_snapshots_make_room_from_automatic_ones_only() {
        use super::super::settings::auto_snapshot_room;
        let before_restore = pecofence_core::i18n::text("恢复快照前");
        // Not full: nothing goes.
        let mut list = vec![snap("home", 1), auto(before_restore, 2)];
        assert!(auto_snapshot_room(&mut list, None));
        assert_eq!(list.len(), 2);

        // Full: the oldest automatic one goes (not the restore target), never the user's.
        let mut list: Vec<Snapshot> = vec![snap("home", 0), auto(before_restore, 1)];
        let target = list[1].id;
        list.push(auto(before_restore, 2));
        let next = list[2].id;
        list.extend((3..MAX_SNAPSHOTS).map(|i| snap(&format!("mine {i}"), i as i64)));
        assert_eq!(list.len(), MAX_SNAPSHOTS);
        assert!(auto_snapshot_room(&mut list, Some(target)));
        assert_eq!(list.len(), MAX_SNAPSHOTS - 1);
        assert!(list.iter().all(|s| s.id != next));
        assert!(list.iter().any(|s| s.id == target));
        assert_eq!(list[0].name, "home");

        // Full of the user's own: refused, untouched.
        let mut list: Vec<Snapshot> = (0..MAX_SNAPSHOTS)
            .map(|i| snap(&format!("mine {i}"), i as i64))
            .collect();
        list[0].name = before_restore.into();
        list[1].name = "auto-cli-mine".into();
        assert!(!auto_snapshot_room(&mut list, None));
        assert!(!auto_snapshot_slot(&mut list, None));
        assert_eq!(list.len(), MAX_SNAPSHOTS);
    }
}

#[test]
fn transparency_drafts_override_then_return_to_saved_values() {
    let id = uuid::Uuid::new_v4();
    let other = uuid::Uuid::new_v4();
    let mut draft = super::settings::TransparencyPreview::default();
    assert_eq!(draft.effective(id, None, 100), 100);
    draft.global = Some(80);
    assert_eq!(draft.effective(id, None, 100), 80);
    assert_eq!(draft.effective(id, Some(50), 100), 50);
    draft.fences.insert(id, Some(0));
    assert_eq!(draft.effective(id, Some(50), 100), 0);
    assert_eq!(draft.effective(other, None, 100), 80);
    draft.fences.insert(id, None);
    assert_eq!(draft.effective(id, Some(50), 100), 80);
    draft = Default::default();
    assert_eq!(draft.effective(id, Some(50), 100), 50);
    assert_eq!(draft.effective(other, None, 100), 100);
}

#[test]
fn background_transparency_uses_the_same_validated_cli_and_page_property() {
    use super::fence_options::{FenceProp, parse_fence_prop};
    use serde_json::json;
    for value in [0, 50, 80, 100] {
        assert_eq!(
            parse_fence_prop("backgroundTransparency", &json!(value)).unwrap(),
            FenceProp::BackgroundTransparency(Some(value))
        );
        assert_eq!(
            super::ipc::patch_settings_path(
                &pecofence_core::Settings::default(),
                "backgroundTransparency",
                json!(value)
            )
            .unwrap()
            .background_transparency,
            value
        );
    }
    assert_eq!(
        parse_fence_prop("backgroundTransparency", &json!(null)).unwrap(),
        FenceProp::BackgroundTransparency(None)
    );
    for value in [json!(-1), json!(101), json!(50.5), json!("80")] {
        assert!(parse_fence_prop("backgroundTransparency", &value).is_err());
        assert!(
            super::ipc::patch_settings_path(
                &pecofence_core::Settings::default(),
                "backgroundTransparency",
                value
            )
            .is_err()
        );
    }
}

#[test]
fn cleardesk_glass_c_maps_to_light_material() {
    for mode in [
        pecofence_render::ThemeMode::Dark,
        pecofence_render::ThemeMode::Light,
    ] {
        let theme = super::visuals::theme_for(mode, None);
        assert!(theme.text_halo);
        let shadow = super::visuals::shadow_style_for(&theme);
        assert!(shadow.opacity > 0.0 && shadow.opacity <= 0.2);
        assert!(shadow.sigma <= 12.0);
    }
}
