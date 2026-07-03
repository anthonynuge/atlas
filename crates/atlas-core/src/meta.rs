//! Metadata extraction: mime (magic bytes via `infer`), image EXIF +
//! dimensions, PDF info, and audio/video facts via `ffprobe` when it is
//! on PATH. Read-only; key facts are also cached into `file_metadata`
//! for future search. Every extractor is best-effort — a corrupt file
//! yields fewer fields, never an error for the whole command.

use std::io::BufReader;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use serde_json::{json, Map, Value};

use crate::error::{AtlasError, Result};
use crate::fsops;
use crate::index;

/// Extract metadata for one file as a JSON object, caching key facts.
pub fn extract(conn: &Connection, path: &Path) -> Result<Value> {
    let path = fsops::absolutize(path)?;
    if !path.is_file() {
        return Err(AtlasError::NotFound(path));
    }
    let (size, mtime) = index::stat(&path)?;
    let row = index::ensure(conn, &path, size, mtime)?;

    let mut out = Map::new();
    out.insert("path".into(), json!(path.to_string_lossy()));
    out.insert("size".into(), json!(size));
    out.insert("mtime".into(), json!(mtime));

    let mime = infer::get_from_path(&path)
        .ok()
        .flatten()
        .map(|t| t.mime_type().to_string());
    if let Some(m) = &mime {
        out.insert("mime".into(), json!(m));
        index::set_mime(conn, row.id, m)?;
    }
    let mime = mime.unwrap_or_default();

    if mime.starts_with("image/") {
        if let Ok((w, h)) = image::image_dimensions(&path) {
            out.insert("dimensions".into(), json!(format!("{w}x{h}")));
            index::set_metadata(conn, row.id, "dimensions", &format!("{w}x{h}"))?;
        }
        if let Some(exif) = read_exif(&path) {
            for (k, v) in &exif {
                index::set_metadata(conn, row.id, k, v)?;
            }
            out.insert(
                "exif".into(),
                Value::Object(exif.into_iter().map(|(k, v)| (k, json!(v))).collect()),
            );
        }
    }

    if mime == "application/pdf" {
        if let Some(pdf) = read_pdf(&path) {
            if let Some(obj) = pdf.as_object() {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        index::set_metadata(conn, row.id, &format!("pdf.{k}"), s)?;
                    } else {
                        index::set_metadata(conn, row.id, &format!("pdf.{k}"), &v.to_string())?;
                    }
                }
            }
            out.insert("pdf".into(), pdf);
        }
    }

    if mime.starts_with("video/") || mime.starts_with("audio/") {
        if let Some(media) = ffprobe(&path) {
            out.insert("media".into(), media);
        }
    }

    Ok(Value::Object(out))
}

fn read_exif(path: &Path) -> Option<Vec<(String, String)>> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let mut out = Vec::new();
    let wanted = [
        (exif::Tag::Make, "camera_make"),
        (exif::Tag::Model, "camera_model"),
        (exif::Tag::DateTimeOriginal, "taken_at"),
        (exif::Tag::FNumber, "f_number"),
        (exif::Tag::ExposureTime, "exposure"),
        (exif::Tag::PhotographicSensitivity, "iso"),
        (exif::Tag::Orientation, "orientation"),
    ];
    for (tag, name) in wanted {
        if let Some(field) = exif.get_field(tag, exif::In::PRIMARY) {
            let value = field.display_value().to_string().trim_matches('"').to_string();
            if !value.is_empty() {
                out.push((name.to_string(), value));
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn read_pdf(path: &Path) -> Option<Value> {
    let doc = lopdf::Document::load(path).ok()?;
    let mut out = Map::new();
    out.insert("pages".into(), json!(doc.get_pages().len()));
    if let Ok(info_obj) = doc.trailer.get(b"Info") {
        let dict = match info_obj {
            lopdf::Object::Reference(id) => {
                doc.get_object(*id).ok().and_then(|o| o.as_dict().ok())
            }
            lopdf::Object::Dictionary(d) => Some(d),
            _ => None,
        };
        if let Some(dict) = dict {
            for (key, label) in [
                (b"Title".as_slice(), "title"),
                (b"Author".as_slice(), "author"),
                (b"Subject".as_slice(), "subject"),
                (b"Producer".as_slice(), "producer"),
            ] {
                if let Ok(obj) = dict.get(key) {
                    if let Ok(bytes) = obj.as_str() {
                        let text = decode_pdf_string(bytes);
                        if !text.trim().is_empty() {
                            out.insert(label.into(), json!(text));
                        }
                    }
                }
            }
        }
    }
    Some(Value::Object(out))
}

/// PDF text strings are UTF-16BE when they start with a BOM, otherwise
/// (approximately) Latin-1.
fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

/// Duration/codec/resolution via ffprobe, if installed. Local subprocess
/// only — no network involved.
fn ffprobe(path: &Path) -> Option<Value> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let parsed: Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut out = Map::new();
    if let Some(duration) = parsed
        .pointer("/format/duration")
        .and_then(|d| d.as_str())
        .and_then(|d| d.parse::<f64>().ok())
    {
        out.insert("duration_s".into(), json!((duration * 10.0).round() / 10.0));
    }
    if let Some(streams) = parsed.get("streams").and_then(|s| s.as_array()) {
        for stream in streams {
            match stream.get("codec_type").and_then(|t| t.as_str()) {
                Some("video") => {
                    if let (Some(w), Some(h)) = (stream.get("width"), stream.get("height")) {
                        out.insert("resolution".into(), json!(format!("{w}x{h}")));
                    }
                    if let Some(c) = stream.get("codec_name") {
                        out.insert("video_codec".into(), c.clone());
                    }
                }
                Some("audio") => {
                    if let Some(c) = stream.get("codec_name") {
                        out.insert("audio_codec".into(), c.clone());
                    }
                }
                _ => {}
            }
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}
