use rusqlite::Connection;

use crate::error::Result;
use crate::paths::AtlasPaths;

/// Schema v1: undo journal + trash. Later phases add tables via new
/// `user_version` steps (files/metadata in Phase 1, vec index in Phase 4).
const SQL_V1: &str = r#"
CREATE TABLE batches (
    id          TEXT PRIMARY KEY,
    description TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    status      TEXT NOT NULL DEFAULT 'done' -- done | undone | failed
);

CREATE TABLE operations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id   TEXT NOT NULL REFERENCES batches(id),
    seq        INTEGER NOT NULL,
    op_type    TEXT NOT NULL,               -- move | trash | restore
    src_path   TEXT NOT NULL,               -- where the item was before the op
    dst_path   TEXT NOT NULL,               -- where the item was after the op
    trash_id   TEXT,                        -- trash_entries.id when op touches the trash
    file_hash  TEXT,                        -- BLAKE3 hex of the file at op time (files only)
    file_size  INTEGER,
    status     TEXT NOT NULL DEFAULT 'pending', -- pending | done | undone | failed
    created_at TEXT NOT NULL,
    undone_at  TEXT
);
CREATE INDEX idx_operations_batch ON operations(batch_id, seq);

CREATE TABLE trash_entries (
    id            TEXT PRIMARY KEY,
    original_path TEXT NOT NULL,
    trashed_path  TEXT NOT NULL,
    file_hash     TEXT,
    file_size     INTEGER,
    is_dir        INTEGER NOT NULL DEFAULT 0,
    batch_id      TEXT REFERENCES batches(id),
    trashed_at    TEXT NOT NULL,
    restored_at   TEXT
);
CREATE INDEX idx_trash_active ON trash_entries(restored_at) WHERE restored_at IS NULL;
"#;

/// Open (creating if needed) the Atlas database and run migrations.
pub fn open(paths: &AtlasPaths) -> Result<Connection> {
    let conn = Connection::open(&paths.db_path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    migrate(&conn)?;
    Ok(conn)
}

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(SQL_V1)?;
        conn.pragma_update(None, "user_version", 1)?;
    }
    Ok(())
}

/// RFC 3339 UTC timestamp used for all journal rows.
pub fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC3339 formatting cannot fail for UTC")
}
