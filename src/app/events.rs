use std::cell::RefCell;
use std::rc::Rc;

use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, SharedPixelBuffer, SharedString};

use crate::app::controller::{AppController, BgEvent};
use crate::CutleafWindow;

pub fn register_events(win: &CutleafWindow, ctrl: &Rc<RefCell<AppController>>) {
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
}
