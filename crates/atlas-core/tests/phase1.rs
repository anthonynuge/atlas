//! Phase 1 integration tests: rename, dupes, organize, locks, meta.

use std::fs;
use std::path::PathBuf;

use atlas_core::{db, dupes, journal, locks, meta, organize, rename, trash, AtlasPaths};

struct Fixture {
    _tmp: tempfile::TempDir,
    paths: AtlasPaths,
    conn: rusqlite::Connection,
    work: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AtlasPaths::at(&tmp.path().join("data")).expect("paths");
    let conn = db::open(&paths).expect("db");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).expect("workdir");
    Fixture {
        _tmp: tmp,
        paths,
        conn,
        work,
    }
}

fn write_file(dir: &PathBuf, name: &str, contents: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, contents).expect("write");
    p
}

#[test]
fn rename_plan_apply_undo() {
    let f = fixture();
    write_file(&f.work, "IMG_001.jpg", "a");
    write_file(&f.work, "IMG_002.jpg", "b");
    write_file(&f.work, "notes.txt", "c");

    let plan = rename::plan(r"IMG_(\d+)", "photo-$1", &[f.work.clone()]).unwrap();
    assert_eq!(plan.items.len(), 2);
    assert!(plan.conflicts.is_empty());
    assert_eq!(plan.skipped, 1, "notes.txt does not match");

    let reports = rename::apply(&f.conn, &plan).unwrap();
    assert!(reports.iter().all(|r| r.outcome.is_ok()));
    assert!(f.work.join("photo-001.jpg").exists());
    assert!(!f.work.join("IMG_001.jpg").exists());

    journal::undo(&f.conn, 1, false).unwrap();
    assert!(f.work.join("IMG_001.jpg").exists());
    assert!(!f.work.join("photo-001.jpg").exists());
}

#[test]
fn rename_detects_destination_collisions() {
    let f = fixture();
    write_file(&f.work, "a-1.txt", "1");
    write_file(&f.work, "a-2.txt", "2");
    // Both map to "a.txt".
    let plan = rename::plan(r"a-\d\.txt", "a.txt", &[f.work.clone()]).unwrap();
    assert_eq!(plan.items.len(), 1, "first claims the name");
    assert_eq!(plan.conflicts.len(), 1, "second conflicts");
    assert!(rename::apply(&f.conn, &plan).is_err(), "conflicted plan must not apply");
}

#[test]
fn rename_refuses_existing_destination() {
    let f = fixture();
    write_file(&f.work, "old.txt", "1");
    write_file(&f.work, "new.txt", "2");
    let plan = rename::plan(r"^old", "new", &[f.work.clone()]).unwrap();
    assert!(plan.items.is_empty());
    assert_eq!(plan.conflicts.len(), 1);
}

#[test]
fn dupes_finds_exact_groups_and_caches_hashes() {
    let f = fixture();
    write_file(&f.work, "one.bin", "same content here");
    write_file(&f.work, "two.bin", "same content here");
    write_file(&f.work, "three.bin", "different content!");

    let report = dupes::scan(&f.conn, &[f.work.clone()], 1, false).unwrap();
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].kind, "exact");
    assert_eq!(report.groups[0].paths.len(), 2);

    // Second scan must reuse cached hashes (same result, no recompute path
    // to observe directly, but the files table should hold hashes now).
    let cached: i64 = f
        .conn
        .query_row(
            "SELECT COUNT(*) FROM files WHERE blake3 IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(cached >= 2, "hashes should be cached in files table");
    let report2 = dupes::scan(&f.conn, &[f.work.clone()], 1, false).unwrap();
    assert_eq!(report2.groups.len(), 1);
}

#[test]
fn dupes_groups_similar_images() {
    let f = fixture();
    // Vertical stripes, a noisy copy of it, and horizontal stripes.
    let stripes_v = |x: u32, _y: u32| if (x / 8) % 2 == 0 { 0u8 } else { 255u8 };
    let stripes_h = |_x: u32, y: u32| if (y / 8) % 2 == 0 { 0u8 } else { 255u8 };
    let mk = |name: &str, px: &dyn Fn(u32, u32) -> u8, noise: bool| {
        let img = image::GrayImage::from_fn(64, 64, |x, y| {
            let mut v = px(x, y);
            if noise && x == 3 && y == 3 {
                v = v.saturating_add(40);
            }
            image::Luma([v])
        });
        let p = f.work.join(name);
        img.save(&p).unwrap();
        p
    };
    mk("v1.png", &stripes_v, false);
    mk("v2.png", &stripes_v, true); // nearly identical, different bytes
    mk("h.png", &stripes_h, false);

    let report = dupes::scan(&f.conn, &[f.work.clone()], 1, true).unwrap();
    let similar: Vec<_> = report.groups.iter().filter(|g| g.kind == "similar").collect();
    assert_eq!(similar.len(), 1, "one similarity cluster: {report:?}");
    assert_eq!(similar[0].paths.len(), 2);
    assert!(similar[0].paths.iter().all(|p| p
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with('v')));
}

#[test]
fn organize_by_ext_and_undo() {
    let f = fixture();
    write_file(&f.work, "a.pdf", "p");
    write_file(&f.work, "b.PDF", "P");
    write_file(&f.work, "c.txt", "t");
    write_file(&f.work, "noext", "n");

    let plan = organize::plan(&f.work, organize::Rule::Ext).unwrap();
    assert_eq!(plan.items.len(), 4);
    let reports = organize::apply(&f.conn, &f.work, &plan).unwrap();
    assert!(reports.iter().all(|r| r.outcome.is_ok()));
    assert!(f.work.join("pdf").join("a.pdf").exists());
    assert!(f.work.join("pdf").join("b.PDF").exists(), "extension casing folded");
    assert!(f.work.join("txt").join("c.txt").exists());
    assert!(f.work.join("no-extension").join("noext").exists());

    journal::undo(&f.conn, 1, false).unwrap();
    assert!(f.work.join("a.pdf").exists());
    assert!(f.work.join("noext").exists());
}

#[test]
fn locks_block_trash_and_rename() {
    let f = fixture();
    let file = write_file(&f.work, "precious.txt", "keep");
    locks::acquire(&f.conn, &f.work, "test-suite").unwrap();

    // Trash of the locked dir's child is blocked.
    let reports = trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();
    assert!(reports[0].outcome.is_err());
    assert!(file.exists());

    // Rename inside the locked dir is blocked per-item.
    let plan = rename::plan("precious", "renamed", &[f.work.clone()]).unwrap();
    let reports = rename::apply(&f.conn, &plan).unwrap();
    assert!(reports[0].outcome.is_err());
    assert!(file.exists());

    // Release unblocks.
    locks::release(&f.conn, &f.work).unwrap();
    let reports = trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();
    assert!(reports[0].outcome.is_ok());
}

#[test]
fn fully_failed_batches_are_skipped_by_undo() {
    let f = fixture();
    let a = write_file(&f.work, "a.txt", "a");
    let b = write_file(&f.work, "b.txt", "b");

    // Batch 1 succeeds: trash a.
    trash::put(&f.conn, &f.paths, &[a.clone()]).unwrap();
    // Batch 2 fails entirely: b is protected by a lock.
    locks::acquire(&f.conn, &f.work, "test").unwrap();
    let reports = trash::put(&f.conn, &f.paths, &[b.clone()]).unwrap();
    assert!(reports[0].outcome.is_err());
    locks::release(&f.conn, &f.work).unwrap();

    // Undo must skip the failed batch and revert the real one.
    journal::undo(&f.conn, 1, false).unwrap();
    assert!(a.exists(), "undo should have reverted batch 1, not the failed batch 2");
    assert!(b.exists());
}

#[test]
fn meta_extracts_mime_and_dimensions() {
    let f = fixture();
    let img = image::GrayImage::from_fn(20, 10, |_, _| image::Luma([128u8]));
    let p = f.work.join("pic.png");
    img.save(&p).unwrap();

    let value = meta::extract(&f.conn, &p).unwrap();
    assert_eq!(value["mime"], "image/png");
    assert_eq!(value["dimensions"], "20x10");
    assert!(value["size"].as_i64().unwrap() > 0);

    // Key facts cached into file_metadata.
    let stored: String = f
        .conn
        .query_row(
            "SELECT value FROM file_metadata m JOIN files f ON f.id = m.file_id
             WHERE f.path = ?1 AND m.key = 'dimensions'",
            [p.to_string_lossy()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, "20x10");
}
