use clipboardx_core::{CbxArchive, ClipboardService};
use clipboardx_model::{AppConfig, CapturedClipboardEvent, ClipboardPayload, FilterTab};
use clipboardx_storage::{BlobStore, HistoryStore};
use std::fs;
use zeroize::Zeroizing;

fn temp_dir(name: &str) -> Result<std::path::PathBuf, std::io::Error> {
    let dir = std::env::temp_dir().join(format!(
        "clipboardx_archive_test_{}_{name}",
        std::process::id()
    ));
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn plaintext_cbx_roundtrip_preserves_history_favorites_and_nested_groups() {
    let dir = match temp_dir("roundtrip") {
        Ok(d) => d,
        Err(err) => panic!("temp dir failed: {err}"),
    };
    let src_dir = dir.join("src");
    let dst_dir = dir.join("dst");
    let cbx_path = dir.join("backup.cbx");

    let key_hex = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20";
    let src_blobs = match BlobStore::new(src_dir.join("blobs"), Zeroizing::new([0x22; 32])) {
        Ok(b) => b,
        Err(err) => panic!("src blobs: {err}"),
    };
    let src_history = match HistoryStore::open(&src_dir.join("history.db"), key_hex, src_blobs) {
        Ok(h) => h,
        Err(err) => panic!("src history: {err}"),
    };
    let src_svc = ClipboardService::new(src_history.clone());

    let root_gid = match src_svc.create_group("DesignTokens") {
        Ok(id) => id,
        Err(err) => panic!("create_group: {err}"),
    };
    let gid = match src_svc.create_group_in("Brand", Some(root_gid)) {
        Ok(id) => id,
        Err(err) => panic!("create_group_in: {err}"),
    };
    let mut sibling = src_history
        .list_groups()
        .unwrap()
        .into_iter()
        .find(|g| g.id == gid)
        .unwrap();
    sibling.name = "brand".into();
    sibling.color = Some("red".into());
    sibling.sort_order = 7;
    assert!(
        src_history
            .import_group(&sibling, Some(root_gid))
            .unwrap()
            .1
    );
    let cfg = AppConfig::default();
    let clip_secret = "SecretArchiveContent#9988";
    let clip_id = match src_svc.ingest_event(
        CapturedClipboardEvent {
            payload: ClipboardPayload::Text {
                plain: clip_secret.to_owned(),
            },
            source_app_name: Some("Editor".to_owned()),
            source_app_id: None,
            captured_at_ms: 123_456,
        },
        &cfg,
    ) {
        Ok(Some(id)) => id,
        other => panic!("ingest failed: {other:?}"),
    };
    assert!(src_svc.toggle_pin(clip_id).is_ok());
    assert!(src_svc.update_alias(clip_id, "Brand Color").is_ok());
    assert!(src_svc.assign_group(clip_id, Some(gid)).is_ok());

    let export_stats = CbxArchive::export_to_path(&cbx_path, &src_history).unwrap();
    assert_eq!(export_stats.history_exported, 1);
    assert_eq!(export_stats.groups_exported, 3);
    // Target store setup.
    let dst_blobs = match BlobStore::new(dst_dir.join("blobs"), Zeroizing::new([0x33; 32])) {
        Ok(b) => b,
        Err(err) => panic!("dst blobs: {err}"),
    };
    let dst_history = match HistoryStore::open(&dst_dir.join("history.db"), key_hex, dst_blobs) {
        Ok(h) => h,
        Err(err) => panic!("dst history: {err}"),
    };
    let import_stats = CbxArchive::import_from_path(&cbx_path, &dst_history).unwrap();
    assert_eq!(import_stats.history_imported, 1);
    assert_eq!(import_stats.groups_created, 3);

    let dst_svc = ClipboardService::new(dst_history.clone());
    let imported_items = match dst_svc.query_summaries(FilterTab::Favorites, None, "", true, 10) {
        Ok(v) => v,
        Err(err) => panic!("query favorites: {err}"),
    };
    assert_eq!(imported_items.len(), 1);
    assert_eq!(imported_items[0].alias, "Brand Color");
    let restored_gid = imported_items[0].group_id.expect("restored group_id");
    let restored_groups = dst_svc.list_groups().expect("list restored groups");
    let sibling = restored_groups.iter().find(|g| g.name == "brand").unwrap();
    assert_ne!(sibling.id, restored_gid);
    assert_eq!(sibling.color.as_deref(), Some("red"));
    assert_eq!(sibling.sort_order, 7);
    assert_eq!(
        clipboardx_model::format_group_path(&restored_groups, restored_gid).as_deref(),
        Some("DesignTokens / Brand")
    );

    // Re-importing the same package skips duplicates cleanly.
    let second_import = CbxArchive::import_from_path(&cbx_path, &dst_history).unwrap();
    assert_eq!(second_import.history_imported, 0);
    assert_eq!(second_import.groups_created, 0);
    assert_eq!(second_import.history_skipped_duplicates, 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn backup_rejects_missing_attachments_without_replacing_previous_file()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::Cursor;

    let dir = temp_dir("missing_attachment")?;
    let blobs = BlobStore::new(dir.join("blobs"), Zeroizing::new([0x22; 32]))?;
    let history = HistoryStore::open(&dir.join("history.db"), &"11".repeat(32), blobs)?;
    let svc = ClipboardService::new(history.clone());
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(2, 2).write_to(&mut png, image::ImageFormat::Png)?;
    let id = svc
        .ingest_event(
            CapturedClipboardEvent {
                payload: ClipboardPayload::Image {
                    png_bytes: png.into_inner(),
                    width: 2,
                    height: 2,
                },
                source_app_name: None,
                source_app_id: None,
                captured_at_ms: 1000,
            },
            &AppConfig::default(),
        )?
        .expect("insert image");
    let path = dir.join("backup.cbx");
    assert!(CbxArchive::export_to_path(&path, &history)?.blobs_exported > 0);
    let previous = fs::read(&path)?;
    history
        .blobs()
        .remove_if_exists(svc.get_item(id)?.blob_ref.as_deref().expect("image blob"))?;
    assert!(CbxArchive::export_to_path(&path, &history).is_err());
    assert_eq!(fs::read(&path)?, previous);
    drop(svc);
    drop(history);
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn legacy_encrypted_backup_is_rejected_before_import() -> Result<(), Box<dyn std::error::Error>> {
    use clipboardx_model::{ArchiveError, ClipboardXError};
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    let dir = temp_dir("legacy_encrypted")?;
    let path = dir.join("legacy.cbx");
    let mut zip = ZipWriter::new(fs::File::create(&path)?);
    zip.start_file("manifest.json", SimpleFileOptions::default())?;
    zip.write_all(br#"{"format_version":1,"encrypted":true,"created_at_ms":0,"history_count":1,"group_count":1,"vault_count":1}"#)?;
    zip.start_file("payload.enc", SimpleFileOptions::default())?;
    zip.write_all(b"synthetic encrypted payload")?;
    drop(zip.finish()?);
    let blobs = BlobStore::new(dir.join("blobs"), Zeroizing::new([0x22; 32]))?;
    let history = HistoryStore::open(&dir.join("history.db"), &"11".repeat(32), blobs)?;
    assert!(matches!(
        CbxArchive::import_from_path(&path, &history),
        Err(ClipboardXError::Archive(
            ArchiveError::LegacyProtectedBackup
        ))
    ));
    assert_eq!(history.total_count()?, 0);
    assert!(history.list_groups()?.is_empty());
    drop(history);
    fs::remove_dir_all(dir)?;
    Ok(())
}
