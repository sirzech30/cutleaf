use std::cell::RefCell;
use std::rc::Rc;

mod app;

use app::controller::AppController;
use app::settings::{load_settings, save_settings};

slint::include_modules!();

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

    app::events::register_events(&win, &ctrl);
    app::handlers::register_all(&win, &ctrl);

    let res = win.run();
    save_settings(&win);
    res
}
