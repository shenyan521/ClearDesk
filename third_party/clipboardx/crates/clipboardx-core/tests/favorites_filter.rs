use std::fs;

use clipboardx_core::ClipboardService;
use clipboardx_model::{AppConfig, CapturedClipboardEvent, ClipboardPayload, FilterTab};
use clipboardx_storage::{BlobStore, HistoryStore};
use zeroize::Zeroizing;

fn make_service(
    name: &str,
) -> Result<(std::path::PathBuf, ClipboardService), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "clipboardx_favorites_test_{}_{name}",
        std::process::id()
    ));
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;

    let key_hex = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
    let blobs = BlobStore::new(dir.join("blobs"), Zeroizing::new([0x22; 32]))?;
    let store = HistoryStore::open(&dir.join("history.db"), key_hex, blobs)?;
    Ok((dir, ClipboardService::new(store)))
}

#[test]
fn all_tab_hides_favorites_by_default_while_search_types_and_groups_include_them()
-> Result<(), Box<dyn std::error::Error>> {
    let (dir, svc) = make_service("filter_rules")?;
    let cfg = AppConfig::default();

    let Some(fav_old_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "favorite-snippet-alpha".to_owned(),
            },
            source_app_name: Some("Notes".to_owned()),
            source_app_id: None,
            captured_at_ms: 1_000,
        },
        &cfg,
    )?
    else {
        return Err("expected fav_old_id to be inserted".into());
    };
    svc.toggle_pin(fav_old_id)?;

    let Some(normal_mid_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "regular-entry-beta".to_owned(),
            },
            source_app_name: Some("Editor".to_owned()),
            source_app_id: None,
            captured_at_ms: 2_000,
        },
        &cfg,
    )?
    else {
        return Err("expected normal_mid_id to be inserted".into());
    };

    let Some(normal_new_id) = svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: "regular-snippet-gamma".to_owned(),
            },
            source_app_name: Some("Terminal".to_owned()),
            source_app_id: None,
            captured_at_ms: 3_000,
        },
        &cfg,
    )?
    else {
        return Err("expected normal_new_id to be inserted".into());
    };

    // 1. Default "All" with `hide_favorites_in_all = true` hides favorited items.
    let all_default = svc.query_summaries(FilterTab::All, None, "", true, 20)?;
    let all_ids: Vec<_> = all_default.iter().map(|it| it.id).collect();
    assert_eq!(all_ids, vec![normal_new_id, normal_mid_id]);

    // 1b. When `hide_favorites_in_all = false`, favorites appear in "All" chronologically.
    let all_with_fav = svc.query_summaries(FilterTab::All, None, "", false, 20)?;
    let all_with_fav_ids: Vec<_> = all_with_fav.iter().map(|it| it.id).collect();
    assert_eq!(
        all_with_fav_ids,
        vec![normal_new_id, normal_mid_id, fav_old_id]
    );

    // 2. "Favorites" shows only favorited items.
    let favorites_only = svc.query_summaries(FilterTab::Favorites, None, "", true, 20)?;
    let fav_ids: Vec<_> = favorites_only.iter().map(|it| it.id).collect();
    assert_eq!(fav_ids, vec![fav_old_id]);

    // 3. Searching under "All" (free text, regex, or app filter) still recalls favorited items.
    let search_text = svc.query_summaries(FilterTab::All, None, "snippet", true, 20)?;
    assert!(search_text.iter().any(|it| it.id == fav_old_id));
    assert!(search_text.iter().any(|it| it.id == normal_new_id));

    let search_regex = svc.query_summaries(FilterTab::All, None, "/alpha/", true, 20)?;
    assert_eq!(search_regex.len(), 1);
    assert_eq!(search_regex[0].id, fav_old_id);

    let search_app = svc.query_summaries(FilterTab::All, None, "app:notes", true, 20)?;
    assert_eq!(search_app.len(), 1);
    assert_eq!(search_app[0].id, fav_old_id);

    // 4. Other category tabs include favorites in pure reverse-chronological order (not pinned to top).
    let text_tab = svc.query_summaries(FilterTab::Text, None, "", true, 20)?;
    let text_ids: Vec<_> = text_tab.iter().map(|it| it.id).collect();
    assert_eq!(text_ids, vec![normal_new_id, normal_mid_id, fav_old_id]);

    // 5. Custom groups include favorites in chronological order even when active tab is "All".
    let group_id = svc.create_group("Work")?;
    svc.assign_group(fav_old_id, Some(group_id))?;
    svc.assign_group(normal_mid_id, Some(group_id))?;
    let group_items = svc.query_summaries(FilterTab::All, Some(group_id), "", true, 20)?;
    let group_ids: Vec<_> = group_items.iter().map(|it| it.id).collect();
    assert_eq!(group_ids, vec![normal_mid_id, fav_old_id]);

    // 6. Unfavoriting restores the item to "All" and removes it from "Favorites".
    assert!(!svc.toggle_pin(fav_old_id)?);
    let all_after_unfav = svc.query_summaries(FilterTab::All, None, "", true, 20)?;
    assert_eq!(all_after_unfav.len(), 3);
    assert!(
        svc.query_summaries(FilterTab::Favorites, None, "", true, 20)?
            .is_empty()
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn nested_favorite_folders_support_hierarchy_rename_move_subtree_query_and_safe_delete()
-> Result<(), Box<dyn std::error::Error>> {
    let (dir, svc) = make_service("nested_folders")?;
    let cfg = AppConfig::default();

    // Create nested tree: Work / Templates, Work / Code, Personal / Templates (same leaf name!).
    let work_id = svc.create_group_in("Work", None)?;
    let personal_id = svc.create_group_in("Personal", None)?;
    let work_tpl_id = svc.create_group_in("Templates", Some(work_id))?;
    let root_templates = svc.create_group("Templates")?;
    let work_code_id = svc.create_group_in("Code", Some(work_id))?;
    let personal_tpl_id = svc.create_group_in("Templates", Some(personal_id))?;
    assert_ne!(work_tpl_id, personal_tpl_id);

    // Same-name sibling creation is idempotent and returns existing ID.
    assert_eq!(
        svc.create_group_in("templates", Some(work_id))?,
        work_tpl_id
    );

    // Ingest and favorite items into nested folders.
    let item_code = svc
        .ingest_event(
            CapturedClipboardEvent {
                payload: ClipboardPayload::Text {
                    plain: "docker compose up -d".to_owned(),
                },
                source_app_name: Some("Terminal".to_owned()),
                source_app_id: None,
                captured_at_ms: 1_000,
            },
            &cfg,
        )?
        .ok_or("missing item_code")?;
    let item_tpl = svc
        .ingest_event(
            CapturedClipboardEvent {
                payload: ClipboardPayload::Text {
                    plain: "Hello, thanks for reaching out".to_owned(),
                },
                source_app_name: Some("Mail".to_owned()),
                source_app_id: None,
                captured_at_ms: 2_000,
            },
            &cfg,
        )?
        .ok_or("missing item_tpl")?;
    svc.set_pin_and_group(item_code, true, Some(work_code_id))?;
    svc.set_pin_and_group(item_tpl, true, Some(work_tpl_id))?;

    // Querying parent folder `Work` returns items from its entire nested subtree.
    let work_subtree = svc.query_summaries(FilterTab::Favorites, Some(work_id), "", true, 20)?;
    let work_ids: Vec<_> = work_subtree.iter().map(|it| it.id).collect();
    assert_eq!(work_ids, vec![item_tpl, item_code]);

    // Rename folder and format full path.
    svc.rename_group(work_code_id, "DevOps")?;
    let groups = svc.list_groups()?;
    assert_eq!(
        clipboardx_model::format_group_path(&groups, work_code_id).as_deref(),
        Some("Work / DevOps")
    );

    // Moving a folder into itself or into a descendant must be rejected.
    assert!(svc.move_group(work_id, Some(work_id)).is_err());
    assert!(svc.move_group(work_id, Some(work_code_id)).is_err());

    // Moving `DevOps` under `Personal` succeeds and updates its path.
    svc.move_group(work_code_id, Some(personal_id))?;
    let groups_after_move = svc.list_groups()?;
    assert_eq!(
        clipboardx_model::format_group_path(&groups_after_move, work_code_id).as_deref(),
        Some("Personal / DevOps")
    );

    // Deleting `Work` deletes `Work` and its child `Templates`, while safely moving `item_tpl`
    // up to root (`group_id = None`) without losing its favorite (`is_pinned`) state.
    svc.delete_group(work_id)?;
    let tpl_after_del = svc.get_item(item_tpl)?;
    assert!(tpl_after_del.summary.is_pinned);
    assert_eq!(tpl_after_del.summary.group_id, None);
    let remaining_groups = svc.list_groups()?;
    assert!(remaining_groups.iter().any(|g| g.id == root_templates));
    assert!(
        !remaining_groups
            .iter()
            .any(|g| g.id == work_id || g.id == work_tpl_id)
    );

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn older_favorites_are_available_to_the_folder_view() -> Result<(), Box<dyn std::error::Error>> {
    let (dir, svc) = make_service("older_favorites")?;
    let cfg = AppConfig::default();
    let folder = svc.create_group("Old favorites")?;
    let mut oldest = None;
    for i in 0..=1200 {
        let id = svc
            .ingest_event(
                CapturedClipboardEvent {
                    payload: ClipboardPayload::Text {
                        plain: format!("test favorite {i}"),
                    },
                    source_app_name: Some(if i == 0 { "Old editor" } else { "New editor" }.into()),
                    source_app_id: None,
                    captured_at_ms: 1000 + i,
                },
                &cfg,
            )?
            .expect("insert favorite");
        svc.toggle_pin(id)?;
        if i == 0 {
            oldest = Some(id);
            svc.assign_group(id, Some(folder))?;
        }
    }
    let clips = svc.query_summaries(FilterTab::Favorites, None, "", true, i32::MAX as usize)?;
    assert_eq!(clips.len(), 1201);
    assert!(
        clips
            .iter()
            .any(|c| Some(c.id) == oldest && c.group_id == Some(folder))
    );
    let matched = svc.query_summaries(
        FilterTab::Favorites,
        None,
        "/favorite 0$/",
        true,
        i32::MAX as usize,
    )?;
    assert_eq!(matched.len(), 1);
    assert_eq!(Some(matched[0].id), oldest);
    drop(svc);
    fs::remove_dir_all(dir)?;
    Ok(())
}
