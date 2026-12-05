use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use image::GenericImageView as _;
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::pdf::compress::compress_document;
use crate::pdf::error::PdfError;
use crate::pdf::inspect::load_pdf_with_password;
use crate::pdf::outlines::{attach_outlines, collect_surviving_outlines, RemappedOutlineItem};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureSpec {
    pub image_png_base64: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageExportSpec {
    pub source_path: String,
    pub source_page_index: u32,
    pub rotation_delta: i32,
    pub flattened_png_base64: Option<String>,
    pub signatures: Vec<SignatureSpec>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPlan {
    pub pages: Vec<PageExportSpec>,
    pub passwords: HashMap<String, String>,
    pub output_path: String,
    pub compress: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    pub output_path: String,
    pub page_count: u32,
    pub original_bytes: u64,
    pub final_bytes: u64,
}

/// Executes a single-file PDF export (merge, extract, rotate, redact-flatten, sign, compress).
pub fn execute_export(plan: &ExportPlan) -> Result<ExportSummary, PdfError> {
    if plan.pages.is_empty() {
        return Err(PdfError::InvalidDocument(
            "cannot export an empty workspace".to_string(),
        ));
    }

    let out_path = PathBuf::from(&plan.output_path);
    let out_canon = canonical_or_raw(&out_path);

    let mut source_docs: HashMap<String, Document> = HashMap::new();
    let mut source_page_lists: HashMap<String, Vec<ObjectId>> = HashMap::new();
    let mut original_bytes: u64 = 0;

    for page in &plan.pages {
        let src_canon = canonical_or_raw(Path::new(&page.source_path));
        if src_canon == out_canon {
            return Err(PdfError::SamePathConflict(plan.output_path.clone()));
        }

        if !source_docs.contains_key(&page.source_path) {
            let src_path = Path::new(&page.source_path);
            let meta_len = std::fs::metadata(src_path).map(|m| m.len()).unwrap_or(0);
            original_bytes = original_bytes.saturating_add(meta_len);

            let pw = plan.passwords.get(&page.source_path).map(String::as_str);
            let (doc, _) = load_pdf_with_password(src_path, pw)?;
            let ordered_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
            source_page_lists.insert(page.source_path.clone(), ordered_ids);
            source_docs.insert(page.source_path.clone(), doc);
        }
    }

    execute_export_with_loaded(plan, &source_docs, &source_page_lists, original_bytes)
}

/// Executes an export using pre-loaded and already-decrypted source documents.
pub fn execute_export_with_loaded(
    plan: &ExportPlan,
    source_docs: &HashMap<String, Document>,
    source_page_lists: &HashMap<String, Vec<ObjectId>>,
    original_bytes: u64,
) -> Result<ExportSummary, PdfError> {
    let out_path = PathBuf::from(&plan.output_path);
    let out_canon = canonical_or_raw(&out_path);
    for page in &plan.pages {
        if canonical_or_raw(Path::new(&page.source_path)) == out_canon {
            return Err(PdfError::SamePathConflict(plan.output_path.clone()));
        }
    }

    let mut out_doc = Document::with_version("1.7");
    let pages_root_id = out_doc.new_object_id();
    let mut new_page_ids: Vec<ObjectId> = Vec::with_capacity(plan.pages.len());

    // Track (source_path -> map<old_page_id, new_page_id>) for outline remapping
    let mut page_id_maps: HashMap<String, HashMap<ObjectId, ObjectId>> = HashMap::new();

    for spec in &plan.pages {
        let src_doc = source_docs.get(&spec.source_path).ok_or_else(|| {
            PdfError::InvalidDocument("missing loaded source document".to_string())
        })?;
        let src_pages = source_page_lists
            .get(&spec.source_path)
            .ok_or_else(|| PdfError::InvalidDocument("missing source page list".to_string()))?;
        let old_page_id = *src_pages
            .get(spec.source_page_index as usize)
            .ok_or_else(|| {
                PdfError::InvalidDocument(format!(
                    "page index {} out of range for '{}'",
                    spec.source_page_index, spec.source_path
                ))
            })?;

        let new_page_id = if let Some(ref flattened_b64) = spec.flattened_png_base64 {
            let (_, _, w_pt, h_pt) = read_source_page_rect(src_doc, old_page_id);
            let src_rot = read_source_page_rotation(src_doc, old_page_id);
            let effective_rot = (src_rot + spec.rotation_delta).rem_euclid(360);
            let (target_w, target_h) = if effective_rot == 90 || effective_rot == 270 {
                (h_pt, w_pt)
            } else {
                (w_pt, h_pt)
            };
            build_flattened_raster_page(
                &mut out_doc,
                pages_root_id,
                flattened_b64,
                target_w,
                target_h,
            )?
        } else {
            let mut copied_page_id =
                copy_page_to_doc(src_doc, old_page_id, &mut out_doc, pages_root_id)?;
            apply_rotation_delta(&mut out_doc, copied_page_id, spec.rotation_delta);
            if !spec.signatures.is_empty() {
                embed_signatures_on_page(&mut out_doc, &mut copied_page_id, &spec.signatures)?;
            }
            copied_page_id
        };

        new_page_ids.push(new_page_id);
        page_id_maps
            .entry(spec.source_path.clone())
            .or_default()
            .insert(old_page_id, new_page_id);
    }

    let kids: Vec<Object> = new_page_ids.iter().map(|id| (*id).into()).collect();
    out_doc.objects.insert(
        pages_root_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => new_page_ids.len() as i64,
        }),
    );

    // Remap surviving /Outlines from each source document in deterministic order
    let mut all_outlines: Vec<RemappedOutlineItem> = Vec::new();
    let mut seen_sources: Vec<String> = Vec::new();
    for spec in &plan.pages {
        if !seen_sources.contains(&spec.source_path) {
            seen_sources.push(spec.source_path.clone());
        }
    }
    for src_path in &seen_sources {
        if let (Some(src_doc), Some(id_map)) =
            (source_docs.get(src_path), page_id_maps.get(src_path))
        {
            all_outlines.extend(collect_surviving_outlines(src_doc, id_map));
        }
    }

    let mut catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_root_id,
    };
    if let Some(outlines_id) = attach_outlines(&mut out_doc, &all_outlines) {
        catalog.set("Outlines", outlines_id);
    }

    let catalog_id = out_doc.add_object(catalog);
    out_doc.trailer.set("Root", catalog_id);

    if plan.compress {
        compress_document(&mut out_doc);
    }

    write_document_atomic(&mut out_doc, &out_path)?;
    let final_bytes = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);

    Ok(ExportSummary {
        output_path: plan.output_path.clone(),
        page_count: new_page_ids.len() as u32,
        original_bytes,
        final_bytes,
    })
}

pub fn write_document_atomic(doc: &mut Document, out_path: &Path) -> Result<(), PdfError> {
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| PdfError::WriteFailed {
                path: out_path.display().to_string(),
                source,
            })?;
        }
    }

    let file_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export.pdf");
    let temp_path =
        out_path.with_file_name(format!(".cutleaf_tmp_{}_{}", std::process::id(), file_name));

    doc.save(&temp_path).map_err(|err| PdfError::WriteFailed {
        path: temp_path.display().to_string(),
        source: std::io::Error::other(err.to_string()),
    })?;

    std::fs::rename(&temp_path, out_path).map_err(|source| {
        let _ = std::fs::remove_file(&temp_path);
        PdfError::WriteFailed {
            path: out_path.display().to_string(),
            source,
        }
    })?;

    Ok(())
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn copy_page_to_doc(
    src_doc: &Document,
    src_page_id: ObjectId,
    dst_doc: &mut Document,
    dst_pages_root: ObjectId,
) -> Result<ObjectId, PdfError> {
    let mut id_map: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
    let new_page_id = copy_object_recursive(src_doc, src_page_id, dst_doc, &mut id_map, true)?;

    // Ensure Parent points to the new Pages root and inherit MediaBox/Resources/Rotate if needed
    let inherited_box = read_inherited_box(src_doc, src_page_id);
    let inherited_res = read_inherited_resources(src_doc, src_page_id, dst_doc, &mut id_map)?;
    let inherited_rot = read_source_page_rotation(src_doc, src_page_id);

    if let Ok(page_dict) = dst_doc.get_dictionary_mut(new_page_id) {
        page_dict.set("Parent", dst_pages_root);
        if !page_dict.has(b"MediaBox") {
            if let Some(mb) = inherited_box {
                page_dict.set("MediaBox", mb);
            }
        }
        if !page_dict.has(b"Resources") {
            if let Some(res) = inherited_res {
                page_dict.set("Resources", res);
            }
        }
        if !page_dict.has(b"Rotate") && inherited_rot != 0 {
            page_dict.set("Rotate", i64::from(inherited_rot));
        }
    }

    Ok(new_page_id)
}

fn copy_object_recursive(
    src_doc: &Document,
    src_id: ObjectId,
    dst_doc: &mut Document,
    id_map: &mut BTreeMap<ObjectId, ObjectId>,
    is_page_root: bool,
) -> Result<ObjectId, PdfError> {
    if let Some(&existing) = id_map.get(&src_id) {
        return Ok(existing);
    }

    let new_id = dst_doc.new_object_id();
    id_map.insert(src_id, new_id);

    let obj = src_doc
        .get_object(src_id)
        .map_err(|err| PdfError::InvalidDocument(err.to_string()))?
        .clone();

    let transformed = rewrite_object_refs(src_doc, obj, dst_doc, id_map, is_page_root)?;
    dst_doc.objects.insert(new_id, transformed);
    Ok(new_id)
}

fn rewrite_object_refs(
    src_doc: &Document,
    obj: Object,
    dst_doc: &mut Document,
    id_map: &mut BTreeMap<ObjectId, ObjectId>,
    is_page_root: bool,
) -> Result<Object, PdfError> {
    match obj {
        Object::Reference(ref_id) => {
            if !is_page_root && is_page_or_pages_node(src_doc, ref_id) {
                return Ok(Object::Null);
            }
            let mapped = copy_object_recursive(src_doc, ref_id, dst_doc, id_map, false)?;
            Ok(Object::Reference(mapped))
        }
        Object::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(rewrite_object_refs(src_doc, item, dst_doc, id_map, false)?);
            }
            Ok(Object::Array(out))
        }
        Object::Dictionary(dict) => {
            let mut out = Dictionary::new();
            let is_annot = dict.get(b"Type").ok().and_then(|o| o.as_name().ok()) == Some(b"Annot")
                || dict.has(b"Subtype");
            for (k, v) in dict.iter() {
                if is_page_root && k.as_slice() == b"Parent" {
                    continue;
                }
                if is_annot && k.as_slice() == b"P" {
                    continue;
                }
                let rewritten = rewrite_object_refs(src_doc, v.clone(), dst_doc, id_map, false)?;
                out.set(k.clone(), rewritten);
            }
            Ok(Object::Dictionary(out))
        }
        Object::Stream(stream) => {
            let mut out_dict = Dictionary::new();
            for (k, v) in stream.dict.iter() {
                let rewritten = rewrite_object_refs(src_doc, v.clone(), dst_doc, id_map, false)?;
                out_dict.set(k.clone(), rewritten);
            }
            Ok(Object::Stream(Stream::new(out_dict, stream.content)))
        }
        other => Ok(other),
    }
}

fn is_page_or_pages_node(doc: &Document, id: ObjectId) -> bool {
    let Ok(dict) = doc.get_dictionary(id) else {
        return false;
    };
    matches!(
        dict.get(b"Type").ok().and_then(|o| o.as_name().ok()),
        Some(b"Page") | Some(b"Pages")
    )
}

fn read_inherited_box(doc: &Document, mut page_id: ObjectId) -> Option<Object> {
    for _ in 0..32 {
        let dict = doc.get_dictionary(page_id).ok()?;
        if let Ok(cb) = dict.get(b"CropBox") {
            return Some(cb.clone());
        }
        if let Ok(mb) = dict.get(b"MediaBox") {
            return Some(mb.clone());
        }
        if let Ok(Object::Reference(parent_id)) = dict.get(b"Parent") {
            page_id = *parent_id;
        } else {
            break;
        }
    }
    None
}

fn read_source_page_rotation(doc: &Document, mut page_id: ObjectId) -> i32 {
    for _ in 0..32 {
        let Ok(dict) = doc.get_dictionary(page_id) else {
            return 0;
        };
        if let Ok(Object::Integer(deg)) = dict.get(b"Rotate") {
            return ((*deg % 360) + 360) as i32 % 360;
        }
        if let Ok(Object::Reference(parent_id)) = dict.get(b"Parent") {
            page_id = *parent_id;
        } else {
            break;
        }
    }
    0
}

fn read_inherited_resources(
    src_doc: &Document,
    mut page_id: ObjectId,
    dst_doc: &mut Document,
    id_map: &mut BTreeMap<ObjectId, ObjectId>,
) -> Result<Option<Object>, PdfError> {
    for _ in 0..32 {
        let Ok(dict) = src_doc.get_dictionary(page_id) else {
            break;
        };
        if let Ok(res) = dict.get(b"Resources") {
            let rewritten = rewrite_object_refs(src_doc, res.clone(), dst_doc, id_map, false)?;
            return Ok(Some(rewritten));
        }
        if let Ok(Object::Reference(parent_id)) = dict.get(b"Parent") {
            page_id = *parent_id;
        } else {
            break;
        }
    }
    Ok(None)
}

fn read_source_page_rect(doc: &Document, page_id: ObjectId) -> (f32, f32, f32, f32) {
    let fallback = (0.0, 0.0, 612.0, 792.0);
    let Some(Object::Array(arr)) = read_inherited_box(doc, page_id) else {
        return fallback;
    };
    if arr.len() < 4 {
        return fallback;
    }
    let to_f32 = |o: &Object| -> Option<f32> {
        match o {
            Object::Integer(n) => Some(*n as f32),
            Object::Real(n) => Some(*n),
            _ => None,
        }
    };
    let x0 = to_f32(&arr[0]).unwrap_or(0.0);
    let y0 = to_f32(&arr[1]).unwrap_or(0.0);
    let x1 = to_f32(&arr[2]).unwrap_or(612.0);
    let y1 = to_f32(&arr[3]).unwrap_or(792.0);
    let min_x = x0.min(x1);
    let min_y = y0.min(y1);
    (
        min_x,
        min_y,
        (x1 - x0).abs().max(1.0),
        (y1 - y0).abs().max(1.0),
    )
}

fn apply_rotation_delta(doc: &mut Document, page_id: ObjectId, delta: i32) {
    if delta % 360 == 0 {
        return;
    }
    if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
        let current = match page_dict.get(b"Rotate") {
            Ok(Object::Integer(n)) => *n as i32,
            _ => 0,
        };
        let next = (((current + delta) % 360) + 360) % 360;
        page_dict.set("Rotate", i64::from(next));
    }
}

fn build_flattened_raster_page(
    dst_doc: &mut Document,
    pages_root_id: ObjectId,
    png_base64: &str,
    width_pt: f32,
    height_pt: f32,
) -> Result<ObjectId, PdfError> {
    let png_bytes = BASE64
        .decode(png_base64)
        .map_err(|err| PdfError::InvalidDocument(format!("invalid redaction PNG base64: {err}")))?;
    let img = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
        .map_err(|err| PdfError::InvalidDocument(format!("invalid redaction PNG: {err}")))?;
    let (px_w, px_h) = img.dimensions();
    let rgb = img.to_rgb8().into_raw();

    let img_id = dst_doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(px_w),
            "Height" => i64::from(px_h),
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        rgb,
    ));

    let content = Content {
        operations: vec![
            Operation::new("q", vec![]),
            Operation::new(
                "cm",
                vec![
                    width_pt.into(),
                    0.into(),
                    0.into(),
                    height_pt.into(),
                    0.into(),
                    0.into(),
                ],
            ),
            Operation::new("Do", vec!["ImRedacted".into()]),
            Operation::new("Q", vec![]),
        ],
    };
    let encoded_content = content
        .encode()
        .map_err(|err| PdfError::InvalidDocument(err.to_string()))?;
    let content_id = dst_doc.add_object(Stream::new(dictionary! {}, encoded_content));

    let resources_id = dst_doc.add_object(dictionary! {
        "XObject" => dictionary! {
            "ImRedacted" => img_id,
        },
    });

    // Note: intentionally no /Annots or /AcroForm references on flattened redacted pages
    let page_id = dst_doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_root_id,
        "MediaBox" => vec![0.into(), 0.into(), width_pt.into(), height_pt.into()],
        "Contents" => content_id,
        "Resources" => resources_id,
    });

    Ok(page_id)
}

fn embed_signatures_on_page(
    doc: &mut Document,
    page_id: &mut ObjectId,
    signatures: &[SignatureSpec],
) -> Result<(), PdfError> {
    let (x0, y0, page_w, page_h) = read_source_page_rect(doc, *page_id);
    let effective_rot = read_source_page_rotation(doc, *page_id);
    let mut xobj_entries = Vec::new();
    let mut ops = Vec::new();

    for (idx, sig) in signatures.iter().enumerate() {
        let png_bytes = BASE64
            .decode(&sig.image_png_base64)
            .map_err(|err| PdfError::InvalidDocument(format!("invalid signature base64: {err}")))?;
        let img = image::load_from_memory_with_format(&png_bytes, image::ImageFormat::Png)
            .map_err(|err| PdfError::InvalidDocument(format!("invalid signature PNG: {err}")))?;
        let (px_w, px_h) = img.dimensions();
        let rgba = img.to_rgba8();

        let total_px = (px_w as usize).saturating_mul(px_h as usize);
        let mut rgb = Vec::with_capacity(total_px.saturating_mul(3));
        let mut alpha = Vec::with_capacity(total_px);
        for pixel in rgba.pixels() {
            rgb.push(pixel[0]);
            rgb.push(pixel[1]);
            rgb.push(pixel[2]);
            alpha.push(pixel[3]);
        }

        let smask_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(px_w),
                "Height" => i64::from(px_h),
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            alpha,
        ));

        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(px_w),
                "Height" => i64::from(px_h),
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "SMask" => smask_id,
            },
            rgb,
        ));

        let name = format!("CutleafSig{idx}");
        xobj_entries.push((name.clone(), img_id));

        let cm_vals: [f32; 6] = match effective_rot {
            90 => [
                0.0,
                sig.width * page_h,
                -sig.height * page_w,
                0.0,
                x0 + (sig.y + sig.height) * page_w,
                y0 + sig.x * page_h,
            ],
            180 => [
                -sig.width * page_w,
                0.0,
                0.0,
                -sig.height * page_h,
                x0 + (1.0 - sig.x) * page_w,
                y0 + (sig.y + sig.height) * page_h,
            ],
            270 => [
                0.0,
                -sig.width * page_h,
                sig.height * page_w,
                0.0,
                x0 + (1.0 - sig.y - sig.height) * page_w,
                y0 + (1.0 - sig.x) * page_h,
            ],
            _ => [
                sig.width * page_w,
                0.0,
                0.0,
                sig.height * page_h,
                x0 + sig.x * page_w,
                y0 + (1.0 - sig.y - sig.height) * page_h,
            ],
        };

        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new(
            "cm",
            cm_vals.into_iter().map(Object::from).collect(),
        ));
        ops.push(Operation::new("Do", vec![name.into()]));
        ops.push(Operation::new("Q", vec![]));
    }

    let overlay_bytes = Content { operations: ops }
        .encode()
        .map_err(|err| PdfError::InvalidDocument(err.to_string()))?;
    let overlay_id = doc.add_object(Stream::new(dictionary! {}, overlay_bytes));
    let q_push_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
    let q_pop_id = doc.add_object(Stream::new(dictionary! {}, b"\nQ\n".to_vec()));

    // Attach signature XObjects to page Resources
    let res_obj_opt = doc
        .get_dictionary(*page_id)
        .ok()
        .and_then(|d| d.get(b"Resources").ok().cloned());

    let res_id = match res_obj_opt {
        Some(Object::Reference(id)) => id,
        Some(Object::Dictionary(dict)) => doc.add_object(dict),
        _ => doc.add_object(Dictionary::new()),
    };

    let existing_xobj = doc
        .get_dictionary(res_id)
        .ok()
        .and_then(|d| d.get(b"XObject").ok().cloned());
    let mut xobj_dict = match existing_xobj {
        Some(Object::Dictionary(d)) => d,
        Some(Object::Reference(id)) => doc.get_dictionary(id).cloned().unwrap_or_default(),
        _ => Dictionary::new(),
    };
    for (name, id) in xobj_entries {
        xobj_dict.set(name, id);
    }
    if let Ok(res_dict) = doc.get_dictionary_mut(res_id) {
        res_dict.set("XObject", xobj_dict);
    }

    if let Ok(page_dict) = doc.get_dictionary_mut(*page_id) {
        page_dict.set("Resources", res_id);
        let existing_contents = page_dict.get(b"Contents").ok().cloned();
        let new_contents = match existing_contents {
            Some(Object::Array(mut arr)) => {
                let mut wrapped = Vec::with_capacity(arr.len() + 3);
                wrapped.push(q_push_id.into());
                wrapped.append(&mut arr);
                wrapped.push(q_pop_id.into());
                wrapped.push(overlay_id.into());
                Object::Array(wrapped)
            }
            Some(Object::Reference(id)) => Object::Array(vec![
                q_push_id.into(),
                id.into(),
                q_pop_id.into(),
                overlay_id.into(),
            ]),
            _ => Object::Reference(overlay_id),
        };
        page_dict.set("Contents", new_contents);
    }

    Ok(())
}
