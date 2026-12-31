//! Single-window screenshot capture via Windows Graphics Capture with `PrintWindow`
//! fallback (Spec M6, Windows only).
//!
//! Captures ONLY the target HWND via `IGraphicsCaptureItemInterop::CreateForWindow`
//! (never the full desktop, and 0VR1D3's own windows are excluded via `WDA_EXCLUDEFROMCAPTURE`).
//! Because Windows 11 24H2+ throttles WGC frames on idle/static windows:
//! - At 1.2s without a frame, sends a harmless `RedrawWindow` nudge (no focus change, no input).
//! - At 2.5s (or on any WGC error), drops the session/frame pool cleanly so no yellow border
//!   leaks and falls back to `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT)`.
//! - Hard outer timeout guarantees `capture_window_png` never hangs past 3 seconds.

use crate::input_math::{downscale_bgra_to_rgba, encode_rgba_png, CaptureMeta};
use crate::uia_worker::get_window_rect;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{factory, Interface};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    RedrawWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PW_RENDERFULLCONTENT};

const WGC_NUDGE_TIMEOUT: Duration = Duration::from_millis(1_200);
const CAPTURE_FRAME_TIMEOUT: Duration = Duration::from_millis(2_500);
const CAPTURE_THREAD_TIMEOUT: Duration = Duration::from_millis(2_650);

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

struct BitmapGuard {
    dc: HDC,
    prev: HGDIOBJ,
    bmp: HBITMAP,
}
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.dc, self.prev);
            }
        }
        if !self.bmp.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.bmp.into());
            }
        }
    }
}

/// Fallback single-window capture using `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT)`.
/// Captures ONLY `hwnd_raw` and scales to `<= 1280 px` wide PNG with identical `CaptureMeta`.
fn capture_with_print_window(hwnd_raw: isize) -> Result<(Vec<u8>, CaptureMeta), String> {
    if hwnd_raw == 0 {
        return Err("cannot capture null HWND".into());
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("target window is no longer open".into());
    }
    let window_rect = get_window_rect(hwnd_raw)?;
    if window_rect.w <= 0 || window_rect.h <= 0 {
        return Err("target window has empty bounds (is it minimized?)".into());
    }
    let w = window_rect.w as u32;
    let h = window_rect.h as u32;

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err("GetDC(NULL) failed during PrintWindow fallback".into());
    }
    let _screen_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        return Err("CreateCompatibleDC failed during PrintWindow fallback".into());
    }
    let _mem_guard = MemDcGuard(mem_dc);

    let bmp = unsafe { CreateCompatibleBitmap(screen_dc, window_rect.w, window_rect.h) };
    if bmp.is_invalid() {
        return Err("CreateCompatibleBitmap failed during PrintWindow fallback".into());
    }
    let prev = unsafe { SelectObject(mem_dc, bmp.into()) };
    let _bmp_guard = BitmapGuard {
        dc: mem_dc,
        prev,
        bmp,
    };

    let printed =
        unsafe { PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }.as_bool();
    if !printed {
        return Err("PrintWindow(PW_RENDERFULLCONTENT) failed".into());
    }

    let row_pitch = (w as usize)
        .checked_mul(4)
        .ok_or_else(|| "PrintWindow row pitch overflow".to_string())?;
    let total_bytes = row_pitch
        .checked_mul(h as usize)
        .ok_or_else(|| "PrintWindow buffer size overflow".to_string())?;
    let mut bgra = vec![0u8; total_bytes];

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: window_rect.w,
            // Negative height requests top-down BGRA rows matching D3D11 layout.
            biHeight: -window_rect.h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [Default::default(); 1],
    };
    let copied = unsafe {
        GetDIBits(
            mem_dc,
            bmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if copied <= 0 {
        return Err("GetDIBits failed during PrintWindow fallback".into());
    }

    let meta = CaptureMeta::from_dimensions(window_rect, w, h)
        .ok_or_else(|| "failed to compute PrintWindow screenshot metadata".to_string())?;
    let rgba = downscale_bgra_to_rgba(
        &bgra,
        row_pitch,
        w,
        h,
        meta.scaled_width,
        meta.scaled_height,
    )?;
    let png_bytes = encode_rgba_png(&rgba, meta.scaled_width, meta.scaled_height)?;
    Ok((png_bytes, meta))
}

struct WinRtGuard(bool);
impl Drop for WinRtGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

struct SessionCloseGuard(Option<GraphicsCaptureSession>);
impl Drop for SessionCloseGuard {
    fn drop(&mut self) {
        if let Some(s) = self.0.take() {
            let _ = s.Close();
        }
    }
}

struct PoolCloseGuard(Option<Direct3D11CaptureFramePool>);
impl Drop for PoolCloseGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = p.Close();
        }
    }
}

struct MapGuard<'a> {
    ctx: &'a ID3D11DeviceContext,
    tex: &'a ID3D11Texture2D,
}
impl Drop for MapGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.ctx.Unmap(self.tex, 0);
        }
    }
}

fn create_d3d_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let levels = [
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let no_adapter: Option<&IDXGIAdapter> = None;

    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let res = unsafe {
            D3D11CreateDevice(
                no_adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if res.is_ok() {
            if let (Some(d), Some(c)) = (device, context) {
                return Ok((d, c));
            }
        }
    }
    Err("D3D11CreateDevice failed on both hardware and WARP adapters".into())
}

fn capture_on_mta_thread(hwnd_raw: isize) -> Result<(Vec<u8>, CaptureMeta), String> {
    if hwnd_raw == 0 {
        return Err("cannot capture null HWND".into());
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err("target window is no longer open".into());
    }

    let hr = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let _winrt_guard = WinRtGuard(hr.is_ok());

    if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        return Err("Windows Graphics Capture is not supported on this OS".into());
    }

    let window_rect = get_window_rect(hwnd_raw)?;
    if window_rect.w <= 0 || window_rect.h <= 0 {
        return Err("target window has empty bounds (is it minimized?)".into());
    }

    let (d3d_device, d3d_context) = create_d3d_device()?;
    let dxgi_device: IDXGIDevice = d3d_device
        .cast()
        .map_err(|e| format!("cast IDXGIDevice failed: {e}"))?;
    let winrt_device_inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
        .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice failed: {e}"))?;
    let winrt_device: IDirect3DDevice = winrt_device_inspectable
        .cast()
        .map_err(|e| format!("cast IDirect3DDevice failed: {e}"))?;

    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| format!("IGraphicsCaptureItemInterop factory failed: {e}"))?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
        .map_err(|e| format!("CreateForWindow failed: {e}"))?;
    let item_size = item
        .Size()
        .map_err(|e| format!("GraphicsCaptureItem::Size failed: {e}"))?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Err("capture item reported empty dimensions".into());
    }

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        item_size,
    )
    .map_err(|e| format!("CreateFreeThreaded failed: {e}"))?;
    let pool_guard = PoolCloseGuard(Some(frame_pool.clone()));

    let session = frame_pool
        .CreateCaptureSession(&item)
        .map_err(|e| format!("CreateCaptureSession failed: {e}"))?;
    // Best-effort border/cursor suppression (may require OS support/capability on older builds).
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    session
        .StartCapture()
        .map_err(|e| format!("StartCapture failed: {e}"))?;
    let session_guard = SessionCloseGuard(Some(session));

    let start = Instant::now();
    let nudge_at = start + WGC_NUDGE_TIMEOUT;
    let deadline = start + CAPTURE_FRAME_TIMEOUT;
    let mut nudged = false;
    let frame = loop {
        if let Ok(f) = frame_pool.TryGetNextFrame() {
            break f;
        }
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return Err("target window closed during capture".into());
        }
        let now = Instant::now();
        if !nudged && now >= nudge_at {
            nudged = true;
            // Harmless repaint nudge for static/idle windows throttled by Win11 24H2+ WGC.
            unsafe {
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW);
            }
        }
        if now >= deadline {
            return Err("timed out waiting for Windows Graphics Capture frame".into());
        }
        thread::sleep(Duration::from_millis(15));
    };

    let surface = frame
        .Surface()
        .map_err(|e| format!("frame.Surface() failed: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|e| format!("cast IDirect3DDxgiInterfaceAccess failed: {e}"))?;
    let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
        .map_err(|e| format!("GetInterface<ID3D11Texture2D> failed: {e}"))?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        src_tex.GetDesc(&mut desc);
    }
    if desc.Width == 0 || desc.Height == 0 {
        return Err("captured texture has zero dimensions".into());
    }
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(format!(
            "unexpected capture texture pixel format: {:?}",
            desc.Format
        ));
    }

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging_opt: Option<ID3D11Texture2D> = None;
    unsafe { d3d_device.CreateTexture2D(&staging_desc, None, Some(&mut staging_opt)) }
        .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
    let staging =
        staging_opt.ok_or_else(|| "staging texture creation returned None".to_string())?;

    unsafe {
        d3d_context.CopyResource(&staging, &src_tex);
    }

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { d3d_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("D3D11 Map(staging) failed: {e}"))?;
    let map_guard = MapGuard {
        ctx: &d3d_context,
        tex: &staging,
    };

    if mapped.pData.is_null() {
        return Err("D3D11 mapped pointer is null".into());
    }
    let row_pitch = mapped.RowPitch as usize;
    let total_bytes = row_pitch
        .checked_mul(desc.Height as usize)
        .ok_or_else(|| "mapped texture buffer overflow".to_string())?;

    // SAFETY: `mapped.pData` stays valid until `map_guard` calls `Unmap` below, and the GPU
    // staging texture allocation covers `RowPitch * Height` bytes for `D3D11_MAP_READ`.
    let bgra = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total_bytes) };
    let meta = CaptureMeta::from_dimensions(window_rect, desc.Width, desc.Height)
        .ok_or_else(|| "failed to compute screenshot metadata".to_string())?;
    let rgba = downscale_bgra_to_rgba(
        bgra,
        row_pitch,
        desc.Width,
        desc.Height,
        meta.scaled_width,
        meta.scaled_height,
    )?;

    drop(map_guard);
    let _ = frame.Close();
    drop(session_guard);
    drop(pool_guard);

    let png_bytes = encode_rgba_png(&rgba, meta.scaled_width, meta.scaled_height)?;
    Ok((png_bytes, meta))
}

/// Capture a single target window via Windows Graphics Capture on a dedicated WinRT MTA thread,
/// falling back cleanly to `PrintWindow(PW_RENDERFULLCONTENT)` within 3 seconds if WGC stalls
/// or fails (e.g., idle/static Windows 11 24H2+ windows).
pub fn capture_window_png(hwnd_raw: isize) -> Result<(Vec<u8>, CaptureMeta), String> {
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = thread::Builder::new()
        .name("ovr1d3-wgc".into())
        .spawn(move || {
            let _ = tx.send(capture_on_mta_thread(hwnd_raw));
        });

    let wgc_err = match spawned {
        Ok(_) => match rx.recv_timeout(CAPTURE_THREAD_TIMEOUT) {
            Ok(Ok(ok)) => return Ok(ok),
            Ok(Err(err)) => err,
            Err(mpsc::RecvTimeoutError::Timeout) => "Windows Graphics Capture timed out".into(),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                "WGC capture thread terminated unexpectedly".into()
            }
        },
        Err(e) => format!("failed to spawn WGC thread: {e}"),
    };

    eprintln!("[0VR1D3] WGC fallback -> PrintWindow: {wgc_err}");
    capture_with_print_window(hwnd_raw)
        .map_err(|pw_err| format!("{wgc_err}; PrintWindow: {pw_err}"))
}
