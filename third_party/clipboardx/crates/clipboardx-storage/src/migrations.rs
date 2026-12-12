use clipboardx_model::StorageError;
use rusqlite::Connection;

const HISTORY_SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS groups (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    parent_id   INTEGER REFERENCES groups(id) ON DELETE SET NULL,
    color       TEXT,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS clip_items (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    content_hash     TEXT NOT NULL UNIQUE,
    kind             TEXT NOT NULL,
    detected_subtype TEXT NOT NULL DEFAULT 'plain',
    detected_lang    TEXT,
    preview_text     TEXT NOT NULL,
    search_text      TEXT NOT NULL,
    pinyin_index     TEXT NOT NULL DEFAULT '',
    ocr_text         TEXT NOT NULL DEFAULT '',
    alias            TEXT NOT NULL DEFAULT '',
    payload_inline   TEXT,
    blob_ref         TEXT,
    thumb_ref        TEXT,
    meta_json        TEXT NOT NULL DEFAULT '{}',
    source_app_name  TEXT,
    source_app_id    TEXT,
    is_pinned        INTEGER NOT NULL DEFAULT 0,
    group_id         INTEGER REFERENCES groups(id) ON DELETE SET NULL,
    use_count        INTEGER NOT NULL DEFAULT 1,
    byte_size        INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_items_pinned_updated ON clip_items(is_pinned DESC, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_group_updated  ON clip_items(group_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_kind           ON clip_items(kind, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_source         ON clip_items(source_app_id);

CREATE VIRTUAL TABLE IF NOT EXISTS clip_items_fts USING fts5(
    search_text,
    alias,
    pinyin_index,
    ocr_text,
    source_app_name,
    content='clip_items',
    content_rowid='id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS clip_items_ai AFTER INSERT ON clip_items BEGIN
    INSERT INTO clip_items_fts(rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES (new.id, new.search_text, new.alias, new.pinyin_index, new.ocr_text, COALESCE(new.source_app_name, ''));
END;

CREATE TRIGGER IF NOT EXISTS clip_items_ad AFTER DELETE ON clip_items BEGIN
    INSERT INTO clip_items_fts(clip_items_fts, rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES ('delete', old.id, old.search_text, old.alias, old.pinyin_index, old.ocr_text, COALESCE(old.source_app_name, ''));
END;

CREATE TRIGGER IF NOT EXISTS clip_items_au AFTER UPDATE ON clip_items BEGIN
    INSERT INTO clip_items_fts(clip_items_fts, rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES ('delete', old.id, old.search_text, old.alias, old.pinyin_index, old.ocr_text, COALESCE(old.source_app_name, ''));
    INSERT INTO clip_items_fts(rowid, search_text, alias, pinyin_index, ocr_text, source_app_name)
    VALUES (new.id, new.search_text, new.alias, new.pinyin_index, new.ocr_text, COALESCE(new.source_app_name, ''));
END;
"#;

const HISTORY_GROUPS_V2_INDEXES: &str = r#"
CREATE INDEX IF NOT EXISTS idx_groups_parent_sort ON groups(parent_id, sort_order, id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_groups_sibling_name ON groups(COALESCE(parent_id, 0), name);
INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('version', '2');
"#;

const HISTORY_MIGRATE_V1_TO_V2_GROUPS: &str = r#"
PRAGMA foreign_keys = OFF;
BEGIN TRANSACTION;
CREATE TABLE groups_v2 (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    parent_id   INTEGER REFERENCES groups_v2(id) ON DELETE SET NULL,
    color       TEXT,
    sort_order  INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL
);
INSERT INTO groups_v2 (id, name, parent_id, color, sort_order, created_at)
SELECT id, name, NULL, color, sort_order, created_at FROM groups;
DROP TABLE groups;
ALTER TABLE groups_v2 RENAME TO groups;
CREATE INDEX IF NOT EXISTS idx_groups_parent_sort ON groups(parent_id, sort_order, id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_groups_sibling_name ON groups(COALESCE(parent_id, 0), name);
INSERT OR REPLACE INTO schema_meta(key, value) VALUES ('version', '2');
COMMIT;
PRAGMA foreign_keys = ON;
"#;

/// Applies initial and incremental schema migrations for `history.db`.
pub fn migrate_history_db(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(HISTORY_SCHEMA_V1)
        .map_err(|err| StorageError::Database(format!("history migration failed: {err}")))?;

    let has_parent_id = {
        let mut stmt = conn
            .prepare("PRAGMA table_info(groups)")
            .map_err(|err| StorageError::Database(format!("inspect groups table failed: {err}")))?;
        let mut found = false;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|err| StorageError::Database(format!("read groups table_info failed: {err}")))?;
        for name in rows {
            if name.map_err(|err| StorageError::Database(err.to_string()))? == "parent_id" {
                found = true;
                break;
            }
        }
        found
    };

    if has_parent_id {
        conn.execute_batch(HISTORY_GROUPS_V2_INDEXES)
            .map_err(|err| StorageError::Database(format!("groups v2 index migration failed: {err}")))?;
    } else {
        conn.execute_batch(HISTORY_MIGRATE_V1_TO_V2_GROUPS)
            .map_err(|err| StorageError::Database(format!("groups v1->v2 migration failed: {err}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_v1_groups_table_to_v2_preserving_foreign_keys() {
        let conn = Connection::open_in_memory().expect("in-memory sqlite");
        conn.execute_batch(
            r#"
            PRAGMA foreign_keys = ON;
            CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE groups (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                name        TEXT NOT NULL UNIQUE,
                color       TEXT,
                sort_order  INTEGER NOT NULL DEFAULT 0,
                created_at  INTEGER NOT NULL
            );
            CREATE TABLE clip_items (
                id               INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash     TEXT NOT NULL UNIQUE,
                kind             TEXT NOT NULL,
                detected_subtype TEXT NOT NULL DEFAULT 'plain',
                detected_lang    TEXT,
                preview_text     TEXT NOT NULL,
                search_text      TEXT NOT NULL,
                pinyin_index     TEXT NOT NULL DEFAULT '',
                ocr_text         TEXT NOT NULL DEFAULT '',
                alias            TEXT NOT NULL DEFAULT '',
                payload_inline   TEXT,
                blob_ref         TEXT,
                thumb_ref        TEXT,
                meta_json        TEXT NOT NULL DEFAULT '{}',
                source_app_name  TEXT,
                source_app_id    TEXT,
                is_pinned        INTEGER NOT NULL DEFAULT 0,
                group_id         INTEGER REFERENCES groups(id) ON DELETE SET NULL,
                use_count        INTEGER NOT NULL DEFAULT 1,
                byte_size        INTEGER NOT NULL DEFAULT 0,
                created_at       INTEGER NOT NULL,
                updated_at       INTEGER NOT NULL
            );
            INSERT INTO groups (id, name, sort_order, created_at) VALUES (1, 'Work', 0, 100);
            INSERT INTO clip_items (content_hash, kind, preview_text, search_text, is_pinned, group_id, created_at, updated_at)
            VALUES ('h1', 'text', 'hello', 'hello', 1, 1, 100, 100);
            INSERT INTO schema_meta(key, value) VALUES ('version', '1');
            "#,
        )
        .expect("setup legacy v1 schema");

        migrate_history_db(&conn).expect("migrate v1 -> v2");

        let (group_name, parent_id): (String, Option<i64>) = conn
            .query_row("SELECT name, parent_id FROM groups WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .expect("legacy group preserved");
        assert_eq!(group_name, "Work");
        assert_eq!(parent_id, None);

        let item_group: Option<i64> = conn
            .query_row(
                "SELECT group_id FROM clip_items WHERE content_hash = 'h1'",
                [],
                |r| r.get(0),
            )
            .expect("clip item preserved");
        assert_eq!(item_group, Some(1));

        // Nested subfolder with same name as another folder is allowed in v2.
        conn.execute(
            "INSERT INTO groups (name, parent_id, created_at) VALUES ('Work', 1, 200)",
            [],
        )
        .expect("child folder with same name under parent allowed");
    }
}
