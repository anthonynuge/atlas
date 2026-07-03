//! Phase 3 tests. Model-dependent logic runs against a scripted fake
//! TextModel; extraction runs against real files. Live Ollama is
//! exercised manually (see docs), never required by the suite.

use std::fs;
use std::path::PathBuf;

use atlas_ai::config::OcrSection;
use atlas_ai::{classify, extract, naming, TextModel};
use atlas_core::{db, AtlasPaths};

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

struct FakeModel(&'static str);
impl TextModel for FakeModel {
    fn generate(&self, _system: &str, _prompt: &str) -> atlas_core::Result<String> {
        Ok(self.0.to_string())
    }
    fn id(&self) -> String {
        "fake:test".into()
    }
}

#[test]
fn plain_text_extraction_is_cached() {
    let f = fixture();
    let p = f.work.join("notes.md");
    fs::write(&p, "# Quarterly Report\nRevenue was fine.").unwrap();
    let ocr = OcrSection::default();

    let first = extract::text(&f.conn, &ocr, &p).unwrap();
    assert_eq!(first.kind, "text");
    assert!(first.content.contains("Quarterly"));

    let n: i64 = f
        .conn
        .query_row("SELECT COUNT(*) FROM extractions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);

    // Second call hits the cache (same row, not a second one).
    extract::text(&f.conn, &ocr, &p).unwrap();
    let n: i64 = f
        .conn
        .query_row("SELECT COUNT(*) FROM extractions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn binary_files_are_rejected_not_garbled() {
    let f = fixture();
    let p = f.work.join("blob.xyz");
    fs::write(&p, [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
    let err = extract::text(&f.conn, &OcrSection::default(), &p).unwrap_err();
    assert!(err.to_string().contains("binary"), "{err}");
}

#[test]
fn image_ocr_without_engine_gives_actionable_error() {
    let f = fixture();
    // Tiny valid PNG via the image crate is overkill; magic bytes suffice
    // for infer to say image/png.
    let p = f.work.join("shot.png");
    fs::write(&p, b"\x89PNG\r\n\x1a\n0000000000").unwrap();
    let err = extract::text(&f.conn, &OcrSection::default(), &p).unwrap_err();
    assert!(err.to_string().contains("config.toml"), "{err}");
}

#[test]
fn suggestion_parsing_handles_json_and_prose() {
    let parsed = naming::parse_suggestions(r#"["invoice-acme-2026-06", "acme-june-invoice"]"#);
    assert_eq!(parsed[0], "invoice-acme-2026-06");

    let parsed = naming::parse_suggestions(
        "Here are ideas:\n- Invoice ACME June!\n* acme_invoice.pdf\n",
    );
    assert!(parsed.contains(&"invoice-acme-june".to_string()), "{parsed:?}");
    assert!(parsed.contains(&"acme-invoice".to_string()), "{parsed:?}");

    // Fenced JSON still parses via bracket search.
    let parsed = naming::parse_suggestions("```json\n[\"tax-return-2025\"]\n```");
    assert_eq!(parsed, vec!["tax-return-2025"]);

    // Real qwen2.5:7b output: one bracketed name per line (pseudo-JSON).
    let parsed = naming::parse_suggestions(
        "[invoice-acme-tools-2026]\n[acme-invoice-n-2026]\n[20260612-acme-invoice]",
    );
    assert_eq!(
        parsed,
        vec![
            "invoice-acme-tools-2026",
            "acme-invoice-n-2026",
            "20260612-acme-invoice"
        ]
    );
}

#[test]
fn sanitize_strips_paths_extensions_and_junk() {
    assert_eq!(naming::sanitize_stem("../../etc/passwd"), "passwd");
    assert_eq!(naming::sanitize_stem("Report FINAL (2).docx"), "report-final-2");
    assert_eq!(naming::sanitize_stem("--weird--"), "weird");
    assert_eq!(naming::sanitize_stem(""), "");
    let long = "x".repeat(300);
    assert!(naming::sanitize_stem(&long).len() <= 80);
}

#[test]
fn suggest_appends_original_extension() {
    let f = fixture();
    let p = f.work.join("scan_001.txt");
    fs::write(&p, "ACME Corp Invoice #442 June 2026 total $1,200").unwrap();
    let model = FakeModel(r#"["acme-invoice-442-june-2026", "acme-442"]"#);
    let names =
        naming::suggest(&model, &f.conn, &OcrSection::default(), &p, 2).unwrap();
    assert_eq!(names[0], "acme-invoice-442-june-2026.txt");
    assert_eq!(names[1], "acme-442.txt");
}

#[test]
fn classify_persists_and_fuzzy_matches() {
    let f = fixture();
    let p = f.work.join("receipt.txt");
    fs::write(&p, "STORE RECEIPT total 9.99 thank you").unwrap();
    let labels = vec!["invoices".to_string(), "receipts".to_string()];

    // Chatty output containing exactly one label still matches.
    let model = FakeModel("I would say this is clearly one of the receipts.");
    let c = classify::classify(&model, &f.conn, &OcrSection::default(), &p, &labels).unwrap();
    assert_eq!(c.label, "receipts");

    let stored: String = f
        .conn
        .query_row("SELECT label FROM classifications", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, "receipts");
}

#[test]
fn classify_rejects_ambiguous_or_alien_answers() {
    let labels = vec!["invoices".to_string(), "receipts".to_string()];
    assert_eq!(classify::match_label("receipts", &labels).unwrap(), "receipts");
    assert_eq!(classify::match_label("\"Invoices\".", &labels).unwrap(), "invoices");
    assert!(classify::match_label("invoices or receipts", &labels).is_none());
    assert!(classify::match_label("bananas", &labels).is_none());
}
