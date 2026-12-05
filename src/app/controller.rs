use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use slint::{ComponentHandle, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use cutleaf_lib::pdf::{
    execute_export, inspect_pdf_file, ExportPlan, ExportSummary, PageExportSpec, PdfError,
    SignatureSpec,
};
use cutleaf_lib::render::poppler::{
    extract_toc, render_flattened_redaction_png, render_pdf_page_rgba, RenderedRgba,
    SearchMatchRect, SignaturePadCanvas,
};
use cutleaf_lib::state::workspace::{PageRef, Workspace};

use crate::{
    CutleafWindow, PageThumbItem, RedactionBoxItem, ScrollPageItem, SearchHighlightItem,
    SignatureBoxItem, TocItem,
};

pub struct SearchHit {
    pub workspace_page_index: usize,
    pub rects: Vec<SearchMatchRect>,
}

pub enum BgEvent {
    ThumbBatch {
        gen: u64,
        items: Vec<((String, u32, i32), RenderedRgba)>,
    },
    ThumbWorkerDone {
        gen: u64,
    },
    SearchDone {
        gen: u64,
        hits: Vec<SearchHit>,
    },
    ExportDone(Result<ExportSummary, String>),
    SplitDone {
        out_dir: String,
        result: Result<Vec<String>, String>,
    },
}

pub struct AppController {
    pub workspace: Workspace,
    pub active_index: usize,
    pub zoom_percent: i32,
    pub active_sig_id: Option<u64>,
    pub pending_paths: VecDeque<PathBuf>,
    pub pending_password_path: Option<PathBuf>,
    pub thumb_cache: HashMap<(String, u32, i32), slint::Image>,
    pub page_cache: HashMap<(String, u32, i32, u32), slint::Image>,
    pub sig_image_cache: HashMap<String, slint::Image>,
    pub sig_pad: SignaturePadCanvas,
    pub toc_entries: Vec<TocItem>,
    pub search_hits: Vec<SearchHit>,
    pub search_cursor: usize,
    pub page_y_offsets: Vec<f32>,
    pub page_heights: Vec<f32>,
    pub bg_tx: mpsc::Sender<BgEvent>,
    pub bg_rx: mpsc::Receiver<BgEvent>,
    pub thumb_job_gen: u64,
    pub thumb_worker_active: bool,
    pub search_job_gen: u64,
    pub selected_text: String,
}

impl AppController {
    pub fn new() -> Self {
        let (bg_tx, bg_rx) = mpsc::channel();
        Self {
            workspace: Workspace::new(),
            active_index: 0,
            zoom_percent: 100,
            active_sig_id: None,
            pending_paths: VecDeque::new(),
            pending_password_path: None,
            thumb_cache: HashMap::new(),
            page_cache: HashMap::new(),
            sig_image_cache: HashMap::new(),
            sig_pad: SignaturePadCanvas::new(),
            toc_entries: Vec::new(),
            search_hits: Vec::new(),
            search_cursor: 0,
            page_y_offsets: Vec::new(),
            page_heights: Vec::new(),
            bg_tx,
            bg_rx,
            thumb_job_gen: 0,
            thumb_worker_active: false,
            search_job_gen: 0,
            selected_text: String::new(),
        }
    }

    fn clamp_active_index(&mut self) {
        if self.workspace.pages.is_empty() {
            self.active_index = 0;
        } else if self.active_index >= self.workspace.pages.len() {
            self.active_index = self.workspace.pages.len() - 1;
        }
    }

    fn page_display_size(&self, page: &PageRef) -> (f32, f32) {
        let target_w = (720.0 * (self.zoom_percent as f32 / 100.0)).max(120.0);
        let total_rot = (page.base_rotation + page.rotation_delta).rem_euclid(360);
        let (eff_w, eff_h) = if total_rot == 90 || total_rot == 270 {
            (page.height_pt.max(1.0), page.width_pt.max(1.0))
        } else {
            (page.width_pt.max(1.0), page.height_pt.max(1.0))
        };
        let target_h = (target_w * (eff_h / eff_w)).round().max(120.0);
        (target_w.round(), target_h)
    }

    fn decode_sig_image(&mut self, png_b64: &str) -> slint::Image {
        if let Some(cached) = self.sig_image_cache.get(png_b64) {
            return cached.clone();
        }
        let img = BASE64
            .decode(png_b64)
            .ok()
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .map(|dyn_img| {
                let rgba = dyn_img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let buf =
                    SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
                slint::Image::from_rgba8(buf)
            })
            .unwrap_or_default();
        self.sig_image_cache
            .insert(png_b64.to_string(), img.clone());
        img
    }

    pub fn schedule_missing_thumbs(&mut self, win: &CutleafWindow) {
        if self.thumb_worker_active || self.workspace.pages.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        let mut ordered_indices: Vec<usize> = (0..self.workspace.pages.len()).collect();
        let active = self.active_index;
        ordered_indices.sort_by_key(|&i| i.abs_diff(active));

        let mut tasks = Vec::new();
        for idx in ordered_indices {
            let p = &self.workspace.pages[idx];
            let key = (p.source_path.clone(), p.source_page_index, p.rotation_delta);
            if !self.thumb_cache.contains_key(&key) && seen.insert(key.clone()) {
                let pw = self.workspace.passwords.get(&p.source_path).cloned();
                tasks.push((key, pw));
            }
        }
        if tasks.is_empty() {
            return;
        }

        self.thumb_job_gen = self.thumb_job_gen.wrapping_add(1);
        let gen = self.thumb_job_gen;
        self.thumb_worker_active = true;
        let tx = self.bg_tx.clone();
        let weak = win.as_weak();

        std::thread::spawn(move || {
            let mut batch = Vec::with_capacity(4);
            for (key, pw) in tasks {
                if let Ok(rendered) =
                    render_pdf_page_rgba(Path::new(&key.0), pw.as_deref(), key.1, 130, key.2)
                {
                    batch.push((key, rendered));
                    if batch.len() >= 4 {
                        let items = std::mem::take(&mut batch);
                        let _ = tx.send(BgEvent::ThumbBatch { gen, items });
                        let _ = weak.upgrade_in_event_loop(|w| w.invoke_poll_bg_events());
                    }
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(BgEvent::ThumbBatch { gen, items: batch });
            }
            let _ = tx.send(BgEvent::ThumbWorkerDone { gen });
            let _ = weak.upgrade_in_event_loop(|w| w.invoke_poll_bg_events());
        });
    }

    fn get_or_render_full_page(&mut self, page: &PageRef, target_w: u32) -> slint::Image {
        let key = (
            page.source_path.clone(),
            page.source_page_index,
            page.rotation_delta,
            target_w,
        );
        if let Some(cached) = self.page_cache.get(&key) {
            return cached.clone();
        }
        let pw = self
            .workspace
            .passwords
            .get(&page.source_path)
            .map(String::as_str);
        let img = render_pdf_page_rgba(
            Path::new(&page.source_path),
            pw,
            page.source_page_index,
            target_w,
            page.rotation_delta,
        )
        .map(|rendered| {
            let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                &rendered.data,
                rendered.width,
                rendered.height,
            );
            slint::Image::from_rgba8(buf)
        })
        .unwrap_or_default();
        self.page_cache.insert(key, img.clone());
        img
    }

    fn prune_page_cache(&mut self) {
        if self.workspace.pages.is_empty() {
            self.page_cache.clear();
            return;
        }
        let start = self.active_index.saturating_sub(1);
        let end = (self.active_index + 2).min(self.workspace.pages.len() - 1);
        let target_w = ((720.0 * (self.zoom_percent as f32 / 100.0)).round() as u32).max(120);
        let keep: Vec<(String, u32, i32, u32)> = (start..=end)
            .filter_map(|i| self.workspace.pages.get(i))
            .map(|p| {
                (
                    p.source_path.clone(),
                    p.source_page_index,
                    p.rotation_delta,
                    target_w,
                )
            })
            .collect();
        self.page_cache.retain(|k, _| keep.contains(k));
    }

    pub fn sync_sig_pad_preview(&self, win: &CutleafWindow) {
        let rgba = self.sig_pad.preview_rgba_on_white();
        let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &rgba,
            self.sig_pad.width,
            self.sig_pad.height,
        );
        win.set_sig_pad_image(slint::Image::from_rgba8(buf));
        win.set_sig_pad_has_stroke(self.sig_pad.has_stroke);
    }

    pub fn scroll_to_active_page(&self, win: &CutleafWindow) {
        if let Some(&y) = self.page_y_offsets.get(self.active_index) {
            win.set_stage_viewport_y(-y);
        }
    }

    pub fn rebuild_toc(&mut self, win: &CutleafWindow) {
        let mut items = Vec::new();
        let mut seen_paths = Vec::new();
        for p in &self.workspace.pages {
            if seen_paths.contains(&p.source_path) {
                continue;
            }
            seen_paths.push(p.source_path.clone());
            let pw = self
                .workspace
                .passwords
                .get(&p.source_path)
                .map(String::as_str);
            if let Ok(entries) = extract_toc(Path::new(&p.source_path), pw) {
                for e in entries {
                    if let Some(ws_idx) = self.workspace.pages.iter().position(|wp| {
                        wp.source_path == p.source_path
                            && wp.source_page_index == e.source_page_index
                    }) {
                        items.push(TocItem {
                            title: SharedString::from(e.title.as_str()),
                            page_index: ws_idx as i32,
                            indent: (e.level.min(4) as f32) * 10.0,
                        });
                    }
                }
            }
        }
        self.toc_entries = items.clone();
        win.set_toc_items(ModelRc::new(VecModel::from(items)));
    }

    pub fn sync_ui(&mut self, win: &CutleafWindow) {
        self.clamp_active_index();
        self.prune_page_cache();

        let page_count = self.workspace.pages.len();
        win.set_page_count(page_count as i32);
        win.set_selected_count(self.workspace.selected_ids.len() as i32);
        win.set_active_index(self.active_index as i32);
        win.set_page_jump_text(SharedString::from((self.active_index + 1).to_string()));
        win.set_zoom_percent(self.zoom_percent);
        win.set_can_undo(!self.workspace.past.is_empty());
        win.set_can_redo(!self.workspace.future.is_empty());

        let pages_snapshot = self.workspace.pages.clone();
        let mut thumbs = Vec::with_capacity(pages_snapshot.len());
        let mut scroll_items = Vec::with_capacity(pages_snapshot.len());
        let mut max_w: f32 = 720.0;
        let mut cur_y: f32 = 24.0;
        self.page_y_offsets.clear();
        self.page_heights.clear();

        let win_start = self.active_index.saturating_sub(1);
        let win_end = (self.active_index + 2).min(page_count.saturating_sub(1));

        for (idx, p) in pages_snapshot.iter().enumerate() {
            let thumb = self
                .thumb_cache
                .get(&(p.source_path.clone(), p.source_page_index, p.rotation_delta))
                .cloned()
                .unwrap_or_default();
            thumbs.push(PageThumbItem {
                id: p.id as i32,
                page_number: (idx + 1) as i32,
                source_name: SharedString::from(p.source_name.as_str()),
                selected: self.workspace.selected_ids.contains(&p.id),
                has_edits: !p.redactions.is_empty() || !p.signatures.is_empty(),
                thumb,
            });

            let (disp_w, disp_h) = self.page_display_size(p);
            max_w = max_w.max(disp_w + 48.0);
            self.page_y_offsets.push((cur_y - 16.0).max(0.0));
            self.page_heights.push(disp_h);
            // VerticalLayout spacing (24px) + caption (~18px) + caption spacing (6px)
            cur_y += disp_h + 48.0;

            let full_img = if idx >= win_start && idx <= win_end {
                self.get_or_render_full_page(p, disp_w as u32)
            } else {
                slint::Image::default()
            };

            let red_items: Vec<RedactionBoxItem> = p
                .redactions
                .iter()
                .map(|r| RedactionBoxItem {
                    id: r.id as i32,
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                })
                .collect();

            let mut sig_items = Vec::with_capacity(p.signatures.len());
            for s in &p.signatures {
                let img = self.decode_sig_image(&s.image_png_base64);
                sig_items.push(SignatureBoxItem {
                    id: s.id as i32,
                    x: s.x,
                    y: s.y,
                    width: s.width,
                    height: s.height,
                    img,
                });
            }

            let hl_items: Vec<SearchHighlightItem> = self
                .search_hits
                .iter()
                .filter(|h| h.workspace_page_index == idx)
                .flat_map(|h| h.rects.iter())
                .map(|r| SearchHighlightItem {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                })
                .collect();

            scroll_items.push(ScrollPageItem {
                id: p.id as i32,
                page_number: (idx + 1) as i32,
                source_name: SharedString::from(p.source_name.as_str()),
                width: disp_w,
                height: disp_h,
                img: full_img,
                redactions: ModelRc::new(VecModel::from(red_items)),
                signatures: ModelRc::new(VecModel::from(sig_items)),
                highlights: ModelRc::new(VecModel::from(hl_items)),
            });
        }

        win.set_page_thumbs(ModelRc::new(VecModel::from(thumbs)));
        win.set_scroll_pages(ModelRc::new(VecModel::from(scroll_items)));
        win.set_stage_content_width(max_w);
        win.set_stage_content_height((cur_y + 32.0).max(400.0));

        if page_count > 0 && win.get_sidebar_open() && win.get_sidebar_tab() == 0 {
            let item_top = (self.active_index as f32) * 180.0;
            let item_bottom = item_top + 172.0;
            let cur_scroll = -win.get_sidebar_viewport_y();
            let vis_h = win.get_sidebar_visible_height().max(180.0);
            if item_top < cur_scroll {
                win.set_sidebar_viewport_y(-item_top);
            } else if item_bottom > cur_scroll + vis_h {
                win.set_sidebar_viewport_y(-(item_bottom - vis_h));
            }
        }

        if let Some(active) = pages_snapshot.get(self.active_index) {
            win.set_active_redaction_count(active.redactions.len() as i32);
            let sel_sig = self
                .active_sig_id
                .and_then(|id| active.signatures.iter().find(|s| s.id == id))
                .or_else(|| active.signatures.first());
            if let Some(s) = sel_sig {
                self.active_sig_id = Some(s.id);
                win.set_active_sig_id(s.id as i32);
                win.set_active_sig_x_pct((s.x * 100.0).round() as i32);
                win.set_active_sig_y_pct((s.y * 100.0).round() as i32);
                win.set_active_sig_w_pct((s.width * 100.0).round() as i32);
            } else {
                self.active_sig_id = None;
                win.set_active_sig_id(-1);
            }
        } else {
            win.set_active_redaction_count(0);
            win.set_active_sig_id(-1);
        }

        self.schedule_missing_thumbs(win);
    }

    pub fn load_single_pdf(&mut self, path: &Path, password: Option<&str>) -> Result<(), PdfError> {
        let info = inspect_pdf_file(path, password)?;
        let source_path = path.display().to_string();
        let source_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| source_path.clone());

        let mut new_pages = Vec::with_capacity(info.pages.len());
        for p in info.pages {
            let id = self.workspace.alloc_id();
            new_pages.push(PageRef {
                id,
                source_path: source_path.clone(),
                source_name: source_name.clone(),
                source_page_index: p.index,
                width_pt: p.width_pt,
                height_pt: p.height_pt,
                base_rotation: p.rotation,
                rotation_delta: 0,
                redactions: Vec::new(),
                signatures: Vec::new(),
            });
        }

        let pw_entry = password.map(|pw| (source_path, pw.to_string()));
        self.workspace.add_pages(new_pages, pw_entry);
        Ok(())
    }

    pub fn process_pending_queue(&mut self, win: &CutleafWindow) {
        while let Some(path) = self.pending_paths.pop_front() {
            let path_str = path.display().to_string();
            let existing_pw = self.workspace.passwords.get(&path_str).cloned();
            match self.load_single_pdf(&path, existing_pw.as_deref()) {
                Ok(()) => {}
                Err(PdfError::NeedsPassword) => {
                    self.pending_password_path = Some(path.clone());
                    let fname = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or(path_str);
                    win.set_password_file_name(SharedString::from(fname));
                    win.set_password_input(SharedString::from(""));
                    win.set_password_error(SharedString::from(""));
                    win.set_password_modal_open(true);
                    return;
                }
                Err(err) => {
                    win.set_error_banner(SharedString::from(err.to_string()));
                }
            }
        }
        self.rebuild_toc(win);
        self.sync_ui(win);
    }

    pub fn run_export(&mut self, win: &CutleafWindow, target_pages: Vec<PageRef>) {
        if target_pages.is_empty() {
            return;
        }
        let Some(out_path) = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name("cutleaf-export.pdf")
            .save_file()
        else {
            return;
        };

        win.set_error_banner(SharedString::from(""));
        win.set_status_banner(SharedString::from("Exporting PDF..."));

        let passwords = self.workspace.passwords.clone();
        let compress = win.get_compress_export();
        let output_path = out_path.display().to_string();
        let tx = self.bg_tx.clone();
        let weak = win.as_weak();

        std::thread::spawn(move || {
            let result = (|| -> Result<ExportSummary, String> {
                let mut specs = Vec::with_capacity(target_pages.len());
                for p in &target_pages {
                    let pw = passwords.get(&p.source_path).map(String::as_str);
                    let flattened_png_base64 = if !p.redactions.is_empty() {
                        Some(render_flattened_redaction_png(
                            Path::new(&p.source_path),
                            pw,
                            p.source_page_index,
                            p.rotation_delta,
                            &p.redactions,
                            &p.signatures,
                        )?)
                    } else {
                        None
                    };

                    let signatures = if p.redactions.is_empty() {
                        p.signatures
                            .iter()
                            .map(|s| SignatureSpec {
                                image_png_base64: s.image_png_base64.clone(),
                                x: s.x,
                                y: s.y,
                                width: s.width,
                                height: s.height,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };

                    specs.push(PageExportSpec {
                        source_path: p.source_path.clone(),
                        source_page_index: p.source_page_index,
                        rotation_delta: p.rotation_delta,
                        flattened_png_base64,
                        signatures,
                    });
                }

                let plan = ExportPlan {
                    pages: specs,
                    passwords,
                    output_path,
                    compress,
                };
                execute_export(&plan).map_err(|err| err.to_string())
            })();

            let _ = tx.send(BgEvent::ExportDone(result));
            let _ = weak.upgrade_in_event_loop(|w| w.invoke_poll_bg_events());
        });
    }
}

pub fn parse_split_ranges(text: &str) -> Result<Vec<(u32, u32)>, String> {
    let mut ranges = Vec::new();
    for part in text.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((a, b)) = trimmed.split_once('-') {
            let start: u32 = a
                .trim()
                .parse()
                .map_err(|_| format!("Invalid range '{trimmed}'. Use format like 1-3, 4-6."))?;
            let end: u32 = b
                .trim()
                .parse()
                .map_err(|_| format!("Invalid range '{trimmed}'. Use format like 1-3, 4-6."))?;
            ranges.push((start, end));
        } else {
            let page: u32 = trimmed
                .parse()
                .map_err(|_| format!("Invalid range '{trimmed}'. Use format like 1-3, 4-6."))?;
            ranges.push((page, page));
        }
    }
    if ranges.is_empty() {
        return Err("Enter at least one valid page range.".to_string());
    }
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::parse_split_ranges;

    #[test]
    fn parse_split_ranges_parses_pages_and_ranges() {
        let parsed = parse_split_ranges("1, 3-5, 7").expect("valid ranges");
        assert_eq!(parsed, vec![(1, 1), (3, 5), (7, 7)]);
    }

    #[test]
    fn parse_split_ranges_rejects_empty_and_invalid_input() {
        assert!(parse_split_ranges("  , ").is_err());
        assert!(parse_split_ranges("1-abc").is_err());
        assert!(parse_split_ranges("foo").is_err());
    }
}
