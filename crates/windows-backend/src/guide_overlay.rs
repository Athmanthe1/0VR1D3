//! Native Win32 click-through layered overlay for `Guide` mode (`point_at`).
//!
//! Uses a pure Win32 `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST |
//! WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` window with `WDA_EXCLUDEFROMCAPTURE` —
//! never a WebView2 window — for pixel-exact multi-monitor DPI alignment.

use crate::model::{compute_overlay_layout, scale_for_dpi, OverlayLayout, OVERLAY_BORDER_PX};
use crate::uia_worker::{
    enable_per_monitor_dpi_aware, set_window_exclude_from_capture, virtual_desktop,
};
use exec_core::types::Rect;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::mpsc;
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush, GetDC,
    GetTextExtentPoint32W, MonitorFromPoint, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
    TextOutW, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    FF_SWISS, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassExW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    ULW_ALPHA, WNDCLASSEXW, WNDCLASS_STYLES, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const OVERLAY_CLASS_NAME: &str = "0VR1D3GuideOverlayClass";

// Design tokens from docs/specs/interface.md §6.
const ACCENT_R: u8 = 0xFF;
const ACCENT_G: u8 = 0x7A;
const ACCENT_B: u8 = 0x45;
const TINT_ALPHA: u8 = 20; // ~8% opacity rgba(255, 122, 69, 0.08)

const PILL_BG_R: u8 = 0x16;
const PILL_BG_G: u8 = 0x16;
const PILL_BG_B: u8 = 0x19;

const TEXT_R: u8 = 0xF4;
const TEXT_G: u8 = 0xF4;
const TEXT_B: u8 = 0xF5;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Premultiplied BGRA pixel packed as little-endian `u32`.
#[inline]
fn premul_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let a16 = a as u16;
    let rp = ((r as u16 * a16 + 127) / 255) as u8;
    let gp = ((g as u16 * a16 + 127) / 255) as u8;
    let bp = ((b as u16 * a16 + 127) / 255) as u8;
    ((a as u32) << 24) | ((rp as u32) << 16) | ((gp as u32) << 8) | (bp as u32)
}

/// Alpha-blend a source color `(sr, sg, sb, sa)` over an existing premultiplied BGRA pixel.
#[inline]
fn blend_over_premul(dst: u32, sr: u8, sg: u8, sb: u8, sa: u8) -> u32 {
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return premul_bgra(sr, sg, sb, 255);
    }
    let da = ((dst >> 24) & 0xFF) as u16;
    let dr = ((dst >> 16) & 0xFF) as u16;
    let dg = ((dst >> 8) & 0xFF) as u16;
    let db = (dst & 0xFF) as u16;

    let a = sa as u16;
    let inv_a = 255 - a;
    let srp = (sr as u16 * a + 127) / 255;
    let sgp = (sg as u16 * a + 127) / 255;
    let sbp = (sb as u16 * a + 127) / 255;

    let out_a = (a + (da * inv_a + 127) / 255).min(255) as u8;
    let out_r = (srp + (dr * inv_a + 127) / 255).min(255) as u8;
    let out_g = (sgp + (dg * inv_a + 127) / 255).min(255) as u8;
    let out_b = (sbp + (db * inv_a + 127) / 255).min(255) as u8;
    ((out_a as u32) << 24) | ((out_r as u32) << 16) | ((out_g as u32) << 8) | (out_b as u32)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct ScreenDcGuard(HDC);
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDcGuard(HDC);
impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct FontGuard(HFONT);
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct SelectGuard {
    dc: HDC,
    prev: HGDIOBJ,
}
impl Drop for SelectGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.dc, self.prev);
            }
        }
    }
}

fn create_dib_32(dc: HDC, width: i32, height: i32) -> Result<(HBITMAP, *mut u32), String> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative height creates a top-down DIB so row 0 is the top edge.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbm = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
        .map_err(|e| format!("CreateDIBSection failed: {e}"))?;
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(hbm.into());
        }
        return Err("CreateDIBSection returned null pixel buffer".into());
    }
    Ok((hbm, bits.cast::<u32>()))
}

fn dpi_for_rect(rect: &Rect) -> u32 {
    let center = POINT {
        x: rect.x.saturating_add(rect.w / 2),
        y: rect.y.saturating_add(rect.h / 2),
    };
    let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
    let mut dpi_x: u32 = 96;
    let mut dpi_y: u32 = 96;
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x >= 72
    {
        dpi_x
    } else {
        96
    }
}

fn create_overlay_hwnd() -> Result<HWND, String> {
    enable_per_monitor_dpi_aware();
    let hmod =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
    let hinst: HINSTANCE = hmod.into();
    let class_w = to_wide_null(OVERLAY_CLASS_NAME);

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(overlay_wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_w.as_ptr()),
        ..Default::default()
    };

    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        return Err("RegisterClassExW failed for GuideOverlay".into());
    }

    let title_w = to_wide_null("0VR1D3 Guide Overlay");
    let ex_style =
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW failed for GuideOverlay: {e}"))?;

    // Exclude the overlay from screen capture so screenshots/WGC never see it.
    let _ = set_window_exclude_from_capture(hwnd.0 as isize);
    Ok(hwnd)
}

fn draw_box(pixels: &mut [u32], stride: usize, box_rect: &Rect, border: i32) {
    let x0 = box_rect.x.max(0);
    let y0 = box_rect.y.max(0);
    let x1 = box_rect.x.saturating_add(box_rect.w);
    let y1 = box_rect.y.saturating_add(box_rect.h);
    let border_px = premul_bgra(ACCENT_R, ACCENT_G, ACCENT_B, 255);

    for y in y0..y1 {
        let row = y as usize * stride;
        let on_top_bottom = y < y0 + border || y >= y1 - border;
        for x in x0..x1 {
            let idx = row + x as usize;
            if idx >= pixels.len() {
                continue;
            }
            let on_left_right = x < x0 + border || x >= x1 - border;
            if on_top_bottom || on_left_right {
                pixels[idx] = border_px;
            } else {
                pixels[idx] =
                    blend_over_premul(pixels[idx], ACCENT_R, ACCENT_G, ACCENT_B, TINT_ALPHA);
            }
        }
    }
}

fn draw_pill_bg(pixels: &mut [u32], stride: usize, pill: &Rect, border: i32, radius: i32) {
    let x0 = pill.x.max(0);
    let y0 = pill.y.max(0);
    let x1 = pill.x.saturating_add(pill.w);
    let y1 = pill.y.saturating_add(pill.h);
    let r = radius.min(pill.w / 2).min(pill.h / 2).max(0);
    let fill = premul_bgra(PILL_BG_R, PILL_BG_G, PILL_BG_B, 255);
    let stroke = premul_bgra(ACCENT_R, ACCENT_G, ACCENT_B, 255);

    for y in y0..y1 {
        let dy = if y < y0 + r {
            (y0 + r) - y
        } else if y >= y1 - r {
            y - (y1 - 1 - r)
        } else {
            0
        };
        let row = y as usize * stride;
        for x in x0..x1 {
            let dx = if x < x0 + r {
                (x0 + r) - x
            } else if x >= x1 - r {
                x - (x1 - 1 - r)
            } else {
                0
            };
            let dist_sq = dx * dx + dy * dy;
            if r > 0 && dist_sq > r * r {
                continue;
            }
            let idx = row + x as usize;
            if idx >= pixels.len() {
                continue;
            }
            let inner_r = (r - border).max(0);
            let on_edge = x < x0 + border
                || x >= x1 - border
                || y < y0 + border
                || y >= y1 - border
                || (r > 0 && dist_sq > inner_r * inner_r);
            pixels[idx] = if on_edge { stroke } else { fill };
        }
    }
}

fn render_overlay(hwnd: HWND, target: &Rect, label: &str) -> Result<(), String> {
    let dpi = dpi_for_rect(target);
    let font_height = -scale_for_dpi(13, dpi);
    let pad_x = scale_for_dpi(8, dpi);
    let pad_y = scale_for_dpi(4, dpi);
    let gap = scale_for_dpi(4, dpi);
    let pill_border = scale_for_dpi(1, dpi);
    let box_border = scale_for_dpi(OVERLAY_BORDER_PX, dpi).max(OVERLAY_BORDER_PX);
    let radius = scale_for_dpi(5, dpi);

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err("GetDC(None) failed".into());
    }
    let _screen_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        return Err("CreateCompatibleDC failed".into());
    }
    let _mem_guard = MemDcGuard(mem_dc);

    let face_w = to_wide_null("Segoe UI");
    let hfont = unsafe {
        CreateFontW(
            font_height,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            PCWSTR(face_w.as_ptr()),
        )
    };
    if hfont.is_invalid() {
        return Err("CreateFontW failed for GuideOverlay".into());
    }
    let _font_guard = FontGuard(hfont);
    let _font_sel = SelectGuard {
        dc: mem_dc,
        prev: unsafe { SelectObject(mem_dc, hfont.into()) },
    };

    let label_w = to_wide(label);
    let mut text_sz = SIZE::default();
    if !label_w.is_empty() {
        unsafe {
            let _ = GetTextExtentPoint32W(mem_dc, &label_w, &mut text_sz);
        }
    }
    let text_w = text_sz.cx.max(1);
    let text_h = text_sz.cy.max(scale_for_dpi(16, dpi));
    let pill_w = text_w
        .saturating_add(pad_x * 2)
        .saturating_add(pill_border * 2);
    let pill_h = text_h
        .saturating_add(pad_y * 2)
        .saturating_add(pill_border * 2);

    let desktop = virtual_desktop();
    let Some(layout): Option<OverlayLayout> =
        compute_overlay_layout(target, pill_w, pill_h, desktop, box_border, gap)
    else {
        return Err("target rect is empty; cannot show GuideOverlay".into());
    };

    // Main premultiplied BGRA surface for UpdateLayeredWindow.
    let (hbm, bits_ptr) = create_dib_32(screen_dc, layout.window_w, layout.window_h)?;
    let _bm_guard = BitmapGuard(hbm);
    let total_px = (layout.window_w as usize) * (layout.window_h as usize);
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr, total_px) };
    pixels.fill(0);

    let stride = layout.window_w as usize;
    draw_box(pixels, stride, &layout.box_rect, layout.border_px);
    draw_pill_bg(pixels, stride, &layout.pill_rect, pill_border, radius);

    // Render text onto an isolated black-bg scratch DIB so we extract clean alpha coverage
    // without GDI clobbering the layered window's alpha channel.
    if !label_w.is_empty() {
        let text_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
        if !text_dc.is_invalid() {
            let _tdc_guard = MemDcGuard(text_dc);
            let _tfont_sel = SelectGuard {
                dc: text_dc,
                prev: unsafe { SelectObject(text_dc, hfont.into()) },
            };
            if let Ok((tbm, tbits_ptr)) = create_dib_32(screen_dc, text_w, text_h) {
                let _tbm_guard = BitmapGuard(tbm);
                let _tbm_sel = SelectGuard {
                    dc: text_dc,
                    prev: unsafe { SelectObject(text_dc, tbm.into()) },
                };
                let tslice = unsafe {
                    std::slice::from_raw_parts_mut(tbits_ptr, (text_w as usize) * (text_h as usize))
                };
                tslice.fill(0);
                unsafe {
                    let _ = SetBkMode(text_dc, TRANSPARENT);
                    let _ = SetTextColor(text_dc, COLORREF(0x00FF_FFFF));
                    let _ = TextOutW(text_dc, 0, 0, &label_w);
                    let _ = GdiFlush();
                }

                let dst_x0 = layout.pill_rect.x + pill_border + pad_x;
                let dst_y0 = layout.pill_rect.y + pill_border + pad_y;
                let tw = text_w as usize;
                for sy in 0..text_h {
                    let dy = dst_y0 + sy;
                    if dy < 0 || dy >= layout.window_h {
                        continue;
                    }
                    let srow = sy as usize * tw;
                    let drow = dy as usize * stride;
                    for sx in 0..text_w {
                        let dx = dst_x0 + sx;
                        if dx < 0 || dx >= layout.window_w {
                            continue;
                        }
                        let spx = tslice[srow + sx as usize];
                        let r = ((spx >> 16) & 0xFF) as u8;
                        let g = ((spx >> 8) & 0xFF) as u8;
                        let b = (spx & 0xFF) as u8;
                        let cov = r.max(g).max(b);
                        if cov > 0 {
                            let idx = drow + dx as usize;
                            pixels[idx] =
                                blend_over_premul(pixels[idx], TEXT_R, TEXT_G, TEXT_B, cov);
                        }
                    }
                }
            }
        }
    }

    // Bind main DIB into mem_dc and commit to the layered window at physical virtual-desktop coordinates.
    let _bm_sel = SelectGuard {
        dc: mem_dc,
        prev: unsafe { SelectObject(mem_dc, hbm.into()) },
    };
    let pt_dst = POINT {
        x: layout.window_x,
        y: layout.window_y,
    };
    let win_size = SIZE {
        cx: layout.window_w,
        cy: layout.window_h,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    unsafe {
        UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            Some(&pt_dst),
            Some(&win_size),
            Some(mem_dc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
    .map_err(|e| format!("UpdateLayeredWindow failed: {e}"))?;

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            layout.window_x,
            layout.window_y,
            layout.window_w,
            layout.window_h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    Ok(())
}

enum OverlayCmd {
    Show {
        rect: Rect,
        label: String,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Hide,
    Shutdown,
}

/// Handle to the native Win32 `GuideOverlay` window living on its own message-pump thread.
pub struct GuideOverlay {
    tx: mpsc::Sender<OverlayCmd>,
}

impl Default for GuideOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl GuideOverlay {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<OverlayCmd>();
        let _ = thread::Builder::new()
            .name("ovr1d3-guide-overlay".into())
            .spawn(move || {
                let mut hwnd_opt: Option<HWND> = None;
                let mut msg = MSG::default();

                'main: loop {
                    // Drain pending Win32 messages without blocking.
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }

                    match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                        Ok(OverlayCmd::Show { rect, label, reply }) => {
                            let res = (|| {
                                let hwnd = match hwnd_opt {
                                    Some(h) => h,
                                    None => {
                                        let h = create_overlay_hwnd()?;
                                        hwnd_opt = Some(h);
                                        h
                                    }
                                };
                                render_overlay(hwnd, &rect, &label)
                            })();
                            let _ = reply.send(res);
                        }
                        Ok(OverlayCmd::Hide) => {
                            if let Some(hwnd) = hwnd_opt {
                                unsafe {
                                    let _ = ShowWindow(hwnd, SW_HIDE);
                                }
                            }
                        }
                        Ok(OverlayCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            if let Some(hwnd) = hwnd_opt.take() {
                                unsafe {
                                    let _ = DestroyWindow(hwnd);
                                }
                            }
                            break 'main;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
            });
        Self { tx }
    }

    /// Show the click-through highlight box and pill label at exact physical pixels.
    pub fn show(&self, rect: Rect, label: &str) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(OverlayCmd::Show {
                rect,
                label: label.to_string(),
                reply: reply_tx,
            })
            .map_err(|_| "GuideOverlay thread is not running".to_string())?;
        reply_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| "GuideOverlay show timed out".to_string())?
    }

    /// Hide the overlay immediately.
    pub fn hide(&self) {
        let _ = self.tx.send(OverlayCmd::Hide);
    }
}

impl Drop for GuideOverlay {
    fn drop(&mut self) {
        let _ = self.tx.send(OverlayCmd::Shutdown);
    }
}
