use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::pdf::error::PdfError;
use crate::pdf::export::{execute_export_with_loaded, ExportPlan, PageExportSpec};
use crate::pdf::inspect::load_pdf_with_password;

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum SplitMode {
    EveryN { count: u32 },
    OnePerPage,
    Ranges { ranges: Vec<(u32, u32)> },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitPlan {
    pub source_path: String,
    pub password: Option<String>,
    pub mode: SplitMode,
    pub output_dir: String,
    pub name_prefix: String,
    pub compress: bool,
}

/// Splits a single PDF into multiple output PDFs inside `plan.output_dir`.
pub fn execute_split(plan: &SplitPlan) -> Result<Vec<String>, PdfError> {
    let src_path = Path::new(&plan.source_path);
    let original_bytes = std::fs::metadata(src_path).map(|m| m.len()).unwrap_or(0);
    let (doc, _) = load_pdf_with_password(src_path, plan.password.as_deref())?;
    let ordered_ids: Vec<lopdf::ObjectId> = doc.get_pages().into_values().collect();
    let total_pages = ordered_ids.len() as u32;
    if total_pages == 0 {
        return Err(PdfError::InvalidDocument(
            "cannot split a 0-page PDF".to_string(),
        ));
    }

    let chunks: Vec<Vec<u32>> = match &plan.mode {
        SplitMode::EveryN { count } => {
            if *count == 0 {
                return Err(PdfError::InvalidDocument(
                    "split chunk size must be at least 1".to_string(),
                ));
            }
            (0..total_pages)
                .collect::<Vec<u32>>()
                .chunks(*count as usize)
                .map(|c| c.to_vec())
                .collect()
        }
        SplitMode::OnePerPage => (0..total_pages).map(|idx| vec![idx]).collect(),
        SplitMode::Ranges { ranges } => {
            if ranges.is_empty() {
                return Err(PdfError::InvalidDocument(
                    "at least one page range is required".to_string(),
                ));
            }
            let mut result = Vec::with_capacity(ranges.len());
            for &(start, end) in ranges {
                if start == 0 || end < start || end > total_pages {
                    return Err(PdfError::InvalidDocument(format!(
                        "range {start}-{end} is out of bounds for {total_pages} pages"
                    )));
                }
                result.push(((start - 1)..end).collect());
            }
            result
        }
    };

    let out_dir = Path::new(&plan.output_dir);
    std::fs::create_dir_all(out_dir).map_err(|source| PdfError::WriteFailed {
        path: plan.output_dir.clone(),
        source,
    })?;

    let prefix = if plan.name_prefix.trim().is_empty() {
        "split"
    } else {
        plan.name_prefix.trim()
    };
    if prefix.contains('/') || prefix.contains('\\') || prefix.contains("..") {
        return Err(PdfError::InvalidDocument(
            "name prefix cannot contain path separators or '..'".to_string(),
        ));
    }

    let width = chunks.len().to_string().len().max(2);
    let mut passwords = HashMap::new();
    if let Some(ref pw) = plan.password {
        passwords.insert(plan.source_path.clone(), pw.clone());
    }

    let mut source_docs = HashMap::new();
    source_docs.insert(plan.source_path.clone(), doc);
    let mut source_page_lists = HashMap::new();
    source_page_lists.insert(plan.source_path.clone(), ordered_ids);

    let mut created_files = Vec::with_capacity(chunks.len());
    for (idx, page_indices) in chunks.iter().enumerate() {
        let filename = format!("{prefix}_{:0width$}.pdf", idx + 1, width = width);
        let output_path = out_dir.join(filename).display().to_string();
        let pages = page_indices
            .iter()
            .map(|&page_idx| PageExportSpec {
                source_path: plan.source_path.clone(),
                source_page_index: page_idx,
                rotation_delta: 0,
                flattened_png_base64: None,
                signatures: Vec::new(),
            })
            .collect();

        let export_plan = ExportPlan {
            pages,
            passwords: passwords.clone(),
            output_path: output_path.clone(),
            compress: plan.compress,
        };
        execute_export_with_loaded(
            &export_plan,
            &source_docs,
            &source_page_lists,
            original_bytes,
        )?;
        created_files.push(output_path);
    }

    Ok(created_files)
}
