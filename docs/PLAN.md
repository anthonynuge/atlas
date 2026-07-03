# Atlas — Implementation Plan

Local-first, single-user CLI + daemon for intelligent file management.
Everything runs offline; the only network traffic allowed is localhost
(Ollama, and the optional local HTTP API). Deterministic features never
depend on AI being available.

## Guiding rules

1. **Every mutation is reversible.** No code path may move, rename, or
   delete a file without journaling first (`pending` → act → `done`).
   `atlas undo` must always work. The single exception is
   `atlas trash empty`, which is explicitly irreversible and gated on
   `--yes`.
2. **No network calls outside localhost.**
3. **Deterministic core, swappable AI.** Phases 0–2 are pure Rust with
   zero AI dependencies. AI backends (Ollama, Python OCR/embedding worker)
   sit behind trait interfaces so they can be replaced.
4. **Each phase ships as a useful standalone milestone.**

## Project structure

```
atlas/
├── Cargo.toml                    # workspace
├── crates/
│   ├── atlas-core/               # deterministic library: journal, trash,
│   │   └── src/                  #   hashing, fs ops, db, (P1) rename/dupes/
│   │       ├── db.rs             #   metadata, (P2) index
│   │       ├── error.rs
│   │       ├── fsops.rs
│   │       ├── hash.rs
│   │       ├── journal.rs
│   │       ├── paths.rs
│   │       └── trash.rs
│   ├── atlas-cli/                # `atlas` binary (thin; links core now,
│   │                             #   becomes an IPC client in Phase 2)
│   ├── atlas-ipc/                # (P2) request/response types + framing,
│   │                             #   shared by daemon and clients
│   ├── atlas-daemon/             # (P2) `atlasd` binary: IPC server, watchers,
│   │                             #   job queue, model-warm AI orchestration
│   └── atlas-ai/                 # (P3+) traits + Ollama/localhost clients,
│                                 #   Python worker supervisor
├── worker/                       # (P3+) small Python worker: PaddleOCR,
│   └── pyproject.toml            #   sentence-transformers; spoken to over
│                                 #   stdio JSON-RPC by atlas-daemon
├── integrations/
│   └── yazi/atlas.yazi/main.lua  # yazi plugin (calls the CLI)
└── docs/
    ├── PLAN.md                   # this file
    └── DAEMON_API.md             # IPC/HTTP surface
```

## SQLite schema

One database: `<data_dir>/atlas.db` (WAL mode). `data_dir` is
`%APPDATA%\atlas\data` on Windows, `~/.local/share/atlas` on Linux,
overridable with `ATLAS_DATA_DIR`. Migrations step `PRAGMA user_version`.

### v1 — Phase 0 (implemented)

```sql
-- A batch = one user command (e.g. "trash 3 items"). Undo unit.
CREATE TABLE batches (
    id          TEXT PRIMARY KEY,          -- uuid
    description TEXT NOT NULL,
    created_at  TEXT NOT NULL,             -- RFC 3339 UTC
    status      TEXT NOT NULL DEFAULT 'done'  -- done | undone | failed
);

-- One filesystem mutation. Journaled 'pending' BEFORE the fs is touched.
CREATE TABLE operations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id   TEXT NOT NULL REFERENCES batches(id),
    seq        INTEGER NOT NULL,
    op_type    TEXT NOT NULL,              -- move | trash | restore
    src_path   TEXT NOT NULL,              -- location before the op
    dst_path   TEXT NOT NULL,              -- location after the op
    trash_id   TEXT,                       -- trash_entries.id if applicable
    file_hash  TEXT,                       -- BLAKE3 at op time (verify on undo)
    file_size  INTEGER,
    status     TEXT NOT NULL DEFAULT 'pending', -- pending|done|undone|failed
    created_at TEXT NOT NULL,
    undone_at  TEXT
);

-- Atlas-managed trash: <data_dir>/trash/<uuid>/<original-name>
CREATE TABLE trash_entries (
    id            TEXT PRIMARY KEY,
    original_path TEXT NOT NULL,
    trashed_path  TEXT NOT NULL,
    file_hash     TEXT,
    file_size     INTEGER,
    is_dir        INTEGER NOT NULL DEFAULT 0,
    batch_id      TEXT REFERENCES batches(id),
    trashed_at    TEXT NOT NULL,
    restored_at   TEXT                     -- NULL = still in trash
);
```

Undo semantics: revert ops of the newest `done` batch in reverse `seq`
order by moving `dst_path` → `src_path`, verifying `file_hash` first
(override with `--force`). Trash bookkeeping is updated in the same step.

### v2 — Phase 1/2 (files, metadata, dedup, watch)

```sql
CREATE TABLE files (
    id         INTEGER PRIMARY KEY,
    path       TEXT NOT NULL UNIQUE,
    size       INTEGER NOT NULL,
    mtime      INTEGER NOT NULL,            -- unix seconds
    blake3     TEXT,                        -- lazy: only when needed/indexed
    phash      TEXT,                        -- perceptual hash (images)
    mime       TEXT,
    indexed_at TEXT
);
CREATE INDEX idx_files_size   ON files(size);      -- dedup size buckets
CREATE INDEX idx_files_blake3 ON files(blake3);

CREATE TABLE file_metadata (                        -- EXIF/PDF/ffprobe k/v
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    key     TEXT NOT NULL,
    value   TEXT,
    PRIMARY KEY (file_id, key)
);

CREATE TABLE watches (
    id      INTEGER PRIMARY KEY,
    root    TEXT NOT NULL UNIQUE,
    recursive INTEGER NOT NULL DEFAULT 1,
    enabled INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE locks (                                -- advisory locks
    path       TEXT PRIMARY KEY,
    holder     TEXT NOT NULL,                       -- pid/description
    acquired_at TEXT NOT NULL
);
```

### v3 — Phase 3 (AI text artifacts)

```sql
CREATE TABLE extractions (                          -- OCR / parsed text
    file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,                       -- ocr | pdf_text | vlm_caption
    content    TEXT NOT NULL,
    model      TEXT,                                -- producer + version
    created_at TEXT NOT NULL,
    PRIMARY KEY (file_id, kind)
);

CREATE TABLE classifications (
    file_id    INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    label      TEXT NOT NULL,                       -- folder-taxonomy class
    confidence REAL,
    model      TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (file_id)
);
```

### v4 — Phase 4 (vectors, sqlite-vec)

```sql
-- sqlite-vec virtual table (pin the sqlite-vec release; NOT sqlite-vss).
CREATE VIRTUAL TABLE vec_chunks USING vec0(
    embedding float[384]                            -- all-MiniLM-L6-v2 dim
);
-- rowid of vec_chunks maps to:
CREATE TABLE chunks (
    id      INTEGER PRIMARY KEY,                    -- = vec_chunks rowid
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    source  TEXT NOT NULL,                          -- name | content | ocr
    text    TEXT NOT NULL
);
```

## CLI command surface

Phase 0 (implemented, marked ✅) through Phase 5. The CLI stays stable
when the daemon lands — commands transparently proxy over IPC when
`atlasd` is running and fall back to direct execution for deterministic
ops when it is not.

```
atlas hash <PATHS>... [--json]                  ✅ BLAKE3 file hashing
atlas trash put <PATHS>...                      ✅ safe delete (journaled)
atlas trash list                                ✅
atlas trash restore [IDS]...                    ✅ by id prefix, default newest
atlas trash empty --yes [--older-than-days N]   ✅ ONLY irreversible command
atlas undo [COUNT] [--force]                    ✅ revert newest batch(es)
atlas history [-n N]                            ✅
atlas doctor                                    ✅ health + crash detection

# Phase 1
atlas rename <PATTERN> <TEMPLATE> <PATHS>... [--apply]  ✅ dry-run default; all-or-nothing batch
atlas dupes <DIRS>... [--images] [--min-size N] [--json] ✅ size→BLAKE3; phash for images
atlas meta <PATHS>... [--json]                     ✅ mime/EXIF/PDF/ffprobe; cached to db
atlas organize <DIR> --by ext|date [--apply]       ✅ rule-based filing (journaled)
atlas lock acquire|release|list <PATH>             ✅ advisory locks block atlas mutations

# Phase 2
atlasd                                             ✅ daemon (foreground; CLI detaches it)
atlas daemon start|stop|status                     ✅
atlas watch add|rm|list <DIR> [--no-recursive]     ✅ incremental index feeds

# Phase 3 (AI; needs Ollama on localhost for name/classify)
atlas ocr <PATHS>... [--json]                      ✅ text/PDF-text; images via [ocr] command
atlas name <PATH> [--apply] [-n N]                 ✅ AI filename suggestions (journaled apply)
atlas classify <PATHS>... [--labels ..] [--move-to BASE] ✅ taxonomy classification + filing

# Phase 4
atlas embed <PATHS|DIRS>... [--force]              ✅ build/update the vector index
atlas search "<QUERY>" [--top N] [--json]          ✅ semantic search
atlas similar <PATH> [--top N]                     ✅ nearest-neighbor files

# Phase 5
atlas describe <IMAGES>... [--vlm]                 ✅ OCR-first screenshot/image understanding
```

## Daemon API (Phase 2 design, built later)

Transport: named pipe `\\.\pipe\atlas` on Windows, `$XDG_RUNTIME_DIR/atlas.sock`
on Linux; optional `127.0.0.1:7343` HTTP with the same JSON bodies.
Protocol: newline-delimited JSON-RPC 2.0. Long jobs return a `job_id`;
progress streams as notifications; clients may also poll `job.status`.

Methods (namespaced, stable for future launcher/Explorer/Obsidian/VS Code
integrations):

```
ping, shutdown, status
journal.undo {count, force}        journal.history {limit}
trash.put {paths}                  trash.list / trash.restore {ids} / trash.empty
files.hash {paths}                 files.meta {path}
rename.bulk {pattern, template, paths, dry_run}
dupes.scan {roots}
watch.add {root} / watch.rm / watch.list
ai.ocr {path}                      ai.name {path}
ai.classify {paths}                ai.describe {path}
search.semantic {query, top}       search.similar {path}
job.status {job_id} / job.cancel {job_id}
```

AI model policy: the daemon keeps Ollama models warm (`keep_alive: -1`) and
owns the Python worker process (stdio JSON-RPC) so OCR/embedding models load
once. All AI callers go through `atlas-ai` traits (`TextModel`, `VisionModel`,
`OcrEngine`, `Embedder`) — swapping Ollama for llama.cpp later is one impl.

## Phases

- **Phase 0 — Foundations (this milestone, done):** undo journal,
  Atlas-managed trash, BLAKE3 hashing, doctor. Nothing else may mutate
  files until this is solid — delivered with integration tests covering
  trash→undo round-trips, tamper detection, and overwrite refusal.
- **Phase 1 — Deterministic ops (done):** bulk rename (regex/template,
  dry-run default, all-or-nothing on conflicts), duplicate detection
  (size bucket → BLAKE3 with files-table caching; perceptual hash +
  union-find clustering for images), metadata extraction (infer/EXIF/
  lopdf/ffprobe-if-present, cached into `file_metadata`), rule-based
  organize (by ext / by YYYY-MM), advisory locks that block Atlas
  mutations of a path, its children, and sweeping ancestors. All
  mutations journaled through the Phase 0 machinery.
- **Phase 2 — Daemon + watch (done):** `atlasd` (tokio), newline-JSON-RPC
  over named pipe/Unix socket with all deterministic methods, `notify`
  watchers maintaining the `files` index incrementally, `atlas daemon
  start|stop|status` + `atlas watch add|rm|list`. Concurrency note: the
  CLI executes deterministic ops directly against SQLite (WAL +
  busy_timeout arbitrate brief overlap with the daemon); the IPC surface
  exists for the daemon's own features and future non-CLI clients.
- **Phase 3 — Local AI, text (done):** `atlas-ai` crate with a
  `TextModel` trait (Ollama impl, localhost-enforced, default
  `qwen2.5:7b`), extraction pipeline (plain text / embedded PDF text
  deterministic; image OCR via a configurable external command such as
  tesseract or a PaddleOCR worker) cached in `extractions`, AI filename
  suggestions with tolerant output parsing + strict sanitization, and
  taxonomy classification persisted to `classifications` with optional
  journaled filing (`--move-to`). Validated live against qwen2.5:7b.
  Config: `<data_dir>/config.toml` (`[ai]`, `[ocr]`, `[taxonomy]`).
- **Phase 4 — Search (done):** embeddings via Ollama `/api/embed`
  (default `nomic-embed-text`, 768-dim; no Python needed) → sqlite-vec
  (pinned =0.1.6), chunked text + always a file-name chunk so even
  unextractable files are findable by name. `search_meta` pins
  (model, dim) — switching models demands `atlas embed --force`.
  Staleness via `files.embedded_mtime`; `atlas embed` is idempotent and
  cheap to re-run (watch-driven auto-embed in the daemon is future
  polish). Validated live with nomic-embed-text.
- **Phase 5 — Vision (done):** `VisionModel` trait + Ollama backend
  (base64 images over /api/generate). OCR-first routing: a configured
  [ocr] engine that yields ≥80 chars answers text-heavy screenshots
  without touching the VLM; `--vlm` forces the model. Captions cached in
  `extractions` as `vlm_caption` (and thereby embeddable/searchable).
  Vision validation on this machine: gemma4:latest ignores images,
  gemma4:e2b hallucinates — default is `qwen2.5vl:7b`, which correctly
  described and transcribed the test image. Perceptual-hash similarity
  for images shipped earlier in Phase 1 (`atlas dupes --images`); CLIP
  image-to-image search remains optional future polish.
