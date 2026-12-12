use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clipboardx_model::{ArchiveError, ClipItem, ClipboardXError, Group, GroupId};
use clipboardx_storage::HistoryStore;
use clipboardx_storage::db::NewClipRecord;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::pinyin_index::build_pinyin_index;
const MAX_ARCHIVE_ENTRIES: usize = 2;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// Summary counts returned after exporting a `.cbx` migration package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CbxExportStats {
    pub history_exported: usize,
    pub groups_exported: usize,
    pub blobs_exported: usize,
}

/// Summary counts returned after importing a `.cbx` migration package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CbxImportStats {
    pub history_imported: usize,
    pub history_skipped_duplicates: usize,
    pub groups_created: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CbxManifest {
    format_version: u8,
    created_at_ms: i64,
    encrypted: bool,
    history_count: usize,
    group_count: usize,
    vault_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CbxBundle {
    groups: Vec<Group>,
    history_items: Vec<ClipItem>,
    // Keep the v1 wire field so that old versions can still read new plain backups.
    vault_entries: Vec<()>,
    blobs_raw: BTreeMap<String, Vec<u8>>,
}

impl Drop for CbxBundle {
    fn drop(&mut self) {
        for group in &mut self.groups {
            group.name.zeroize();
        }
        for item in &mut self.history_items {
            item.full_text.zeroize();
            item.payload_inline.zeroize();
            item.summary.preview_text.zeroize();
            item.summary.alias.zeroize();
            item.summary.ocr_text.zeroize();
            item.summary.meta_json.zeroize();
            item.summary.match_snippet.zeroize();
        }
        for blob in self.blobs_raw.values_mut() {
            blob.zeroize();
        }
    }
}

impl ZeroizeOnDrop for CbxBundle {}

struct TemporaryArchive(Option<PathBuf>);

impl TemporaryArchive {
    fn persist(mut self, output_path: &Path) -> Result<(), ArchiveError> {
        if let Some(path) = &self.0 {
            fs::rename(path, output_path)
                .map_err(|err| ArchiveError::Io(format!("commit cbx file failed: {err}")))?;
            self.0 = None;
        }
        Ok(())
    }
}

impl Drop for TemporaryArchive {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Offline plaintext ZIP migration package for clipboard history.
pub struct CbxArchive;

impl CbxArchive {
    /// Exports history, groups, and all referenced attachments.
    pub fn export_to_path(
        output_path: &Path,
        history: &HistoryStore,
    ) -> Result<CbxExportStats, ClipboardXError> {
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| ArchiveError::Io(format!("create backup dir failed: {err}")))?;
        }

        let groups = history.list_groups()?;
        let history_items = history.export_all_items()?;

        let mut blobs_raw = BTreeMap::new();
        for item in &history_items {
            for hash in [item.blob_ref.as_deref(), item.summary.thumb_ref.as_deref()]
                .into_iter()
                .flatten()
            {
                if !blobs_raw.contains_key(hash) {
                    blobs_raw.insert(hash.to_owned(), history.blobs().get_bytes(hash)?);
                }
            }
        }

        let bundle = CbxBundle {
            groups,
            history_items,
            vault_entries: Vec::new(),
            blobs_raw,
        };

        let stats = CbxExportStats {
            history_exported: bundle.history_items.len(),
            groups_exported: bundle.groups.len(),
            blobs_exported: bundle.blobs_raw.len(),
        };

        let bundle_json = Zeroizing::new(serde_json::to_vec(&bundle).map_err(|err| {
            ArchiveError::InvalidFormat(format!("serialize bundle failed: {err}"))
        })?);
        if bundle_json.len() as u64 > MAX_PAYLOAD_BYTES {
            return Err(ArchiveError::PayloadTooLarge.into());
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let manifest = CbxManifest {
            format_version: 1,
            created_at_ms: now_ms,
            encrypted: false,
            history_count: stats.history_exported,
            group_count: stats.groups_exported,
            vault_count: 0,
        };

        let suffix = rand::random::<u64>();
        let tmp_path = output_path.with_extension(format!("{suffix:016x}.cbx.tmp"));
        let file = File::create_new(&tmp_path)
            .map_err(|err| ArchiveError::Io(format!("create cbx archive failed: {err}")))?;
        let temporary = TemporaryArchive(Some(tmp_path));
        {
            let mut zip = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            let manifest_bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|err| ArchiveError::InvalidFormat(format!("serialize manifest: {err}")))?;
            zip.start_file("manifest.json", opts)
                .map_err(|err| ArchiveError::Io(format!("zip manifest start: {err}")))?;
            zip.write_all(&manifest_bytes)
                .map_err(|err| ArchiveError::Io(format!("zip manifest write: {err}")))?;

            zip.start_file("payload.json", opts)
                .map_err(|err| ArchiveError::Io(format!("zip payload start: {err}")))?;
            zip.write_all(&bundle_json)
                .map_err(|err| ArchiveError::Io(format!("zip payload write: {err}")))?;

            zip.finish()
                .map_err(|err| ArchiveError::Io(format!("zip finalize failed: {err}")))?
                .sync_all()
                .map_err(|err| ArchiveError::Io(format!("sync cbx archive failed: {err}")))?;
        }

        temporary.persist(output_path)?;

        Ok(stats)
    }

    /// Imports a plaintext clipboard backup idempotently.
    pub fn import_from_path(
        input_path: &Path,
        history: &HistoryStore,
    ) -> Result<CbxImportStats, ClipboardXError> {
        let file = File::open(input_path)
            .map_err(|err| ArchiveError::Io(format!("open cbx archive failed: {err}")))?;
        let mut zip = ZipArchive::new(file).map_err(|err| {
            ArchiveError::InvalidFormat(format!("read zip container failed: {err}"))
        })?;

        if zip.len() > MAX_ARCHIVE_ENTRIES {
            return Err(ArchiveError::InvalidFormat("too many archive entries".to_owned()).into());
        }
        let manifest_bytes = read_zip_entry(&mut zip, "manifest.json", MAX_MANIFEST_BYTES)?;
        let manifest: CbxManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|err| ArchiveError::InvalidFormat(format!("corrupt manifest: {err}")))?;

        if manifest.format_version != 1 {
            return Err(
                ArchiveError::InvalidFormat("unsupported archive version".to_owned()).into(),
            );
        }
        if manifest.encrypted || manifest.vault_count != 0 {
            return Err(ArchiveError::LegacyProtectedBackup.into());
        }
        let bundle_bytes =
            Zeroizing::new(read_zip_entry(&mut zip, "payload.json", MAX_PAYLOAD_BYTES)?);

        let bundle: CbxBundle = serde_json::from_slice(&bundle_bytes)
            .map_err(|err| ArchiveError::InvalidFormat(format!("corrupt bundle payload: {err}")))?;
        if !bundle.vault_entries.is_empty() {
            return Err(ArchiveError::LegacyProtectedBackup.into());
        }
        // Validate references before writing any restored data.
        for item in &bundle.history_items {
            for hash in [item.blob_ref.as_deref(), item.summary.thumb_ref.as_deref()]
                .into_iter()
                .flatten()
            {
                if !bundle.blobs_raw.contains_key(hash) {
                    return Err(
                        ArchiveError::InvalidFormat(format!("missing attachment: {hash}")).into(),
                    );
                }
            }
        }

        // 1. Recreate nested groups in topological order (parents before children) and map old -> local IDs.
        let mut groups_created = 0usize;
        let mut group_map: HashMap<i64, GroupId> = HashMap::new();
        let mut remaining: Vec<&Group> = bundle.groups.iter().collect();
        while !remaining.is_empty() {
            let mut next_round = Vec::new();
            let mut progressed = false;
            for g in remaining {
                let mapped_parent = match g.parent_id {
                    None => None,
                    Some(pid) => match group_map.get(&pid.0).copied() {
                        Some(local_pid) => Some(local_pid),
                        None => {
                            next_round.push(g);
                            continue;
                        }
                    },
                };
                let (local_gid, created) = history.import_group(g, mapped_parent)?;
                groups_created += usize::from(created);
                group_map.insert(g.id.0, local_gid);
                progressed = true;
            }
            if !progressed {
                // Fallback for orphaned parent references in malformed archives: place at root.
                for g in next_round {
                    let (local_gid, created) = history.import_group(g, None)?;
                    groups_created += usize::from(created);
                    group_map.insert(g.id.0, local_gid);
                }
                break;
            }
            remaining = next_round;
        }

        // 2. Restore decrypted blob payloads into local CAS encrypted BlobStore.
        let mut blob_remap: HashMap<String, String> = HashMap::new();
        for (old_hash, plain_bytes) in &bundle.blobs_raw {
            let new_hash = history.blobs().put_bytes(plain_bytes)?;
            blob_remap.insert(old_hash.clone(), new_hash);
        }

        // 3. Merge history items idempotently by content_hash.
        let mut history_imported = 0usize;
        let mut history_skipped_duplicates = 0usize;
        for item in &bundle.history_items {
            let mapped_group = item
                .summary
                .group_id
                .and_then(|old_gid| group_map.get(&old_gid.0).copied());
            let mapped_blob = item
                .blob_ref
                .as_ref()
                .and_then(|old| blob_remap.get(old).cloned());
            let mapped_thumb = item
                .summary
                .thumb_ref
                .as_ref()
                .and_then(|old| blob_remap.get(old).cloned());

            let rec = NewClipRecord {
                content_hash: item.summary.content_hash.clone(),
                kind: item.summary.kind,
                subtype: item.summary.subtype,
                detected_lang: item.summary.detected_lang.clone(),
                preview_text: item.summary.preview_text.clone(),
                search_text: item.full_text.clone(),
                pinyin_index: build_pinyin_index(&item.full_text),
                payload_inline: item.payload_inline.clone(),
                blob_ref: mapped_blob,
                thumb_ref: mapped_thumb,
                meta_json: item.summary.meta_json.clone(),
                source_app_name: item.summary.source_app_name.clone(),
                source_app_id: None,
                byte_size: item.summary.byte_size,
                timestamp_ms: item.summary.updated_at_ms,
            };

            let inserted = history.import_item_idempotent(
                &rec,
                item.summary.is_pinned,
                mapped_group,
                &item.summary.alias,
                &item.summary.ocr_text,
                item.summary.created_at_ms,
            )?;
            if inserted {
                history_imported += 1;
            } else {
                history_skipped_duplicates += 1;
            }
        }

        Ok(CbxImportStats {
            history_imported,
            history_skipped_duplicates,
            groups_created,
        })
    }
}

fn read_zip_entry(
    zip: &mut ZipArchive<File>,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, ArchiveError> {
    let entry = zip
        .by_name(name)
        .map_err(|err| ArchiveError::InvalidFormat(format!("missing {name}: {err}")))?;
    let too_large = || {
        if name == "payload.json" {
            ArchiveError::PayloadTooLarge
        } else {
            ArchiveError::InvalidFormat(format!("{name} exceeds the archive size limit"))
        }
    };
    if entry.size() > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| ArchiveError::Io(format!("read {name}: {err}")))?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}
