use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::rc::Rc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use image::ImageFormat;
use slint::{ComponentHandle, SharedString};

use cutleaf_lib::pdf::{execute_split, PdfError, SplitMode, SplitPlan};
use cutleaf_lib::render::poppler::{
    extract_text_in_rect, find_text_in_document, render_typed_signature_png,
};
use cutleaf_lib::state::workspace::PageRef;

use crate::app::controller::{parse_split_ranges, AppController, BgEvent, SearchHit};
use crate::CutleafWindow;

pub fn register_all(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
    register_document_handlers(win, ctrl);
    register_reader_handlers(win, ctrl);
    register_edit_handlers(win, ctrl);
    register_organize_handlers(win, ctrl);
    register_modal_handlers(win, ctrl);
}

fn register_document_handlers(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}

fn register_reader_handlers(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}

fn register_edit_handlers(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}

fn register_organize_handlers(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}

fn register_modal_handlers(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}
