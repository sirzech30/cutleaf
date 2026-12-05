use std::path::Path;

use lopdf::encryption::DecryptionError;
use lopdf::{Document, Error as LopdfError, LoadOptions, Object, ObjectId};
use serde::Serialize;

use crate::pdf::error::PdfError;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfPageInfo {
    pub index: u32,
    pub width_pt: f32,
    pub height_pt: f32,
    pub rotation: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfInspectResult {
    pub path: String,
    pub page_count: u32,
    pub pages: Vec<PdfPageInfo>,
    pub was_encrypted: bool,
}

/// Loads a PDF from disk and decrypts it if encrypted.
/// Returns `(Document, was_encrypted)`.
pub fn load_pdf_with_password(
    path: &Path,
    password: Option<&str>,
) -> Result<(Document, bool), PdfError> {
    let bytes = std::fs::read(path).map_err(|source| PdfError::ReadFailed {
        path: path.display().to_string(),
        source,
    })?;

    let doc =
        Document::load_mem(&bytes).map_err(|err| PdfError::InvalidDocument(err.to_string()))?;
    if !doc.is_encrypted() {
        return Ok((doc, false));
    }

    let pw = match password {
        Some(p) if !p.is_empty() => p,
        _ => return Err(PdfError::NeedsPassword),
    };

    let decrypted = Document::load_mem_with_options(&bytes, LoadOptions::with_password(pw))
        .map_err(|err| match err {
            LopdfError::Decryption(DecryptionError::IncorrectPassword) => PdfError::InvalidPassword,
            other => {
                let msg = other.to_string();
                if msg.to_lowercase().contains("password") {
                    PdfError::InvalidPassword
                } else {
                    PdfError::InvalidDocument(msg)
                }
            }
        })?;

    Ok((decrypted, true))
}

/// Inspects a PDF file and returns its page count, dimensions, and encryption status.
pub fn inspect_pdf_file(path: &Path, password: Option<&str>) -> Result<PdfInspectResult, PdfError> {
    let (doc, was_encrypted) = load_pdf_with_password(path, password)?;
    let page_map = doc.get_pages();

    let mut pages = Vec::with_capacity(page_map.len());
    for (idx, (_, page_id)) in page_map.iter().enumerate() {
        let (width_pt, height_pt) = read_page_dimensions(&doc, *page_id);
        let rotation = read_page_rotation(&doc, *page_id);
        pages.push(PdfPageInfo {
            index: idx as u32,
            width_pt,
            height_pt,
            rotation,
        });
    }

    Ok(PdfInspectResult {
        path: path.display().to_string(),
        page_count: pages.len() as u32,
        pages,
        was_encrypted,
    })
}

fn read_page_dimensions(doc: &Document, mut page_id: ObjectId) -> (f32, f32) {
    let fallback = (612.0, 792.0);
    for _ in 0..32 {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return fallback;
        };
        let media_box = page_dict
            .get(b"CropBox")
            .or_else(|_| page_dict.get(b"MediaBox"));
        if let Ok(Object::Array(arr)) = media_box {
            if arr.len() >= 4 {
                let x0 = obj_to_f32(&arr[0]).unwrap_or(0.0);
                let y0 = obj_to_f32(&arr[1]).unwrap_or(0.0);
                let x1 = obj_to_f32(&arr[2]).unwrap_or(612.0);
                let y1 = obj_to_f32(&arr[3]).unwrap_or(792.0);
                return ((x1 - x0).abs().max(1.0), (y1 - y0).abs().max(1.0));
            }
        }
        if let Ok(Object::Reference(parent_id)) = page_dict.get(b"Parent") {
            page_id = *parent_id;
        } else {
            break;
        }
    }
    fallback
}

fn read_page_rotation(doc: &Document, mut page_id: ObjectId) -> i32 {
    for _ in 0..32 {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return 0;
        };
        if let Ok(Object::Integer(deg)) = page_dict.get(b"Rotate") {
            return ((*deg % 360) + 360) as i32 % 360;
        }
        if let Ok(Object::Reference(parent_id)) = page_dict.get(b"Parent") {
            page_id = *parent_id;
        } else {
            break;
        }
    }
    0
}

fn obj_to_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(n) => Some(*n as f32),
        Object::Real(n) => Some(*n),
        _ => None,
    }
}
