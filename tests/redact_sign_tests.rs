use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use cutleaf_lib::pdf::{execute_export, ExportPlan, PageExportSpec, SignatureSpec};
use image::{ImageFormat, Rgba, RgbaImage};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};

fn temp_file(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let pid = std::process::id();
    dir.push(format!("cutleaf_redact_{pid}_{name}"));
    dir
}

fn tiny_png_base64() -> String {
    let img = RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 255]));
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    BASE64.encode(buf.into_inner())
}

fn build_secret_pdf_with_annots() -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new("Tj", vec![Object::string_literal("TOP_SECRET_SSN_12345")]),
            Operation::new("ET", vec![]),
        ],
    };
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
    let annot_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "Contents" => Object::string_literal("HIDDEN_NOTE_SECRET"),
        "Rect" => vec![50.into(), 650.into(), 150.into(), 680.into()],
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => content_id,
        "Resources" => resources_id,
        "Annots" => vec![annot_id.into()],
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

#[test]
fn redacted_page_strips_text_and_annots() {
    let src = temp_file("secret.pdf");
    let out = temp_file("redacted.pdf");
    build_secret_pdf_with_annots().save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 0,
            flattened_png_base64: Some(tiny_png_base64()),
            signatures: vec![],
        }],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    let extracted = exported.extract_text(&[1]).unwrap_or_default();
    assert!(!extracted.contains("TOP_SECRET_SSN_12345"));

    let page_id = *exported.get_pages().get(&1).unwrap();
    let page_dict = exported.get_dictionary(page_id).unwrap();
    assert!(!page_dict.has(b"Annots"));

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}

#[test]
fn signature_embedding_adds_xobject_image_to_page() {
    let src = temp_file("sign_src.pdf");
    let out = temp_file("sign_out.pdf");
    build_secret_pdf_with_annots().save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 0,
            flattened_png_base64: None,
            signatures: vec![SignatureSpec {
                image_png_base64: tiny_png_base64(),
                x: 0.5,
                y: 0.8,
                width: 0.2,
                height: 0.1,
            }],
        }],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    let page_id = *exported.get_pages().get(&1).unwrap();
    let page_dict = exported.get_dictionary(page_id).unwrap();
    let res_id = page_dict.get(b"Resources").unwrap().as_reference().unwrap();
    let res_dict = exported.get_dictionary(res_id).unwrap();
    let xobj = res_dict.get(b"XObject").unwrap().as_dict().unwrap();
    assert!(xobj.has(b"CutleafSig0"));

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}

#[test]
fn redacted_rotated_page_swaps_mediabox_dimensions() {
    let src = temp_file("rot_secret.pdf");
    let out = temp_file("rot_redacted.pdf");
    build_secret_pdf_with_annots().save(&src).unwrap();

    // 612x792 rotated 90 degrees becomes 792x612
    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 90,
            flattened_png_base64: Some(tiny_png_base64()),
            signatures: vec![],
        }],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    let page_id = *exported.get_pages().get(&1).unwrap();
    let mb = exported
        .get_dictionary(page_id)
        .unwrap()
        .get(b"MediaBox")
        .unwrap()
        .as_array()
        .unwrap();
    let w = mb[2]
        .as_float()
        .unwrap_or_else(|_| mb[2].as_i64().unwrap() as f32);
    let h = mb[3]
        .as_float()
        .unwrap_or_else(|_| mb[3].as_i64().unwrap() as f32);
    assert!(
        (w - 792.0).abs() < 0.1,
        "expected swapped width 792, got {w}"
    );
    assert!(
        (h - 612.0).abs() < 0.1,
        "expected swapped height 612, got {h}"
    );

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}

#[test]
fn signature_on_rotated_page_wraps_contents_and_transforms_cm() {
    let src = temp_file("rot_sign_src.pdf");
    let out = temp_file("rot_sign_out.pdf");
    build_secret_pdf_with_annots().save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 90,
            flattened_png_base64: None,
            signatures: vec![SignatureSpec {
                image_png_base64: tiny_png_base64(),
                x: 0.5,
                y: 0.8,
                width: 0.2,
                height: 0.1,
            }],
        }],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    let page_id = *exported.get_pages().get(&1).unwrap();
    let contents = exported
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Contents")
        .unwrap()
        .as_array()
        .unwrap();
    // Expect prepended `q` wrapper, original content, `Q` wrapper + overlay
    assert!(contents.len() >= 3);

    let overlay_id = contents.last().unwrap().as_reference().unwrap();
    let overlay_stream = exported
        .get_object(overlay_id)
        .unwrap()
        .as_stream()
        .unwrap();
    let decoded = Content::decode(&overlay_stream.content).unwrap();
    let cm_op = decoded
        .operations
        .iter()
        .find(|op| op.operator == "cm")
        .expect("cm operator must exist");
    // For 90 degree rotation, off-diagonal terms (b, c) must be non-zero
    let a = cm_op.operands[0].as_float().unwrap_or(0.0);
    let b = cm_op.operands[1].as_float().unwrap_or(0.0);
    assert!(
        a.abs() < 0.01 && b.abs() > 0.1,
        "expected rotated cm matrix, got a={a}, b={b}"
    );

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}
