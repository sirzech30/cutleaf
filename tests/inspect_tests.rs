use std::fs;
use std::path::PathBuf;

use cutleaf_lib::pdf::{inspect_pdf_file, PdfError};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};

fn temp_file(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    let pid = std::process::id();
    dir.push(format!("cutleaf_test_{pid}_{name}"));
    dir
}

fn build_sample_pdf(num_pages: u32) -> Document {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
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

    let pages = dictionary! {
        "Type" => "Pages",
        "Kids" => page_ids,
        "Count" => i64::from(num_pages),
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set(
        "ID",
        vec![
            Object::string_literal("0123456789abcdef"),
            Object::string_literal("0123456789abcdef"),
        ],
    );
    doc
}

#[test]
fn inspect_valid_multipage_pdf() {
    let path = temp_file("valid_3p.pdf");
    let mut doc = build_sample_pdf(3);
    doc.save(&path).unwrap();

    let result = inspect_pdf_file(&path, None).expect("valid PDF should inspect");
    assert_eq!(result.page_count, 3);
    assert_eq!(result.pages.len(), 3);
    assert!(!result.was_encrypted);
    assert!((result.pages[0].width_pt - 612.0).abs() < 0.1);
    assert!((result.pages[0].height_pt - 792.0).abs() < 0.1);

    let _ = fs::remove_file(&path);
}

#[test]
fn inspect_invalid_file_returns_error() {
    let path = temp_file("not_a_pdf.pdf");
    fs::write(&path, b"not a valid pdf file").unwrap();

    let err = inspect_pdf_file(&path, None).unwrap_err();
    assert!(matches!(err, PdfError::InvalidDocument(_)));

    let _ = fs::remove_file(&path);
}

#[test]
fn inspect_encrypted_pdf_handles_passwords() {
    let path = temp_file("encrypted_2p.pdf");
    let mut doc = build_sample_pdf(2);
    let version = lopdf::encryption::EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password: "secret123",
        key_length: 128,
        permissions: lopdf::encryption::Permissions::PRINTABLE,
    };
    let state = lopdf::encryption::EncryptionState::try_from(version).unwrap();
    doc.encrypt(&state).unwrap();
    doc.save(&path).unwrap();

    let no_pw = inspect_pdf_file(&path, None).unwrap_err();
    assert!(matches!(no_pw, PdfError::NeedsPassword));

    let wrong_pw = inspect_pdf_file(&path, Some("wrong")).unwrap_err();
    assert!(matches!(wrong_pw, PdfError::InvalidPassword));

    let ok = inspect_pdf_file(&path, Some("secret123")).expect("correct password should succeed");
    assert_eq!(ok.page_count, 2);
    assert!(ok.was_encrypted);

    let _ = fs::remove_file(&path);
}
