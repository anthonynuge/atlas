//! Phase 5 tests: describe() routing and caching with a fake VLM.
//! The live qwen2.5vl path is validated manually (documented in PLAN).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use atlas_ai::config::OcrSection;
use atlas_ai::{vision, VisionModel};
use atlas_core::{db, AtlasPaths};

struct FakeVlm {
    calls: AtomicUsize,
}

impl VisionModel for FakeVlm {
    fn describe(&self, _image: &Path, _prompt: &str) -> atlas_core::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok("A red circle next to the text ERROR 404.".into())
    }
    fn id(&self) -> String {
        "fake:vlm".into()
    }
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

fn png(dir: &Path, name: &str) -> PathBuf {
    let img = image::GrayImage::from_fn(32, 32, |x, _| image::Luma([(x * 8) as u8]));
    let p = dir.join(name);
    img.save(&p).unwrap();
    p
}

#[test]
fn vlm_caption_is_cached_per_file_version() {
    let f = fixture();
    let img = png(&f.work, "shot.png");
    let vlm = FakeVlm {
        calls: AtomicUsize::new(0),
    };
    let ocr = OcrSection::default(); // no OCR engine -> straight to VLM

    let d1 = vision::describe(&f.conn, &vlm, &ocr, &img, false).unwrap();
    assert!(d1.text.contains("ERROR 404"));
    assert_eq!(vlm.calls.load(Ordering::SeqCst), 1);

    // Second call: served from cache, no new VLM call.
    let d2 = vision::describe(&f.conn, &vlm, &ocr, &img, false).unwrap();
    assert_eq!(d2.text, d1.text);
    assert_eq!(vlm.calls.load(Ordering::SeqCst), 1, "must hit the cache");
}

#[test]
fn ocr_shortcut_skips_vlm_for_text_heavy_screenshots() {
    let f = fixture();
    let img = png(&f.work, "textshot.png");
    // Fake OCR engine: a command that prints plenty of text. `cmd /c echo`
    // on Windows, `echo` elsewhere.
    let long_line = "meeting notes agenda item budget review action points deadline friday ".repeat(3);
    let ocr = OcrSection {
        command: Some(if cfg!(windows) {
            format!("cmd /c echo {long_line}")
        } else {
            format!("echo {long_line}")
        }),
    };
    let vlm = FakeVlm {
        calls: AtomicUsize::new(0),
    };

    let d = vision::describe(&f.conn, &vlm, &ocr, &img, false).unwrap();
    assert_eq!(d.source, "ocr");
    assert!(d.text.contains("meeting notes"));
    assert_eq!(vlm.calls.load(Ordering::SeqCst), 0, "OCR sufficed; no VLM call");

    // --vlm forces the vision model despite OCR.
    let d = vision::describe(&f.conn, &vlm, &ocr, &img, true).unwrap();
    assert_eq!(d.source, "fake:vlm");
    assert_eq!(vlm.calls.load(Ordering::SeqCst), 1);
}
