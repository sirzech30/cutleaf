use std::fs;
use std::path::PathBuf;

use cutleaf_lib::pdf::{execute_split, PdfError, SplitMode, SplitPlan};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};

fn temp_dir_for(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let pid = std::process::id();
    dir.push(format!("cutleaf_split_{pid}_{name}"));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn build_n_page_pdf(num_pages: u32) -> Document {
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
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![50.into(), 700.into()]),
                Operation::new(
                    "Tj",
                    vec![Object::string_literal(format!("Page {}", i + 1))],
                ),
                Operation::new("ET", vec![]),
            ],
        };
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content_id,
            "Resources" => resources_id,
        });
        page_ids.push(page_id.into());
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids,
            "Count" => i64::from(num_pages),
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
fn split_every_n_handles_remainder_page() {
    let dir = temp_dir_for("every_n");
    let src = dir.join("source.pdf");
    let out_dir = dir.join("out");
    build_n_page_pdf(10).save(&src).unwrap();

    let plan = SplitPlan {
        source_path: src.display().to_string(),
        password: None,
        mode: SplitMode::EveryN { count: 3 },
        output_dir: out_dir.display().to_string(),
        name_prefix: "chunk".to_string(),
        compress: false,
    };

    let files = execute_split(&plan).expect("split should succeed");
    assert_eq!(files.len(), 4);

    let expected_counts = [3usize, 3, 3, 1];
    for (file_path, expected) in files.iter().zip(expected_counts.iter()) {
        let doc = Document::load(file_path).unwrap();
        assert_eq!(doc.get_pages().len(), *expected);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn split_one_per_page_writes_n_files() {
    let dir = temp_dir_for("one_per_page");
    let src = dir.join("source.pdf");
    let out_dir = dir.join("out");
    build_n_page_pdf(4).save(&src).unwrap();

    let plan = SplitPlan {
        source_path: src.display().to_string(),
        password: None,
        mode: SplitMode::OnePerPage,
        output_dir: out_dir.display().to_string(),
        name_prefix: "page".to_string(),
        compress: false,
    };

    let files = execute_split(&plan).unwrap();
    assert_eq!(files.len(), 4);
    for file_path in &files {
        let doc = Document::load(file_path).unwrap();
        assert_eq!(doc.get_pages().len(), 1);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn split_ranges_validates_out_of_bounds() {
    let dir = temp_dir_for("bad_range");
    let src = dir.join("source.pdf");
    let out_dir = dir.join("out");
    build_n_page_pdf(4).save(&src).unwrap();

    let plan = SplitPlan {
        source_path: src.display().to_string(),
        password: None,
        mode: SplitMode::Ranges {
            ranges: vec![(1, 99)],
        },
        output_dir: out_dir.display().to_string(),
        name_prefix: "range".to_string(),
        compress: false,
    };

    let err = execute_split(&plan).unwrap_err();
    assert!(matches!(err, PdfError::InvalidDocument(_)));

    let _ = fs::remove_dir_all(&dir);
}
