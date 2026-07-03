//! Phase 0 integration tests: hashing, trash, restore, undo.

use std::fs;
use std::path::PathBuf;

use atlas_core::{db, hash, journal, trash, AtlasPaths};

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
fn hash_is_stable_and_content_sensitive() {
    let f = fixture();
    let a = write_file(&f.work, "a.txt", "hello atlas");
    let b = write_file(&f.work, "b.txt", "hello atlas");
    let c = write_file(&f.work, "c.txt", "different");
    let ha = hash::hash_file(&a).unwrap();
    let hb = hash::hash_file(&b).unwrap();
    let hc = hash::hash_file(&c).unwrap();
    assert_eq!(ha, hb, "same content must hash identically");
    assert_ne!(ha, hc, "different content must hash differently");
    assert_eq!(ha.len(), 64, "blake3 hex is 64 chars");
}

#[test]
fn trash_then_undo_round_trips_content() {
    let f = fixture();
    let file = write_file(&f.work, "doc.txt", "important");
    let original_hash = hash::hash_file(&file).unwrap();

    let reports = trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();
    assert!(reports[0].outcome.is_ok(), "{:?}", reports[0].outcome);
    assert!(!file.exists(), "file should be gone after trash");
    assert_eq!(trash::list(&f.conn).unwrap().len(), 1);

    journal::undo(&f.conn, 1, false).unwrap();
    assert!(file.exists(), "file should be back after undo");
    assert_eq!(hash::hash_file(&file).unwrap(), original_hash);
    assert_eq!(
        trash::list(&f.conn).unwrap().len(),
        0,
        "trash entry should be inactive after undo"
    );
}

#[test]
fn trash_restore_by_id_and_undo_restore() {
    let f = fixture();
    let file = write_file(&f.work, "keep.txt", "keep me");
    trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();
    let entry_id = trash::list(&f.conn).unwrap()[0].id.clone();

    // Restore by (prefix of) id.
    let reports = trash::restore(&f.conn, &f.paths, &[entry_id[..8].to_string()]).unwrap();
    assert!(reports[0].outcome.is_ok(), "{:?}", reports[0].outcome);
    assert!(file.exists());
    assert_eq!(trash::list(&f.conn).unwrap().len(), 0);

    // Undoing the restore puts it back in the trash.
    journal::undo(&f.conn, 1, false).unwrap();
    assert!(!file.exists());
    assert_eq!(trash::list(&f.conn).unwrap().len(), 1);
}

#[test]
fn trash_directory_round_trip() {
    let f = fixture();
    let dir = f.work.join("project");
    fs::create_dir_all(dir.join("sub")).unwrap();
    write_file(&dir, "a.txt", "aaa");
    write_file(&dir.join("sub"), "b.txt", "bbb");

    trash::put(&f.conn, &f.paths, &[dir.clone()]).unwrap();
    assert!(!dir.exists());

    journal::undo(&f.conn, 1, false).unwrap();
    assert!(dir.join("sub").join("b.txt").exists());
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "aaa");
}

#[test]
fn undo_refuses_when_file_tampered_unless_forced() {
    let f = fixture();
    let file = write_file(&f.work, "t.txt", "original");
    trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();

    // Tamper with the file inside the trash.
    let trashed = trash::list(&f.conn).unwrap()[0].trashed_path.clone();
    fs::write(&trashed, "tampered").unwrap();

    let err = journal::undo(&f.conn, 1, false).unwrap_err();
    assert!(
        matches!(err, atlas_core::AtlasError::HashMismatch { .. }),
        "expected HashMismatch, got: {err}"
    );

    // Forced undo proceeds.
    journal::undo(&f.conn, 1, true).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "tampered");
}

#[test]
fn restore_refuses_to_overwrite_existing_file() {
    let f = fixture();
    let file = write_file(&f.work, "x.txt", "v1");
    trash::put(&f.conn, &f.paths, &[file.clone()]).unwrap();
    write_file(&f.work, "x.txt", "v2"); // a new file took the spot

    let reports = trash::restore(&f.conn, &f.paths, &[]).unwrap();
    assert!(reports[0].outcome.is_err(), "must not overwrite");
    assert_eq!(fs::read_to_string(&file).unwrap(), "v2");
    assert_eq!(trash::list(&f.conn).unwrap().len(), 1, "entry stays trashed");
}

#[test]
fn empty_purges_files_permanently() {
    let f = fixture();
    let a = write_file(&f.work, "a.txt", "a");
    let b = write_file(&f.work, "b.txt", "b");
    trash::put(&f.conn, &f.paths, &[a, b]).unwrap();
    let trashed_paths: Vec<_> = trash::list(&f.conn)
        .unwrap()
        .into_iter()
        .map(|e| e.trashed_path)
        .collect();

    let purged = trash::empty(&f.conn, &f.paths, None).unwrap();
    assert_eq!(purged, 2);
    assert!(trash::list(&f.conn).unwrap().is_empty());
    for p in trashed_paths {
        assert!(!p.exists(), "{} should be deleted", p.display());
    }
}

#[test]
fn empty_with_age_filter_keeps_recent_items() {
    let f = fixture();
    let a = write_file(&f.work, "recent.txt", "r");
    trash::put(&f.conn, &f.paths, &[a]).unwrap();
    // Everything was trashed just now, so a 7-day filter purges nothing.
    let purged = trash::empty(&f.conn, &f.paths, Some(7)).unwrap();
    assert_eq!(purged, 0);
    assert_eq!(trash::list(&f.conn).unwrap().len(), 1);
}

#[test]
fn multi_batch_undo_reverts_in_reverse_order() {
    let f = fixture();
    let a = write_file(&f.work, "a.txt", "a");
    let b = write_file(&f.work, "b.txt", "b");
    trash::put(&f.conn, &f.paths, &[a.clone()]).unwrap();
    trash::put(&f.conn, &f.paths, &[b.clone()]).unwrap();

    // One undo reverts only the newest batch (b).
    journal::undo(&f.conn, 1, false).unwrap();
    assert!(b.exists());
    assert!(!a.exists());

    journal::undo(&f.conn, 1, false).unwrap();
    assert!(a.exists());

    // Nothing left to undo.
    let err = journal::undo(&f.conn, 1, false).unwrap_err();
    assert!(matches!(err, atlas_core::AtlasError::NothingToUndo));
}

#[test]
fn history_lists_batches_newest_first() {
    let f = fixture();
    let a = write_file(&f.work, "a.txt", "a");
    trash::put(&f.conn, &f.paths, &[a]).unwrap();
    let batches = journal::history(&f.conn, 10).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].status, "done");
    assert_eq!(batches[0].op_count, 1);
}
