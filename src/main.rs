use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use image::ImageFormat;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ModelRc, SharedPixelBuffer, SharedString, VecModel};

use cutleaf_lib::pdf::{
    execute_export, execute_split, inspect_pdf_file, ExportPlan, ExportSummary, PageExportSpec,
    PdfError, SignatureSpec, SplitMode, SplitPlan,
};
use cutleaf_lib::render::poppler::{
    extract_text_in_rect, extract_toc, find_text_in_document, render_flattened_redaction_png,
    render_pdf_page_rgba, render_typed_signature_png, RenderedRgba, SearchMatchRect,
    SignaturePadCanvas,
};
use cutleaf_lib::state::workspace::{PageRef, Workspace};

slint::include_modules!();

struct SearchHit {
    workspace_page_index: usize,
    rects: Vec<SearchMatchRect>,
}

enum BgEvent {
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

struct AppController {
    workspace: Workspace,
    active_index: usize,
    zoom_percent: i32,
    active_sig_id: Option<u64>,
    pending_paths: VecDeque<PathBuf>,
    pending_password_path: Option<PathBuf>,
    thumb_cache: HashMap<(String, u32, i32), slint::Image>,
    page_cache: HashMap<(String, u32, i32, u32), slint::Image>,
    sig_image_cache: HashMap<String, slint::Image>,
    sig_pad: SignaturePadCanvas,
    toc_entries: Vec<TocItem>,
    search_hits: Vec<SearchHit>,
    search_cursor: usize,
    page_y_offsets: Vec<f32>,
    page_heights: Vec<f32>,
    bg_tx: mpsc::Sender<BgEvent>,
    bg_rx: mpsc::Receiver<BgEvent>,
    thumb_job_gen: u64,
    thumb_worker_active: bool,
    search_job_gen: u64,
    selected_text: String,
}

impl AppController {
    fn new() -> Self {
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

    fn schedule_missing_thumbs(&mut self, win: &CutleafWindow) {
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

    fn sync_sig_pad_preview(&self, win: &CutleafWindow) {
        let rgba = self.sig_pad.preview_rgba_on_white();
        let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &rgba,
            self.sig_pad.width,
            self.sig_pad.height,
        );
        win.set_sig_pad_image(slint::Image::from_rgba8(buf));
        win.set_sig_pad_has_stroke(self.sig_pad.has_stroke);
    }

    fn scroll_to_active_page(&self, win: &CutleafWindow) {
        if let Some(&y) = self.page_y_offsets.get(self.active_index) {
            win.set_stage_viewport_y(-y);
        }
    }

    fn rebuild_toc(&mut self, win: &CutleafWindow) {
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

    fn sync_ui(&mut self, win: &CutleafWindow) {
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

    fn load_single_pdf(&mut self, path: &Path, password: Option<&str>) -> Result<(), PdfError> {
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

    fn process_pending_queue(&mut self, win: &CutleafWindow) {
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

    fn run_export(&mut self, win: &CutleafWindow, target_pages: Vec<PageRef>) {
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

fn parse_split_ranges(text: &str) -> Result<Vec<(u32, u32)>, String> {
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

#[derive(serde::Serialize, serde::Deserialize)]
struct AppSettings {
    dark_mode: bool,
    zoom_percent: i32,
    compress_export: bool,
    sidebar_open: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            dark_mode: false,
            zoom_percent: 100,
            compress_export: true,
            sidebar_open: true,
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))?;

    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;

    Some(base.join("cutleaf").join("settings.json"))
}

fn load_settings() -> AppSettings {
    let Some(path) = settings_path() else {
        return AppSettings::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return AppSettings::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

fn save_settings(win: &CutleafWindow) {
    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let settings = AppSettings {
        dark_mode: win.get_dark_mode(),
        zoom_percent: win.get_zoom_percent().clamp(50, 250),
        compress_export: win.get_compress_export(),
        sidebar_open: win.get_sidebar_open(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&settings) {
        let _ = std::fs::write(path, json);
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let win = CutleafWindow::new()?;
    let saved = load_settings();
    win.set_dark_mode(saved.dark_mode);
    win.set_compress_export(saved.compress_export);
    win.set_sidebar_open(saved.sidebar_open);

    let mut initial_ctrl = AppController::new();
    initial_ctrl.zoom_percent = saved.zoom_percent.clamp(50, 250);
    win.set_zoom_percent(initial_ctrl.zoom_percent);
    let ctrl = Rc::new(RefCell::new(initial_ctrl));
    ctrl.borrow().sync_sig_pad_preview(&win);

    // Background event drain
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_poll_bg_events(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let mut need_sync = false;
            let events: Vec<BgEvent> = c.bg_rx.try_iter().collect();
            for ev in events {
                match ev {
                    BgEvent::ThumbBatch { gen, items } => {
                        if gen == c.thumb_job_gen {
                            for (key, rendered) in items {
                                let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                    &rendered.data,
                                    rendered.width,
                                    rendered.height,
                                );
                                c.thumb_cache.insert(key, slint::Image::from_rgba8(buf));
                            }
                            need_sync = true;
                        }
                    }
                    BgEvent::ThumbWorkerDone { gen } => {
                        if gen == c.thumb_job_gen {
                            c.thumb_worker_active = false;
                            if !need_sync {
                                c.schedule_missing_thumbs(&win);
                            }
                        }
                    }
                    BgEvent::SearchDone { gen, hits } => {
                        if gen == c.search_job_gen {
                            c.search_hits = hits;
                            c.search_cursor = 0;
                            if let Some(first) = c.search_hits.first() {
                                c.active_index = first.workspace_page_index;
                                win.set_search_status(SharedString::from(format!(
                                    "1 of {} pages matched",
                                    c.search_hits.len()
                                )));
                                c.sync_ui(&win);
                                c.scroll_to_active_page(&win);
                                need_sync = false;
                            } else {
                                win.set_search_status(SharedString::from("No matches"));
                                need_sync = true;
                            }
                        }
                    }
                    BgEvent::ExportDone(res) => match res {
                        Ok(summary) => {
                            win.set_status_banner(SharedString::from(format!(
                                "Saved {} pages to {} ({} bytes).",
                                summary.page_count, summary.output_path, summary.final_bytes
                            )));
                        }
                        Err(err) => {
                            win.set_status_banner(SharedString::from(""));
                            win.set_error_banner(SharedString::from(err));
                        }
                    },
                    BgEvent::SplitDone { out_dir, result } => match result {
                        Ok(files) => {
                            win.set_split_modal_open(false);
                            win.set_status_banner(SharedString::from(format!(
                                "Created {} split PDF files in {}.",
                                files.len(),
                                out_dir
                            )));
                        }
                        Err(err) => {
                            win.set_split_error(SharedString::from(err));
                        }
                    },
                }
            }
            if need_sync {
                c.sync_ui(&win);
            }
        });
    }

    // OS Drag-and-Drop (winit DroppedFile / HoveredFile)
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.window().on_winit_window_event(move |_window, event| {
            match event {
                winit::event::WindowEvent::HoveredFile(path) => {
                    if path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                    {
                        if let Some(win) = w.upgrade() {
                            win.set_drag_over(true);
                        }
                    }
                }
                winit::event::WindowEvent::HoveredFileCancelled => {
                    if let Some(win) = w.upgrade() {
                        win.set_drag_over(false);
                    }
                }
                winit::event::WindowEvent::DroppedFile(path) => {
                    let Some(win) = w.upgrade() else {
                        return EventResult::Propagate;
                    };
                    win.set_drag_over(false);
                    if path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                    {
                        if let Ok(mut c) = ctrl.try_borrow_mut() {
                            win.set_error_banner(SharedString::from(""));
                            c.pending_paths.push_back(path.clone());
                            c.process_pending_queue(&win);
                        }
                    }
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    // Open PDFs & Clear Workspace
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_open_pdfs(move || {
            let Some(win) = w.upgrade() else { return };
            let Some(files) = rfd::FileDialog::new()
                .add_filter("PDF", &["pdf"])
                .pick_files()
            else {
                return;
            };
            win.set_error_banner(SharedString::from(""));
            let mut c = ctrl.borrow_mut();
            c.pending_paths.extend(files);
            c.process_pending_queue(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_clear_workspace(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.clear_all();
            c.active_index = 0;
            c.active_sig_id = None;
            c.search_hits.clear();
            c.thumb_job_gen = c.thumb_job_gen.wrapping_add(1);
            c.thumb_worker_active = false;
            win.set_search_status(SharedString::from(""));
            win.set_search_open(false);
            win.set_export_menu_open(false);
            win.set_status_banner(SharedString::from(""));
            win.set_error_banner(SharedString::from(""));
            c.rebuild_toc(&win);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_select_all(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.select_all();
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_clear_selection(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.clear_selection();
            c.sync_ui(&win);
        });
    }

    // Undo / Redo / Theme
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_undo_clicked(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.workspace.undo() {
                c.search_hits.clear();
                win.set_search_status(SharedString::from(""));
                c.rebuild_toc(&win);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_redo_clicked(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.workspace.redo() {
                c.search_hits.clear();
                win.set_search_status(SharedString::from(""));
                c.rebuild_toc(&win);
                c.sync_ui(&win);
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_toggle_theme(move || {
            let Some(win) = w.upgrade() else { return };
            win.set_dark_mode(!win.get_dark_mode());
        });
    }

    // Reader navigation, continuous scroll & zoom
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_select_page(move |idx| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.active_index = idx.max(0) as usize;
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_prev_page(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.active_index > 0 {
                c.active_index -= 1;
                c.sync_ui(&win);
                c.scroll_to_active_page(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_next_page(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.active_index + 1 < c.workspace.pages.len() {
                c.active_index += 1;
                c.sync_ui(&win);
                c.scroll_to_active_page(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_stage_scrolled(move |viewport_y, visible_h| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.page_y_offsets.is_empty() {
                return;
            }
            let center_y = (-viewport_y) + (visible_h * 0.4);
            let mut best_idx = c.active_index;
            let mut best_dist = f32::INFINITY;
            for (i, (&top, &h)) in c
                .page_y_offsets
                .iter()
                .zip(c.page_heights.iter())
                .enumerate()
            {
                let mid = top + h * 0.5;
                let dist = (mid - center_y).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best_idx = i;
                }
            }
            if best_idx != c.active_index {
                c.active_index = best_idx;
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_zoom_in(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.zoom_percent = (c.zoom_percent + 25).min(250);
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_zoom_out(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.zoom_percent = (c.zoom_percent - 25).max(50);
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_set_zoom_percent(move |pct| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.zoom_percent = pct.clamp(50, 250);
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_fit_width(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let avail = (win.get_stage_visible_width() - 56.0).max(240.0);
            let pct = ((avail / 720.0) * 100.0).round() as i32;
            c.zoom_percent = pct.clamp(50, 250);
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_jump_to_page_text(move |text| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.workspace.pages.is_empty() {
                return;
            }
            if let Ok(page_num) = text.trim().parse::<usize>() {
                let clamped = page_num.saturating_sub(1).min(c.workspace.pages.len() - 1);
                c.active_index = clamped;
                c.sync_ui(&win);
                c.scroll_to_active_page(&win);
            } else {
                win.set_page_jump_text(SharedString::from((c.active_index + 1).to_string()));
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_rotate_current_left(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if let Some(p) = c.workspace.pages.get(c.active_index) {
                let id = p.id;
                c.workspace.rotate_page(id, 270);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_rotate_current_right(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if let Some(p) = c.workspace.pages.get(c.active_index) {
                let id = p.id;
                c.workspace.rotate_page(id, 90);
                c.sync_ui(&win);
            }
        });
    }
    {
        let w = win.as_weak();
        win.on_set_reader_tool(move |tool| {
            let Some(win) = w.upgrade() else { return };
            win.set_reader_tool(tool);
        });
    }

    // Search (Ctrl+F)
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_run_search(move |query| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.search_hits.clear();
            c.search_cursor = 0;
            c.search_job_gen = c.search_job_gen.wrapping_add(1);
            let gen = c.search_job_gen;

            let q = query.trim().to_string();
            if q.is_empty() {
                win.set_search_status(SharedString::from(""));
                c.sync_ui(&win);
                return;
            }

            win.set_search_status(SharedString::from("Searching..."));
            type SearchGroup = (Option<String>, Vec<(usize, u32, i32)>);
            let mut grouped: HashMap<String, SearchGroup> = HashMap::new();
            for (idx, p) in c.workspace.pages.iter().enumerate() {
                let entry = grouped.entry(p.source_path.clone()).or_insert_with(|| {
                    (
                        c.workspace.passwords.get(&p.source_path).cloned(),
                        Vec::new(),
                    )
                });
                entry.1.push((idx, p.source_page_index, p.rotation_delta));
            }

            let tx = c.bg_tx.clone();
            let weak = win.as_weak();
            std::thread::spawn(move || {
                let mut hits = Vec::new();
                for (path, (pw, pages)) in grouped {
                    if let Ok(found) =
                        find_text_in_document(Path::new(&path), pw.as_deref(), &pages, &q)
                    {
                        for (ws_idx, rects) in found {
                            hits.push(SearchHit {
                                workspace_page_index: ws_idx,
                                rects,
                            });
                        }
                    }
                }
                hits.sort_by_key(|h| h.workspace_page_index);
                let _ = tx.send(BgEvent::SearchDone { gen, hits });
                let _ = weak.upgrade_in_event_loop(|w| w.invoke_poll_bg_events());
            });
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_search_next(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.search_hits.is_empty() {
                return;
            }
            c.search_cursor = (c.search_cursor + 1) % c.search_hits.len();
            c.active_index = c.search_hits[c.search_cursor].workspace_page_index;
            win.set_search_status(SharedString::from(format!(
                "{} of {} pages matched",
                c.search_cursor + 1,
                c.search_hits.len()
            )));
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_search_prev(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if c.search_hits.is_empty() {
                return;
            }
            c.search_cursor = if c.search_cursor == 0 {
                c.search_hits.len() - 1
            } else {
                c.search_cursor - 1
            };
            c.active_index = c.search_hits[c.search_cursor].workspace_page_index;
            win.set_search_status(SharedString::from(format!(
                "{} of {} pages matched",
                c.search_cursor + 1,
                c.search_hits.len()
            )));
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }

    // Text selection & copy (Ctrl+C)
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_select_text_rect(move |page_idx, x, y, width, height| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let idx = page_idx.max(0) as usize;
            let Some(p) = c.workspace.pages.get(idx) else {
                return;
            };
            let pw = c
                .workspace
                .passwords
                .get(&p.source_path)
                .map(String::as_str);
            match extract_text_in_rect(
                Path::new(&p.source_path),
                pw,
                p.source_page_index,
                p.rotation_delta,
                x,
                y,
                width,
                height,
            ) {
                Ok(text) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        c.selected_text.clear();
                        win.set_text_sel_page_idx(-1);
                        win.set_status_banner(SharedString::from(""));
                    } else {
                        let count = trimmed.chars().count();
                        c.selected_text = trimmed.to_string();
                        win.set_status_banner(SharedString::from(format!(
                            "Selected {count} characters (press Ctrl+C to copy)."
                        )));
                    }
                }
                Err(err) => {
                    win.set_error_banner(SharedString::from(err));
                }
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_copy_selected_text(move || {
            let Some(win) = w.upgrade() else { return };
            let c = ctrl.borrow();
            if c.selected_text.is_empty() {
                return;
            }
            let count = c.selected_text.chars().count();
            match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(c.selected_text.clone()))
            {
                Ok(()) => {
                    win.set_status_banner(SharedString::from(format!(
                        "Copied {count} characters to clipboard."
                    )));
                }
                Err(err) => {
                    win.set_error_banner(SharedString::from(format!("Clipboard error: {err}")));
                }
            }
        });
    }

    // Redactions
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_add_redaction(move |page_idx, x, y, width, height| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let idx = page_idx.max(0) as usize;
            if let Some(p) = c.workspace.pages.get(idx) {
                let id = p.id;
                c.active_index = idx;
                c.workspace.add_redaction(id, x, y, width, height);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_undo_redaction(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if let Some(p) = c.workspace.pages.get(c.active_index) {
                let id = p.id;
                c.workspace.undo_redaction(id);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_clear_redactions(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            if let Some(p) = c.workspace.pages.get(c.active_index) {
                let id = p.id;
                c.workspace.clear_redactions(id);
                c.sync_ui(&win);
            }
        });
    }

    // Freehand signature pad + typed/uploaded signatures
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_sig_pad_stroke(move |x0, y0, x1, y1| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.sig_pad.draw_line(x0, y0, x1, y1);
            c.sync_sig_pad_preview(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_sig_pad_clear(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.sig_pad.clear();
            c.sync_sig_pad_preview(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_sig_pad_place(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            match c.sig_pad.to_png_base64() {
                Ok(b64) => {
                    if let Some(p) = c.workspace.pages.get(c.active_index) {
                        let page_id = p.id;
                        if let Some(sig_id) = c.workspace.add_signature(page_id, b64) {
                            c.active_sig_id = Some(sig_id);
                        }
                        c.sync_ui(&win);
                    }
                }
                Err(err) => win.set_error_banner(SharedString::from(err)),
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_place_typed_signature(move |text| {
            let Some(win) = w.upgrade() else { return };
            match render_typed_signature_png(text.as_str()) {
                Ok(b64) => {
                    let mut c = ctrl.borrow_mut();
                    if let Some(p) = c.workspace.pages.get(c.active_index) {
                        let page_id = p.id;
                        if let Some(sig_id) = c.workspace.add_signature(page_id, b64) {
                            c.active_sig_id = Some(sig_id);
                        }
                        c.sync_ui(&win);
                    }
                }
                Err(err) => win.set_error_banner(SharedString::from(err)),
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_upload_signature_image(move || {
            let Some(win) = w.upgrade() else { return };
            let Some(file) = rfd::FileDialog::new()
                .add_filter("Image", &["png", "jpg", "jpeg", "webp"])
                .pick_file()
            else {
                return;
            };
            match image::open(&file) {
                Ok(img) => {
                    let mut png_bytes = Cursor::new(Vec::new());
                    if let Err(err) = img.write_to(&mut png_bytes, ImageFormat::Png) {
                        win.set_error_banner(SharedString::from(err.to_string()));
                        return;
                    }
                    let b64 = BASE64.encode(png_bytes.into_inner());
                    let mut c = ctrl.borrow_mut();
                    if let Some(p) = c.workspace.pages.get(c.active_index) {
                        let page_id = p.id;
                        if let Some(sig_id) = c.workspace.add_signature(page_id, b64) {
                            c.active_sig_id = Some(sig_id);
                        }
                        c.sync_ui(&win);
                    }
                }
                Err(err) => win.set_error_banner(SharedString::from(format!(
                    "Could not open signature image: {err}"
                ))),
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_select_signature(move |page_idx, sig_id| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.active_index = page_idx.max(0) as usize;
            c.active_sig_id = Some(sig_id as u64);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_commit_signature_transform(move |page_idx, sig_id, x, y, width, height| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let idx = page_idx.max(0) as usize;
            if let Some(p) = c.workspace.pages.get(idx) {
                let page_id = p.id;
                c.active_index = idx;
                c.workspace
                    .commit_signature_transform(page_id, sig_id as u64, x, y, width, height);
                c.active_sig_id = Some(sig_id as u64);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_remove_signature(move |sig_id| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.remove_signature_by_id(sig_id as u64);
            c.active_sig_id = None;
            c.sync_ui(&win);
        });
    }

    // Organize view actions
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_toggle_select_page(move |page_id| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.toggle_select(page_id as u64);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_move_page_left(move |idx| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let i = idx as usize;
            if i > 0 {
                c.workspace.reorder_page(i, i - 1);
                c.search_hits.clear();
                win.set_search_status(SharedString::from(""));
                c.rebuild_toc(&win);
                c.sync_ui(&win);
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_move_page_right(move |idx| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let i = idx as usize;
            c.workspace.reorder_page(i, i + 1);
            c.search_hits.clear();
            win.set_search_status(SharedString::from(""));
            c.rebuild_toc(&win);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_rotate_page_left(move |page_id| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.rotate_page(page_id as u64, 270);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_rotate_page_right(move |page_id| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.rotate_page(page_id as u64, 90);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_rotate_selected(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.rotate_selected(90);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_delete_selected(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.workspace.delete_selected();
            c.search_hits.clear();
            win.set_search_status(SharedString::from(""));
            c.rebuild_toc(&win);
            c.sync_ui(&win);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_open_page_in_reader(move |idx| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.active_index = idx.max(0) as usize;
            win.set_view_mode(0);
            c.sync_ui(&win);
            c.scroll_to_active_page(&win);
        });
    }

    // Export
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_export_all(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let pages = c.workspace.pages.clone();
            c.run_export(&win, pages);
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_export_selected(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let pages: Vec<PageRef> = c
                .workspace
                .pages
                .iter()
                .filter(|p| c.workspace.selected_ids.contains(&p.id))
                .cloned()
                .collect();
            c.run_export(&win, pages);
        });
    }

    // Password modal
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_submit_password(move |pw| {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            let Some(path) = c.pending_password_path.clone() else {
                win.set_password_modal_open(false);
                return;
            };
            match c.load_single_pdf(&path, Some(pw.as_str())) {
                Ok(()) => {
                    c.pending_password_path = None;
                    win.set_password_modal_open(false);
                    c.process_pending_queue(&win);
                }
                Err(PdfError::InvalidPassword) => {
                    win.set_password_error(SharedString::from(
                        "Incorrect password. Please try again.",
                    ));
                }
                Err(err) => {
                    c.pending_password_path = None;
                    win.set_password_modal_open(false);
                    win.set_error_banner(SharedString::from(err.to_string()));
                    c.process_pending_queue(&win);
                }
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_cancel_password(move || {
            let Some(win) = w.upgrade() else { return };
            let mut c = ctrl.borrow_mut();
            c.pending_password_path = None;
            win.set_password_modal_open(false);
            c.process_pending_queue(&win);
        });
    }

    // Batch Split
    {
        let w = win.as_weak();
        win.on_pick_split_dir(move || {
            let Some(win) = w.upgrade() else { return };
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                win.set_split_output_dir(SharedString::from(dir.display().to_string()));
            }
        });
    }
    {
        let ctrl = ctrl.clone();
        let w = win.as_weak();
        win.on_run_split(move || {
            let Some(win) = w.upgrade() else { return };
            let c = ctrl.borrow();
            let Some(active_page) = c
                .workspace
                .pages
                .get(c.active_index)
                .or_else(|| c.workspace.pages.first())
            else {
                win.set_split_error(SharedString::from("Open a PDF first."));
                return;
            };
            let source_path = active_page.source_path.clone();
            let password = c.workspace.passwords.get(&source_path).cloned();
            let out_dir = win.get_split_output_dir().to_string();
            if out_dir.trim().is_empty() {
                win.set_split_error(SharedString::from("Choose an output folder."));
                return;
            }
            let mode = match win.get_split_mode_index() {
                1 => SplitMode::OnePerPage,
                2 => match parse_split_ranges(win.get_split_ranges().as_str()) {
                    Ok(ranges) => SplitMode::Ranges { ranges },
                    Err(err) => {
                        win.set_split_error(SharedString::from(err));
                        return;
                    }
                },
                _ => match win.get_split_every_n().trim().parse::<u32>() {
                    Ok(count) if count >= 1 => SplitMode::EveryN { count },
                    _ => {
                        win.set_split_error(SharedString::from(
                            "Pages per file must be at least 1.",
                        ));
                        return;
                    }
                },
            };

            let plan = SplitPlan {
                source_path,
                password,
                mode,
                output_dir: out_dir.clone(),
                name_prefix: win.get_split_prefix().to_string(),
                compress: win.get_compress_export(),
            };
            win.set_split_error(SharedString::from(""));
            win.set_status_banner(SharedString::from("Splitting PDF..."));
            let tx = c.bg_tx.clone();
            let weak = win.as_weak();
            std::thread::spawn(move || {
                let result = execute_split(&plan).map_err(|err| err.to_string());
                let _ = tx.send(BgEvent::SplitDone { out_dir, result });
                let _ = weak.upgrade_in_event_loop(|w| w.invoke_poll_bg_events());
            });
        });
    }

    let res = win.run();
    save_settings(&win);
    res
}
