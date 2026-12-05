use std::ffi::{CStr, CString};
use std::io::Cursor;
use std::os::raw::{c_char, c_double, c_int, c_uchar, c_void};
use std::path::Path;
use std::ptr;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use image::{ImageBuffer, ImageFormat, Rgba, RgbaImage};

use crate::state::workspace::{RedactionRect, SignaturePlacement};

#[repr(C)]
struct PopplerDocument {
    _private: [u8; 0],
}

#[repr(C)]
struct PopplerPage {
    _private: [u8; 0],
}

#[repr(C)]
struct CairoSurface {
    _private: [u8; 0],
}

#[repr(C)]
struct Cairo {
    _private: [u8; 0],
}

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

#[repr(C)]
struct GList {
    data: *mut c_void,
    next: *mut GList,
    prev: *mut GList,
}

#[repr(C)]
struct PopplerRectangle {
    x1: c_double,
    y1: c_double,
    x2: c_double,
    y2: c_double,
}

#[repr(C)]
struct PopplerDest {
    dest_type: c_int,
    page_num: c_int,
    left: c_double,
    bottom: c_double,
    right: c_double,
    top: c_double,
    zoom: c_double,
    named_dest: *mut c_char,
    _bitfields: u32,
}

#[repr(C)]
struct PopplerActionGotoDest {
    action_type: c_int,
    title: *mut c_char,
    dest: *mut PopplerDest,
}

#[repr(C)]
struct PopplerIndexIter {
    _private: [u8; 0],
}

const POPPLER_ACTION_GOTO_DEST: c_int = 2;
const POPPLER_DEST_NAMED: c_int = 9;

const CAIRO_FORMAT_ARGB32: c_int = 0;
const CAIRO_FONT_SLANT_ITALIC: c_int = 1;
const CAIRO_FONT_WEIGHT_NORMAL: c_int = 0;

extern "C" {
    fn g_filename_to_uri(
        filename: *const c_char,
        hostname: *const c_char,
        error: *mut *mut GError,
    ) -> *mut c_char;
    fn g_free(mem: *mut c_void);
    fn g_error_free(error: *mut GError);
    fn g_object_unref(object: *mut c_void);
    fn g_list_free(list: *mut GList);

    fn poppler_document_new_from_file(
        uri: *const c_char,
        password: *const c_char,
        error: *mut *mut GError,
    ) -> *mut PopplerDocument;
    fn poppler_document_get_page(document: *mut PopplerDocument, index: c_int) -> *mut PopplerPage;
    fn poppler_document_find_dest(
        document: *mut PopplerDocument,
        link_name: *const c_char,
    ) -> *mut PopplerDest;
    fn poppler_page_get_size(page: *mut PopplerPage, width: *mut c_double, height: *mut c_double);
    fn poppler_page_render(page: *mut PopplerPage, cairo: *mut Cairo);
    fn poppler_page_find_text(page: *mut PopplerPage, text: *const c_char) -> *mut GList;
    fn poppler_page_get_selected_text(
        page: *mut PopplerPage,
        style: c_int,
        selection: *mut PopplerRectangle,
    ) -> *mut c_char;
    fn poppler_rectangle_free(rectangle: *mut PopplerRectangle);

    fn poppler_index_iter_new(document: *mut PopplerDocument) -> *mut PopplerIndexIter;
    fn poppler_index_iter_free(iter: *mut PopplerIndexIter);
    fn poppler_index_iter_get_child(parent: *mut PopplerIndexIter) -> *mut PopplerIndexIter;
    fn poppler_index_iter_get_action(iter: *mut PopplerIndexIter) -> *mut PopplerActionGotoDest;
    fn poppler_index_iter_next(iter: *mut PopplerIndexIter) -> c_int;
    fn poppler_action_free(action: *mut PopplerActionGotoDest);
    fn poppler_dest_free(dest: *mut PopplerDest);

    fn cairo_image_surface_create(format: c_int, width: c_int, height: c_int) -> *mut CairoSurface;
    fn cairo_image_surface_get_data(surface: *mut CairoSurface) -> *mut c_uchar;
    fn cairo_image_surface_get_stride(surface: *mut CairoSurface) -> c_int;
    fn cairo_surface_flush(surface: *mut CairoSurface);
    fn cairo_surface_destroy(surface: *mut CairoSurface);

    fn cairo_create(target: *mut CairoSurface) -> *mut Cairo;
    fn cairo_destroy(cr: *mut Cairo);
    fn cairo_set_source_rgb(cr: *mut Cairo, red: c_double, green: c_double, blue: c_double);
    fn cairo_set_source_rgba(
        cr: *mut Cairo,
        red: c_double,
        green: c_double,
        blue: c_double,
        alpha: c_double,
    );
    fn cairo_paint(cr: *mut Cairo);
    fn cairo_translate(cr: *mut Cairo, tx: c_double, ty: c_double);
    fn cairo_rotate(cr: *mut Cairo, angle: c_double);
    fn cairo_scale(cr: *mut Cairo, sx: c_double, sy: c_double);
    fn cairo_select_font_face(cr: *mut Cairo, family: *const c_char, slant: c_int, weight: c_int);
    fn cairo_set_font_size(cr: *mut Cairo, size: c_double);
    fn cairo_move_to(cr: *mut Cairo, x: c_double, y: c_double);
    fn cairo_show_text(cr: *mut Cairo, utf8: *const c_char);
}

pub struct RenderedRgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

fn take_gerror(err: *mut GError) -> String {
    if err.is_null() {
        return "unknown error".to_string();
    }
    // SAFETY: `err` is non-null and points to a valid GLib `GError` owned by the caller, which we free once.
    unsafe {
        let msg = if (*err).message.is_null() {
            "unknown error".to_string()
        } else {
            CStr::from_ptr((*err).message)
                .to_string_lossy()
                .into_owned()
        };
        g_error_free(err);
        msg
    }
}

/// Renders a single PDF page to tightly-packed RGBA8 pixels at `target_width` pixels.
pub fn render_pdf_page_rgba(
    path: &Path,
    password: Option<&str>,
    page_index: u32,
    target_width: u32,
    rotation_delta: i32,
) -> Result<RenderedRgba, String> {
    let abs_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let c_path = CString::new(abs_path.to_string_lossy().as_bytes())
        .map_err(|e| format!("invalid path: {e}"))?;
    let c_pw = match password {
        Some(pw) if !pw.is_empty() => {
            Some(CString::new(pw).map_err(|e| format!("invalid password: {e}"))?)
        }
        _ => None,
    };

    // SAFETY: `c_path` and optional `c_pw` are valid NUL-terminated C strings; Poppler/Cairo handles are freed before return.
    unsafe {
        let mut gerr: *mut GError = ptr::null_mut();
        let uri = g_filename_to_uri(c_path.as_ptr(), ptr::null(), &mut gerr);
        if uri.is_null() {
            return Err(format!("failed to build URI: {}", take_gerror(gerr)));
        }

        let doc = poppler_document_new_from_file(
            uri,
            c_pw.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            &mut gerr,
        );
        g_free(uri as *mut c_void);

        if doc.is_null() {
            return Err(format!("poppler failed to open PDF: {}", take_gerror(gerr)));
        }

        let page = poppler_document_get_page(doc, page_index as c_int);
        if page.is_null() {
            g_object_unref(doc as *mut c_void);
            return Err(format!("page {} out of range", page_index + 1));
        }

        let mut page_w: c_double = 612.0;
        let mut page_h: c_double = 792.0;
        poppler_page_get_size(page, &mut page_w, &mut page_h);

        let rot = rotation_delta.rem_euclid(360);
        let (eff_w, eff_h) = if rot == 90 || rot == 270 {
            (page_h.max(1.0), page_w.max(1.0))
        } else {
            (page_w.max(1.0), page_h.max(1.0))
        };

        let px_w = target_width.max(1) as i32;
        let scale = (px_w as f64) / eff_w;
        let px_h = ((eff_h * scale).round() as i32).max(1);

        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, px_w, px_h);
        let cr = cairo_create(surface);

        cairo_set_source_rgb(cr, 1.0, 1.0, 1.0);
        cairo_paint(cr);

        match rot {
            90 => {
                cairo_translate(cr, px_w as f64, 0.0);
                cairo_rotate(cr, std::f64::consts::FRAC_PI_2);
            }
            180 => {
                cairo_translate(cr, px_w as f64, px_h as f64);
                cairo_rotate(cr, std::f64::consts::PI);
            }
            270 => {
                cairo_translate(cr, 0.0, px_h as f64);
                cairo_rotate(cr, -std::f64::consts::FRAC_PI_2);
            }
            _ => {}
        }
        cairo_scale(cr, scale, scale);
        poppler_page_render(page, cr);

        cairo_surface_flush(surface);
        let stride = cairo_image_surface_get_stride(surface) as usize;
        let ptr = cairo_image_surface_get_data(surface);
        let mut rgba = Vec::with_capacity((px_w as usize) * (px_h as usize) * 4);

        for y in 0..(px_h as usize) {
            let row = std::slice::from_raw_parts(ptr.add(y * stride), (px_w as usize) * 4);
            for bgra in row.as_chunks::<4>().0 {
                rgba.push(bgra[2]);
                rgba.push(bgra[1]);
                rgba.push(bgra[0]);
                rgba.push(255);
            }
        }

        cairo_destroy(cr);
        cairo_surface_destroy(surface);
        g_object_unref(page as *mut c_void);
        g_object_unref(doc as *mut c_void);

        Ok(RenderedRgba {
            width: px_w as u32,
            height: px_h as u32,
            data: rgba,
        })
    }
}

/// Renders a typed signature string with Cairo italic serif font into a transparent PNG base64 string.
pub fn render_typed_signature_png(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("signature text cannot be empty".to_string());
    }
    let width = 360i32;
    let height = 100i32;
    let c_font = CString::new("Serif").map_err(|e| e.to_string())?;
    let c_text = CString::new(trimmed).map_err(|e| e.to_string())?;

    // SAFETY: `surface` is created with `width * height` ARGB32 pixels and flushed before reading `stride * height` bytes.
    let rgba = unsafe {
        let surface = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, width, height);
        let cr = cairo_create(surface);
        cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 0.0);
        cairo_paint(cr);

        cairo_select_font_face(
            cr,
            c_font.as_ptr(),
            CAIRO_FONT_SLANT_ITALIC,
            CAIRO_FONT_WEIGHT_NORMAL,
        );
        cairo_set_font_size(cr, 36.0);
        cairo_set_source_rgba(cr, 0.094, 0.094, 0.106, 1.0);
        cairo_move_to(cr, 14.0, 62.0);
        cairo_show_text(cr, c_text.as_ptr());

        cairo_surface_flush(surface);
        let stride = cairo_image_surface_get_stride(surface) as usize;
        let ptr = cairo_image_surface_get_data(surface);
        let mut out = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..(height as usize) {
            let row = std::slice::from_raw_parts(ptr.add(y * stride), (width as usize) * 4);
            for bgra in row.as_chunks::<4>().0 {
                let a = bgra[3];
                if a == 0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let af = a as f32 / 255.0;
                    out.push(((bgra[2] as f32 / af).min(255.0)) as u8);
                    out.push(((bgra[1] as f32 / af).min(255.0)) as u8);
                    out.push(((bgra[0] as f32 / af).min(255.0)) as u8);
                    out.push(a);
                }
            }
        }
        cairo_destroy(cr);
        cairo_surface_destroy(surface);
        out
    };

    let img: RgbaImage = ImageBuffer::from_raw(width as u32, height as u32, rgba)
        .ok_or_else(|| "failed to build signature image buffer".to_string())?;
    let mut png_bytes = Cursor::new(Vec::new());
    img.write_to(&mut png_bytes, ImageFormat::Png)
        .map_err(|e| format!("failed to encode signature PNG: {e}"))?;
    Ok(BASE64.encode(png_bytes.into_inner()))
}

/// Rasterizes a redacted page at high resolution (1500px wide), burns solid black redaction
/// rectangles into the pixels, composites signatures on top, and returns PNG base64.
pub fn render_flattened_redaction_png(
    path: &Path,
    password: Option<&str>,
    page_index: u32,
    rotation_delta: i32,
    redactions: &[RedactionRect],
    signatures: &[SignaturePlacement],
) -> Result<String, String> {
    let rendered = render_pdf_page_rgba(path, password, page_index, 1500, rotation_delta)?;
    let mut img: RgbaImage = ImageBuffer::from_raw(rendered.width, rendered.height, rendered.data)
        .ok_or_else(|| "failed to build redaction image buffer".to_string())?;

    let w_f = rendered.width as f32;
    let h_f = rendered.height as f32;

    for r in redactions {
        let x0 = (r.x * w_f).floor().max(0.0) as u32;
        let y0 = (r.y * h_f).floor().max(0.0) as u32;
        let x1 = ((r.x + r.width) * w_f).ceil().min(w_f) as u32;
        let y1 = ((r.y + r.height) * h_f).ceil().min(h_f) as u32;
        for py in y0..y1 {
            for px in x0..x1 {
                img.put_pixel(px, py, Rgba([0, 0, 0, 255]));
            }
        }
    }

    for sig in signatures {
        let bytes = BASE64
            .decode(&sig.image_png_base64)
            .map_err(|e| format!("invalid signature base64: {e}"))?;
        let sig_img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
            .map_err(|e| format!("invalid signature PNG: {e}"))?
            .to_rgba8();
        let dst_w = (sig.width * w_f).round().max(1.0) as u32;
        let dst_h = (sig.height * h_f).round().max(1.0) as u32;
        let resized = image::imageops::resize(
            &sig_img,
            dst_w,
            dst_h,
            image::imageops::FilterType::Triangle,
        );
        let ox = (sig.x * w_f).round().max(0.0) as i64;
        let oy = (sig.y * h_f).round().max(0.0) as i64;
        image::imageops::overlay(&mut img, &resized, ox, oy);
    }

    let mut png_bytes = Cursor::new(Vec::new());
    img.write_to(&mut png_bytes, ImageFormat::Png)
        .map_err(|e| format!("failed to encode flattened PNG: {e}"))?;
    Ok(BASE64.encode(png_bytes.into_inner()))
}

#[derive(Debug, Clone)]
pub struct SearchMatchRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct TocEntry {
    pub title: String,
    pub source_page_index: u32,
    pub level: u32,
}

fn open_poppler_doc(path: &Path, password: Option<&str>) -> Result<*mut PopplerDocument, String> {
    let abs_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let c_path = CString::new(abs_path.to_string_lossy().as_bytes())
        .map_err(|e| format!("invalid path: {e}"))?;
    let c_pw = match password {
        Some(pw) if !pw.is_empty() => {
            Some(CString::new(pw).map_err(|e| format!("invalid password: {e}"))?)
        }
        _ => None,
    };

    // SAFETY: `c_path` and optional `c_pw` are valid NUL-terminated C strings; Poppler/Cairo handles are freed before return.
    // SAFETY: `c_path` and optional `c_pw` are valid C strings; returned `PopplerDocument` is owned by the caller.
    unsafe {
        let mut gerr: *mut GError = ptr::null_mut();
        let uri = g_filename_to_uri(c_path.as_ptr(), ptr::null(), &mut gerr);
        if uri.is_null() {
            return Err(format!("failed to build URI: {}", take_gerror(gerr)));
        }
        let doc = poppler_document_new_from_file(
            uri,
            c_pw.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            &mut gerr,
        );
        g_free(uri as *mut c_void);
        if doc.is_null() {
            return Err(format!("poppler failed to open PDF: {}", take_gerror(gerr)));
        }
        Ok(doc)
    }
}

/// Finds all case-insensitive occurrences of `query` on a single PDF page,
/// returning normalized `[0..1]` top-left rectangles accounting for `rotation_delta`.
pub fn find_text_on_page(
    path: &Path,
    password: Option<&str>,
    page_index: u32,
    rotation_delta: i32,
    query: &str,
) -> Result<Vec<SearchMatchRect>, String> {
    let results = find_text_in_document(path, password, &[(0, page_index, rotation_delta)], query)?;
    Ok(results
        .into_iter()
        .next()
        .map(|(_, rects)| rects)
        .unwrap_or_default())
}

/// Opens `path` once and searches `pages` (`(workspace_index, source_page_index, rotation_delta)`),
/// returning `(workspace_index, matches)` for pages that have at least one match.
pub fn find_text_in_document(
    path: &Path,
    password: Option<&str>,
    pages: &[(usize, u32, i32)],
    query: &str,
) -> Result<Vec<(usize, Vec<SearchMatchRect>)>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() || pages.is_empty() {
        return Ok(Vec::new());
    }
    let c_query = CString::new(trimmed).map_err(|e| format!("invalid search query: {e}"))?;
    let doc = open_poppler_doc(path, password)?;
    let mut hits = Vec::new();

    // SAFETY: `doc` is a valid `PopplerDocument` from `open_poppler_doc`; all pages, lists, rectangles, and `doc` are freed before return.
    unsafe {
        for &(ws_idx, page_index, rotation_delta) in pages {
            let page = poppler_document_get_page(doc, page_index as c_int);
            if page.is_null() {
                continue;
            }

            let mut page_w: c_double = 612.0;
            let mut page_h: c_double = 792.0;
            poppler_page_get_size(page, &mut page_w, &mut page_h);
            let page_w = page_w.max(1.0);
            let page_h = page_h.max(1.0);
            let rot = rotation_delta.rem_euclid(360);

            let list = poppler_page_find_text(page, c_query.as_ptr());
            let mut matches = Vec::new();
            let mut node = list;
            while !node.is_null() {
                let rect_ptr = (*node).data as *mut PopplerRectangle;
                if !rect_ptr.is_null() {
                    let r = &*rect_ptr;
                    let nx = (r.x1 / page_w).clamp(0.0, 1.0) as f32;
                    let ny = (1.0 - (r.y2 / page_h)).clamp(0.0, 1.0) as f32;
                    let nw = ((r.x2 - r.x1) / page_w).clamp(0.0, 1.0) as f32;
                    let nh = ((r.y2 - r.y1) / page_h).clamp(0.0, 1.0) as f32;

                    let (rx, ry, rw, rh) = match rot {
                        90 => ((1.0 - ny - nh).max(0.0), nx, nh, nw),
                        180 => ((1.0 - nx - nw).max(0.0), (1.0 - ny - nh).max(0.0), nw, nh),
                        270 => (ny, (1.0 - nx - nw).max(0.0), nh, nw),
                        _ => (nx, ny, nw, nh),
                    };
                    matches.push(SearchMatchRect {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                    });
                    poppler_rectangle_free(rect_ptr);
                }
                node = (*node).next;
            }
            if !list.is_null() {
                g_list_free(list);
            }
            g_object_unref(page as *mut c_void);

            if !matches.is_empty() {
                hits.push((ws_idx, matches));
            }
        }
        g_object_unref(doc as *mut c_void);
    }

    Ok(hits)
}

// SAFETY: `doc` must be a valid `PopplerDocument` pointer and `iter` must be null or a valid `PopplerIndexIter` for `doc`.
unsafe fn collect_toc_iter(
    doc: *mut PopplerDocument,
    iter: *mut PopplerIndexIter,
    level: u32,
    out: &mut Vec<TocEntry>,
) {
    if iter.is_null() || out.len() >= 2000 {
        return;
    }
    loop {
        let action = poppler_index_iter_get_action(iter);
        if !action.is_null() {
            let title = if (*action).title.is_null() {
                "Untitled".to_string()
            } else {
                CStr::from_ptr((*action).title)
                    .to_string_lossy()
                    .into_owned()
            };
            if (*action).action_type == POPPLER_ACTION_GOTO_DEST && !(*action).dest.is_null() {
                let dest = &*(*action).dest;
                if dest.dest_type == POPPLER_DEST_NAMED && !dest.named_dest.is_null() {
                    let resolved = poppler_document_find_dest(doc, dest.named_dest);
                    if !resolved.is_null() {
                        let page_idx = ((*resolved).page_num - 1).max(0) as u32;
                        out.push(TocEntry {
                            title,
                            source_page_index: page_idx,
                            level,
                        });
                        poppler_dest_free(resolved);
                    }
                } else if dest.page_num > 0 {
                    out.push(TocEntry {
                        title,
                        source_page_index: (dest.page_num - 1) as u32,
                        level,
                    });
                }
            }
            poppler_action_free(action);
        }

        let child = poppler_index_iter_get_child(iter);
        if !child.is_null() {
            collect_toc_iter(doc, child, level + 1, out);
            poppler_index_iter_free(child);
        }

        if poppler_index_iter_next(iter) == 0 || out.len() >= 2000 {
            break;
        }
    }
}

/// Extracts text inside a normalized `[0..1]` top-left selection rectangle on a page
/// (accounting for `rotation_delta`) using `poppler_page_get_selected_text`.
#[allow(clippy::too_many_arguments)]
pub fn extract_text_in_rect(
    path: &Path,
    password: Option<&str>,
    page_index: u32,
    rotation_delta: i32,
    nx: f32,
    ny: f32,
    nw: f32,
    nh: f32,
) -> Result<String, String> {
    let doc = open_poppler_doc(path, password)?;
    // SAFETY: `doc` is a valid `PopplerDocument` from `open_poppler_doc`; `page`, `ptr`, and `doc` are freed before return.
    unsafe {
        let page = poppler_document_get_page(doc, page_index as c_int);
        if page.is_null() {
            g_object_unref(doc as *mut c_void);
            return Ok(String::new());
        }
        let mut page_w: c_double = 612.0;
        let mut page_h: c_double = 792.0;
        poppler_page_get_size(page, &mut page_w, &mut page_h);
        let page_w = page_w.max(1.0);
        let page_h = page_h.max(1.0);
        let rot = rotation_delta.rem_euclid(360);

        // Unrotate normalized top-left rectangle back into unrotated [0..1] top-left space
        let (ux, uy, uw, uh) = match rot {
            90 => (ny, (1.0 - nx - nw).max(0.0), nh, nw),
            180 => ((1.0 - nx - nw).max(0.0), (1.0 - ny - nh).max(0.0), nw, nh),
            270 => ((1.0 - ny - nh).max(0.0), nx, nh, nw),
            _ => (nx, ny, nw, nh),
        };

        let mut sel = PopplerRectangle {
            x1: (ux as f64) * page_w,
            y1: (uy as f64) * page_h,
            x2: ((ux + uw) as f64) * page_w,
            y2: ((uy + uh) as f64) * page_h,
        };

        // 0 = POPPLER_SELECTION_GLYPH
        let ptr = poppler_page_get_selected_text(page, 0, &mut sel);
        let text = if ptr.is_null() {
            String::new()
        } else {
            let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            g_free(ptr as *mut c_void);
            s
        };

        g_object_unref(page as *mut c_void);
        g_object_unref(doc as *mut c_void);
        Ok(text)
    }
}

/// Extracts clickable Table of Contents entries from a PDF using Poppler.
pub fn extract_toc(path: &Path, password: Option<&str>) -> Result<Vec<TocEntry>, String> {
    let doc = open_poppler_doc(path, password)?;
    let mut entries = Vec::new();
    // SAFETY: `doc` is a valid `PopplerDocument` from `open_poppler_doc`; `iter` and `doc` are freed before return.
    unsafe {
        let iter = poppler_index_iter_new(doc);
        if !iter.is_null() {
            collect_toc_iter(doc, iter, 0, &mut entries);
            poppler_index_iter_free(iter);
        }
        g_object_unref(doc as *mut c_void);
    }
    Ok(entries)
}

/// Offscreen 320x100 RGBA pad for freehand signature drawing.
pub struct SignaturePadCanvas {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub has_stroke: bool,
}

impl Default for SignaturePadCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl SignaturePadCanvas {
    pub fn new() -> Self {
        let width = 320;
        let height = 100;
        Self {
            width,
            height,
            pixels: vec![0; (width * height * 4) as usize],
            has_stroke: false,
        }
    }

    pub fn clear(&mut self) {
        self.pixels.fill(0);
        self.has_stroke = false;
    }

    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let cx = (x0 + dx * t).round() as i32;
            let cy = (y0 + dy * t).round() as i32;
            for oy in -1..=1 {
                for ox in -1..=1 {
                    let px = cx + ox;
                    let py = cy + oy;
                    if px >= 0 && py >= 0 && px < self.width as i32 && py < self.height as i32 {
                        let idx = ((py as u32 * self.width + px as u32) * 4) as usize;
                        self.pixels[idx] = 24;
                        self.pixels[idx + 1] = 24;
                        self.pixels[idx + 2] = 27;
                        self.pixels[idx + 3] = 255;
                    }
                }
            }
        }
        self.has_stroke = true;
    }

    pub fn preview_rgba_on_white(&self) -> Vec<u8> {
        let mut out = vec![255u8; self.pixels.len()];
        for (dst, src) in out
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.pixels.as_chunks::<4>().0)
        {
            if src[3] > 0 {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
        }
        out
    }

    pub fn to_png_base64(&self) -> Result<String, String> {
        if !self.has_stroke {
            return Err("draw a signature first".to_string());
        }
        let img: RgbaImage = ImageBuffer::from_raw(self.width, self.height, self.pixels.clone())
            .ok_or_else(|| "failed to build drawn signature buffer".to_string())?;
        let mut png_bytes = Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, ImageFormat::Png)
            .map_err(|e| format!("failed to encode drawn signature PNG: {e}"))?;
        Ok(BASE64.encode(png_bytes.into_inner()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_pad_draws_and_exports_png() {
        let mut pad = SignaturePadCanvas::new();
        assert!(!pad.has_stroke);
        assert!(pad.to_png_base64().is_err());

        pad.draw_line(10.0, 20.0, 120.0, 50.0);
        assert!(pad.has_stroke);
        let b64 = pad.to_png_base64().expect("should export drawn PNG");
        assert!(!b64.is_empty());

        pad.clear();
        assert!(!pad.has_stroke);
    }

    #[test]
    fn poppler_search_finds_text_in_sample_pdf() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-pdfs")
            .join("sample-5pages.pdf");
        if !sample.exists() {
            return;
        }
        let matches = find_text_on_page(&sample, None, 0, 0, "Cutleaf").expect("search should run");
        assert!(!matches.is_empty());
        assert!(matches[0].width > 0.0 && matches[0].height > 0.0);

        let m = &matches[0];
        let extracted = extract_text_in_rect(
            &sample,
            None,
            0,
            0,
            (m.x - 0.01).max(0.0),
            (m.y - 0.01).max(0.0),
            m.width + 0.02,
            m.height + 0.02,
        )
        .expect("extract_text_in_rect should run");
        assert!(extracted.to_lowercase().contains("cutleaf"));
    }

    #[test]
    fn render_pdf_page_rgba_handles_normal_and_rotated_pages() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-pdfs")
            .join("sample-5pages.pdf");
        let normal = render_pdf_page_rgba(&sample, None, 0, 200, 0).expect("render 0 deg");
        assert_eq!(normal.width, 200);
        assert!(normal.height > 200);
        assert_eq!(
            normal.data.len(),
            (normal.width as usize) * (normal.height as usize) * 4
        );

        let rotated = render_pdf_page_rgba(&sample, None, 0, 200, 90).expect("render 90 deg");
        assert_eq!(rotated.width, 200);
        assert!(rotated.height < 200);
    }

    #[test]
    fn render_typed_signature_png_validates_and_renders() {
        assert!(render_typed_signature_png("   ").is_err());
        let b64 = render_typed_signature_png("Cutleaf User").expect("typed signature PNG");
        let bytes = BASE64.decode(b64).expect("valid base64");
        let img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
            .expect("valid PNG")
            .to_rgba8();
        assert_eq!(img.dimensions(), (360, 100));
        assert!(img.pixels().any(|p| p.0[3] > 0));
    }

    #[test]
    fn render_flattened_redaction_png_burns_solid_black_box() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-pdfs")
            .join("sample-5pages.pdf");
        let redactions = vec![RedactionRect {
            id: 1,
            x: 0.1,
            y: 0.1,
            width: 0.3,
            height: 0.2,
        }];
        let b64 = render_flattened_redaction_png(&sample, None, 0, 0, &redactions, &[])
            .expect("flattened redaction PNG");
        let bytes = BASE64.decode(b64).expect("valid base64");
        let img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
            .expect("valid PNG")
            .to_rgba8();
        let (w, h) = img.dimensions();
        assert_eq!(w, 1500);
        let px = img.get_pixel((w as f32 * 0.25) as u32, (h as f32 * 0.20) as u32);
        assert_eq!(px.0, [0, 0, 0, 255]);
    }

    #[test]
    fn extract_toc_handles_sample_and_missing_file() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-pdfs")
            .join("sample-5pages.pdf");
        let toc = extract_toc(&sample, None).expect("extract_toc on sample PDF");
        assert!(toc.len() <= 2000);

        let missing = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test-pdfs")
            .join("does-not-exist.pdf");
        assert!(extract_toc(&missing, None).is_err());
    }
}
