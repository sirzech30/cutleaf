use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use cutleaf_lib::pdf::{execute_export, ExportPlan, PageExportSpec, PdfError};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};

fn temp_file(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let pid = std::process::id();
    dir.push(format!("cutleaf_export_{pid}_{name}"));
    dir
}

fn build_pdf_with_outlines(num_pages: u32, repetitive_padding: usize) -> Document {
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

    let mut page_ids = Vec::new();
    for i in 0..num_pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 12.into()]),
            Operation::new("Td", vec![50.into(), 700.into()]),
            Operation::new(
                "Tj",
                vec![Object::string_literal(format!("Doc Page {}", i + 1))],
            ),
            Operation::new("ET", vec![]),
        ];
        for _ in 0..repetitive_padding {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new("Td", vec![10.into(), 10.into()]));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal("REPETITIVE_UNCOMPRESSED_TEXT_BLOCK")],
            ));
            ops.push(Operation::new("ET", vec![]));
        }
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => resources_id,
        });
        page_ids.push(page_id);
    }

    let kids: Vec<Object> = page_ids.iter().map(|id| (*id).into()).collect();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => i64::from(num_pages),
        }),
    );

    // Build /Outlines with 1 item per page
    let outlines_id = doc.new_object_id();
    let mut item_ids = Vec::new();
    for (idx, page_id) in page_ids.iter().enumerate() {
        let item_id = doc.new_object_id();
        item_ids.push((item_id, *page_id, format!("Chapter {}", idx + 1)));
    }
    let len = item_ids.len();
    for i in 0..len {
        let (id, page_id, ref title) = item_ids[i];
        let mut dict = dictionary! {
            "Title" => Object::string_literal(title.as_str()),
            "Parent" => outlines_id,
            "Dest" => vec![page_id.into(), "Fit".into()],
        };
        if i > 0 {
            dict.set("Prev", item_ids[i - 1].0);
        }
        if i + 1 < len {
            dict.set("Next", item_ids[i + 1].0);
        }
        doc.objects.insert(id, Object::Dictionary(dict));
    }
    if !item_ids.is_empty() {
        doc.objects.insert(
            outlines_id,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines",
                "First" => item_ids[0].0,
                "Last" => item_ids[len - 1].0,
                "Count" => len as i64,
            }),
        );
    }

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => outlines_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc
}

#[test]
fn merge_two_pdfs_in_custom_order_preserves_pages_and_rotation() {
    let path_a = temp_file("merge_a.pdf");
    let path_b = temp_file("merge_b.pdf");
    let out_path = temp_file("merge_out.pdf");

    build_pdf_with_outlines(2, 0).save(&path_a).unwrap();
    build_pdf_with_outlines(1, 0).save(&path_b).unwrap();

    let plan = ExportPlan {
        pages: vec![
            PageExportSpec {
                source_path: path_b.display().to_string(),
                source_page_index: 0,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
            PageExportSpec {
                source_path: path_a.display().to_string(),
                source_page_index: 1,
                rotation_delta: 90,
                flattened_png_base64: None,
                signatures: vec![],
            },
            PageExportSpec {
                source_path: path_a.display().to_string(),
                source_page_index: 0,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
        ],
        passwords: HashMap::new(),
        output_path: out_path.display().to_string(),
        compress: false,
    };

    let summary = execute_export(&plan).expect("merge export should succeed");
    assert_eq!(summary.page_count, 3);

    let exported = Document::load(&out_path).unwrap();
    let pages = exported.get_pages();
    assert_eq!(pages.len(), 3);
    let page2_id = pages.get(&2).copied().unwrap();
    let rotate = exported
        .get_dictionary(page2_id)
        .unwrap()
        .get(b"Rotate")
        .unwrap()
        .as_i64()
        .unwrap();
    assert_eq!(rotate, 90);

    let _ = fs::remove_file(&path_a);
    let _ = fs::remove_file(&path_b);
    let _ = fs::remove_file(&out_path);
}

#[test]
fn export_preserves_surviving_outlines_and_drops_deleted_targets() {
    let src = temp_file("outlines_src.pdf");
    let out = temp_file("outlines_out.pdf");
    build_pdf_with_outlines(3, 0).save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![
            PageExportSpec {
                source_path: src.display().to_string(),
                source_page_index: 0,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
            PageExportSpec {
                source_path: src.display().to_string(),
                source_page_index: 2,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
        ],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    let catalog = exported.catalog().unwrap();
    let outlines_ref = catalog.get(b"Outlines").unwrap().as_reference().unwrap();
    let outlines_dict = exported.get_dictionary(outlines_ref).unwrap();
    assert_eq!(outlines_dict.get(b"Count").unwrap().as_i64().unwrap(), 2);

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}

#[test]
fn export_with_compress_reduces_uncompressed_pdf_size() {
    let src = temp_file("compress_src.pdf");
    let out = temp_file("compress_out.pdf");
    build_pdf_with_outlines(2, 60).save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![
            PageExportSpec {
                source_path: src.display().to_string(),
                source_page_index: 0,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
            PageExportSpec {
                source_path: src.display().to_string(),
                source_page_index: 1,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: vec![],
            },
        ],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: true,
    };

    let summary = execute_export(&plan).unwrap();
    assert!(summary.final_bytes < summary.original_bytes);

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}

#[test]
fn export_to_open_source_path_returns_same_path_conflict() {
    let src = temp_file("conflict.pdf");
    build_pdf_with_outlines(1, 0).save(&src).unwrap();

    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 0,
            flattened_png_base64: None,
            signatures: vec![],
        }],
        passwords: HashMap::new(),
        output_path: src.display().to_string(),
        compress: false,
    };

    let err = execute_export(&plan).unwrap_err();
    assert!(matches!(err, PdfError::SamePathConflict(_)));

    let _ = fs::remove_file(&src);
}

#[test]
fn export_page_with_link_to_deleted_page_does_not_embed_deleted_page() {
    let src = temp_file("link_src.pdf");
    let out = temp_file("link_out.pdf");
    let mut doc = build_pdf_with_outlines(2, 0);
    let pages = doc.get_pages();
    let page1_id = *pages.get(&1).unwrap();
    let page2_id = *pages.get(&2).unwrap();

    // Add a /Link annotation on page 1 pointing to page 2
    let link_annot = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Dest" => vec![page2_id.into(), "Fit".into()],
    });
    doc.get_dictionary_mut(page1_id)
        .unwrap()
        .set("Annots", vec![link_annot.into()]);
    doc.save(&src).unwrap();

    // Export only page 1
    let plan = ExportPlan {
        pages: vec![PageExportSpec {
            source_path: src.display().to_string(),
            source_page_index: 0,
            rotation_delta: 0,
            flattened_png_base64: None,
            signatures: vec![],
        }],
        passwords: HashMap::new(),
        output_path: out.display().to_string(),
        compress: false,
    };

    execute_export(&plan).unwrap();
    let exported = Document::load(&out).unwrap();
    // Should contain only 1 /Page object, not the deleted page 2
    let page_objects = exported
        .objects
        .values()
        .filter(|obj| {
            obj.as_dict()
                .ok()
                .and_then(|d| d.get(b"Type").ok())
                .and_then(|t| t.as_name().ok())
                == Some(b"Page")
        })
        .count();
    assert_eq!(page_objects, 1);

    let _ = fs::remove_file(&src);
    let _ = fs::remove_file(&out);
}
