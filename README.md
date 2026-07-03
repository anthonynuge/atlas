# Atlas

Local-first, single-user CLI + daemon for intelligent file management.
Runs entirely offline: OCR, document understanding, intelligent renaming,
organization, and semantic search via local AI (Ollama on GPU), with a
deterministic Rust core that never depends on the AI being available.

**Safety first:** every file mutation is journaled in SQLite and
reversible with `atlas undo`. The only irreversible command is
`atlas trash empty --yes`.

## Status

Phases 0–3 are implemented: undo journal, Atlas-managed trash, BLAKE3
hashing, bulk rename, duplicate detection, metadata extraction,
organize, advisory locks, the `atlasd` daemon with IPC and watch
folders, and local AI (text extraction/OCR, AI filenames,
classification via Ollama). See [docs/PLAN.md](docs/PLAN.md) for the
roadmap and [docs/DAEMON_API.md](docs/DAEMON_API.md) for the IPC
surface.

## Build

```sh
cargo build --release   # produces target/release/atlas
cargo test              # Phase 0 integration tests
```

On Windows without MSVC Build Tools, use the GNU toolchain
(`rustup override set stable-x86_64-pc-windows-gnu` in the repo, with a
MinGW-w64 GCC such as WinLibs on PATH).

## Usage

```sh
atlas hash big.iso photo.jpg          # BLAKE3 hashes
atlas trash put old-notes/ dump.txt   # safe delete (journaled)
atlas trash list
atlas trash restore 3fa8              # by id prefix (default: newest)
atlas undo                            # revert the last batch, whatever it was
atlas history                         # what happened, when
atlas trash empty --yes --older-than-days 30
atlas doctor                          # paths, db health, crash leftovers

atlas rename 'IMG_(\d+)' 'photo-$1' .   # dry run; add --apply to execute
atlas dupes ~/Downloads --images        # exact dupes + similar images
atlas meta report.pdf photo.jpg         # mime/EXIF/PDF/media metadata
atlas organize ~/Downloads --by ext     # dry run; --apply files into ext/
atlas lock acquire ~/taxes              # block atlas mutations under a path

atlas daemon start                      # atlasd: IPC + watch folders
atlas watch add ~/Downloads             # index new/changed files live
atlas daemon status

atlas ocr scan.pdf                      # embedded text (images: see [ocr] config)
atlas name untitled.txt                 # AI name suggestions (qwen2.5:7b default)
atlas name untitled.txt --apply         # rename to top suggestion (undoable)
atlas classify *.pdf --labels "invoices,receipts" --move-to ~/Documents
```

AI features need [Ollama](https://ollama.com) serving on localhost
(`ollama pull qwen2.5:7b`). Optional `config.toml` in the data dir:

```toml
[ai]
model = "qwen2.5:7b"        # any Ollama model

[ocr]
# external image-OCR command; {path} is substituted
# command = "tesseract {path} stdout -l eng"

[taxonomy]
labels = ["invoices", "receipts", "contracts", "notes", "screenshots"]
```

Data lives in `%APPDATA%\atlas\data` (Windows) / `~/.local/share/atlas`
(Linux); override with `ATLAS_DATA_DIR`.

## Yazi integration

Copy `integrations/yazi/atlas.yazi` into `~/.config/yazi/plugins/`
(Windows: `%APPDATA%\yazi\config\plugins\`) and add keybindings from
`integrations/yazi/README.md`.
