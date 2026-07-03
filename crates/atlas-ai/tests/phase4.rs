//! Phase 4 tests: real sqlite-vec storage and KNN, driven by a
//! deterministic bag-of-words fake embedder (no Ollama required).

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use atlas_ai::config::OcrSection;
use atlas_ai::{search, Embedder};
use atlas_core::{db, AtlasPaths};

const DIM: usize = 64;

/// Deterministic embedder: each word hashes to a pseudo-random unit
/// direction; a text is the normalized sum. Shared words => similarity.
struct BowEmbedder;

impl Embedder for BowEmbedder {
    fn embed(&self, texts: &[String]) -> atlas_core::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| embed_one(t)).collect())
    }
    fn dim(&self) -> usize {
        DIM
    }
    fn id(&self) -> String {
        "fake:bow".into()
    }
}

fn embed_one(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; DIM];
    for word in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let mut h = DefaultHasher::new();
        word.hash(&mut h);
        let mut seed = h.finish();
        for slot in v.iter_mut() {
            // xorshift for a stable pseudo-random component per word.
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *slot += ((seed % 2000) as f32 / 1000.0) - 1.0;
        }
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    v.iter().map(|x| x / norm).collect()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    conn: rusqlite::Connection,
    work: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AtlasPaths::at(&tmp.path().join("data")).unwrap();
    let conn = db::open(&paths).unwrap();
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    Fixture {
        _tmp: tmp,
        conn,
        work,
    }
}

#[test]
fn embed_search_finds_the_right_file() {
    let f = fixture();
    let ocr = OcrSection::default();
    fs::write(
        f.work.join("recipe.txt"),
        "Chocolate cake recipe: flour sugar cocoa eggs butter oven bake",
    )
    .unwrap();
    fs::write(
        f.work.join("taxes.txt"),
        "Federal income tax return 2025 deductions W2 employer refund",
    )
    .unwrap();
    fs::write(
        f.work.join("workout.txt"),
        "Gym plan: squats deadlift bench press sets reps progression",
    )
    .unwrap();

    let embedder = BowEmbedder;
    search::ensure_ready(&f.conn, &embedder, false).unwrap();
    let report = search::embed_paths(&f.conn, &embedder, &ocr, &[f.work.clone()]).unwrap();
    assert_eq!(report.embedded, 3, "{:?}", report.errors);

    let hits = search::search(&f.conn, &embedder, "cocoa cake bake oven", 3).unwrap();
    assert!(!hits.is_empty());
    assert!(
        hits[0].path.ends_with("recipe.txt"),
        "expected recipe first, got {:?}",
        hits.iter().map(|h| &h.path).collect::<Vec<_>>()
    );
}

#[test]
fn reembedding_unchanged_files_is_skipped_and_chunks_not_duplicated() {
    let f = fixture();
    let ocr = OcrSection::default();
    fs::write(f.work.join("a.txt"), "alpha beta gamma").unwrap();
    let embedder = BowEmbedder;
    search::ensure_ready(&f.conn, &embedder, false).unwrap();

    let r1 = search::embed_paths(&f.conn, &embedder, &ocr, &[f.work.clone()]).unwrap();
    assert_eq!((r1.embedded, r1.skipped), (1, 0));
    let r2 = search::embed_paths(&f.conn, &embedder, &ocr, &[f.work.clone()]).unwrap();
    assert_eq!((r2.embedded, r2.skipped), (0, 1), "second run skips");

    let chunks: i64 = f
        .conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap();
    let vecs: i64 = f
        .conn
        .query_row("SELECT COUNT(*) FROM vec_chunks", [], |r| r.get(0))
        .unwrap();
    assert_eq!(chunks, vecs, "chunks and vectors must stay 1:1");
}

#[test]
fn changed_files_get_reembedded() {
    let f = fixture();
    let ocr = OcrSection::default();
    let p = f.work.join("doc.txt");
    fs::write(&p, "first version").unwrap();
    let embedder = BowEmbedder;
    search::ensure_ready(&f.conn, &embedder, false).unwrap();
    search::embed_paths(&f.conn, &embedder, &ocr, &[p.clone()]).unwrap();

    // Ensure a different mtime (fs timestamps can be coarse).
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(&p, "second version entirely different words").unwrap();
    let r = search::embed_paths(&f.conn, &embedder, &ocr, &[p.clone()]).unwrap();
    assert_eq!(r.embedded, 1, "changed file must re-embed");
}

#[test]
fn model_change_requires_forced_rebuild() {
    struct OtherEmbedder;
    impl Embedder for OtherEmbedder {
        fn embed(&self, texts: &[String]) -> atlas_core::Result<Vec<Vec<f32>>> {
            Ok(texts.iter().map(|_| vec![0.5f32; 32]).collect())
        }
        fn dim(&self) -> usize {
            32
        }
        fn id(&self) -> String {
            "fake:other".into()
        }
    }

    let f = fixture();
    search::ensure_ready(&f.conn, &BowEmbedder, false).unwrap();
    let err = search::ensure_ready(&f.conn, &OtherEmbedder, false).unwrap_err();
    assert!(err.to_string().contains("--force"), "{err}");
    // Forced rebuild succeeds and repins.
    search::ensure_ready(&f.conn, &OtherEmbedder, true).unwrap();
}

#[test]
fn similar_finds_topically_close_file_and_excludes_self() {
    let f = fixture();
    let ocr = OcrSection::default();
    fs::write(
        f.work.join("pasta.txt"),
        "Recipe for pasta carbonara: cook italian dinner in the kitchen, eggs pecorino, delicious sauce",
    )
    .unwrap();
    fs::write(
        f.work.join("pizza.txt"),
        "Recipe for pizza margherita: cook italian dinner in the kitchen, dough tomato, delicious cheese",
    )
    .unwrap();
    fs::write(
        f.work.join("invoice.txt"),
        "Invoice 4417 payment terms net 30 total due remittance bank account wire",
    )
    .unwrap();

    let embedder = BowEmbedder;
    search::ensure_ready(&f.conn, &embedder, false).unwrap();
    search::embed_paths(&f.conn, &embedder, &ocr, &[f.work.clone()]).unwrap();

    let hits = search::similar(&f.conn, &f.work.join("pasta.txt"), 2).unwrap();
    assert!(!hits.is_empty());
    assert!(
        !hits.iter().any(|h| h.path.ends_with("pasta.txt")),
        "self must be excluded"
    );
    assert!(
        hits[0].path.ends_with("pizza.txt"),
        "recipe should beat invoice: {:?}",
        hits.iter().map(|h| &h.path).collect::<Vec<_>>()
    );
}

#[test]
fn chunking_respects_size_and_cap() {
    let text = "word ".repeat(20_000);
    let chunks = search::chunk_text(&text);
    assert!(chunks.len() <= 16);
    assert!(chunks.iter().all(|c| c.len() <= 1300));

    let small = search::chunk_text("just a note");
    assert_eq!(small.len(), 1);
}
