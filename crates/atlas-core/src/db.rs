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

/// Schema v2 (Phase 1/2): file index, extracted metadata, watches, locks.
const SQL_V2: &str = r#"
CREATE TABLE files (
    id         INTEGER PRIMARY KEY,
    path       TEXT NOT NULL UNIQUE,
    size       INTEGER NOT NULL,
    mtime      INTEGER NOT NULL,            -- unix seconds
    blake3     TEXT,                        -- lazily computed, invalidated on size/mtime change
    phash      TEXT,                        -- perceptual hash (images), base64
    mime       TEXT,
    indexed_at TEXT
);
CREATE INDEX idx_files_size   ON files(size);
CREATE INDEX idx_files_blake3 ON files(blake3);

CREATE TABLE file_metadata (
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT,
    PRIMARY KEY (file_id, key)
);

CREATE TABLE watches (
    id        INTEGER PRIMARY KEY,
    root      TEXT NOT NULL UNIQUE,
    recursive INTEGER NOT NULL DEFAULT 1,
    enabled   INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE locks (
    path        TEXT PRIMARY KEY,
    holder      TEXT NOT NULL,
    acquired_at TEXT NOT NULL
);
"#;

/// Schema v3 (Phase 3): extracted text and AI classifications.
const SQL_V3: &str = r#"
CREATE TABLE extractions (
    file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,               -- text | pdf_text | ocr | vlm_caption
    content    TEXT NOT NULL,
    model      TEXT,                        -- producing engine/model
    created_at TEXT NOT NULL,
    PRIMARY KEY (file_id, kind)
);

CREATE TABLE classifications (
    file_id    INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
    label      TEXT NOT NULL,
    confidence REAL,
    model      TEXT,
    created_at TEXT NOT NULL
);
"#;

/// Schema v4 (Phase 4): text chunks for semantic search. The vec0
/// virtual table is created lazily by the search layer because its
/// dimension depends on the configured embedding model.
const SQL_V4: &str = r#"
CREATE TABLE chunks (
    id      INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    source  TEXT NOT NULL,                  -- name | content
    seq     INTEGER NOT NULL,
    text    TEXT NOT NULL
);
CREATE INDEX idx_chunks_file ON chunks(file_id);

CREATE TABLE search_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#;

/// Register bundled SQLite extensions (sqlite-vec) exactly once, before
/// any connection opens.
fn register_extensions() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        type InitFn = unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::os::raw::c_char,
            *const rusqlite::ffi::sqlite3_api_routines,
        ) -> std::os::raw::c_int;
        let init: InitFn = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        rusqlite::ffi::sqlite3_auto_extension(Some(init));
    });
}

/// Open (creating if needed) the Atlas database and run migrations.
pub fn open(paths: &AtlasPaths) -> Result<Connection> {
    register_extensions();
    let conn = Connection::open(&paths.db_path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // CLI and daemon may briefly overlap; WAL + a generous busy timeout
    // makes that safe without a coordination layer.
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    migrate(&conn)?;
    Ok(conn)
}

fn migrate(conn: &Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < 1 {
        conn.execute_batch(SQL_V1)?;
        conn.pragma_update(None, "user_version", 1)?;
    }
    if version < 2 {
        conn.execute_batch(SQL_V2)?;
        conn.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        conn.execute_batch(SQL_V3)?;
        conn.pragma_update(None, "user_version", 3)?;
    }
    if version < 4 {
        conn.execute_batch(SQL_V4)?;
        conn.pragma_update(None, "user_version", 4)?;
    }
    Ok(())
}

/// RFC 3339 UTC timestamp used for all journal rows.
pub fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC3339 formatting cannot fail for UTC")
}
