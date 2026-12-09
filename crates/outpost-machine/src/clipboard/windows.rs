//! 100% native Windows clipboard using Win32 delayed-rendering (`WM_RENDERFORMAT` /
//! `WM_RENDERALLFORMATS`) on a private message-only window (`HWND_MESSAGE`), offering both
//! `CF_DIB` and registered `"PNG"` formats with zero PowerShell or C# `Add-Type`.

use super::ensure_png;
use crate::error::{MachineError, MachineResult};
use crate::inline_images::TerminalImage;
use crate::state::StateDir;
use image::ImageFormat;
use std::io::Cursor;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_RGB};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardOwner, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW,
    PeekMessageW, RegisterClassW, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, HWND_MESSAGE,
    MSG, PM_REMOVE, WM_RENDERALLFORMATS, WM_RENDERFORMAT, WNDCLASSW,
};

const CF_DIB: u32 = 8;

struct DelayedState {
    png: Vec<u8>,
    dib: Vec<u8>,
    png_format: u32,
    was_read: Arc<AtomicBool>,
}

fn encode_cf_dib(png: &[u8]) -> MachineResult<Vec<u8>> {
    let img = image::ImageReader::with_format(Cursor::new(png), ImageFormat::Png)
        .decode()
        .map_err(|_| MachineError::bad_request("Could not decode the clipboard image."))?
        .into_rgba8();
    let (w, h) = img.dimensions();
    let row_bytes = (w as usize) * 4;
    let pixel_bytes = row_bytes * (h as usize);
    let hdr = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32, // positive = bottom-up DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: pixel_bytes as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let mut out = Vec::with_capacity(std::mem::size_of::<BITMAPINFOHEADER>() + pixel_bytes);
    let hdr_slice = unsafe {
        std::slice::from_raw_parts(
            (&hdr as *const BITMAPINFOHEADER).cast::<u8>(),
            std::mem::size_of::<BITMAPINFOHEADER>(),
        )
    };
    out.extend_from_slice(hdr_slice);
    // Write rows bottom-to-top in BGRA order.
    for y in (0..h).rev() {
        for x in 0..w {
            let p = img.get_pixel(x, y).0;
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    Ok(out)
}

unsafe fn set_global_clipboard_bytes(format: u32, bytes: &[u8]) -> bool {
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if hmem.is_null() {
            return false;
        }
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            return false;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        GlobalUnlock(hmem);
        !SetClipboardData(format, hmem).is_null()
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DelayedState;
        if !state_ptr.is_null() {
            let st = &*state_ptr;
            if msg == WM_RENDERFORMAT {
                let fmt = wparam as u32;
                if fmt == st.png_format && set_global_clipboard_bytes(st.png_format, &st.png) {
                    st.was_read.store(true, Ordering::SeqCst);
                } else if fmt == CF_DIB && set_global_clipboard_bytes(CF_DIB, &st.dib) {
                    st.was_read.store(true, Ordering::SeqCst);
                }
                return 0;
            }
            if msg == WM_RENDERALLFORMATS {
                if OpenClipboard(hwnd) != 0 {
                    let _ = set_global_clipboard_bytes(st.png_format, &st.png);
                    let _ = set_global_clipboard_bytes(CF_DIB, &st.dib);
                    CloseClipboard();
                }
                return 0;
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

pub struct WinClipboard {
    state: StateDir,
    closed: Arc<AtomicBool>,
}

impl WinClipboard {
    pub fn new(state: StateDir) -> Self {
        Self { state, closed: Arc::new(AtomicBool::new(false)) }
    }

    pub async fn paste(
        &self,
        image: &TerminalImage,
        send_key: Box<dyn FnOnce() -> MachineResult<()> + Send>,
    ) -> MachineResult<bool> {
        let _lock = self.state.lock("system-clipboard", Duration::from_secs(0)).await?;
        let img_clone = image.clone();
        let closed = self.closed.clone();

        tokio::task::spawn_blocking(move || {
            let png = ensure_png(&img_clone)?;
            let dib = encode_cf_dib(&png)?;
            let was_read = Arc::new(AtomicBool::new(false));
            let png_name: Vec<u16> = "PNG\0".encode_utf16().collect();
            let class_name: Vec<u16> = "OutpostClipboardWnd\0".encode_utf16().collect();

            unsafe {
                let png_format = RegisterClipboardFormatW(png_name.as_ptr());
                if png_format == 0 {
                    return Err(MachineError::internal("Could not register PNG clipboard format."));
                }
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    lpszClassName: class_name.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                );
                if hwnd.is_null() {
                    return Err(MachineError::internal("Could not create clipboard window."));
                }

                let delayed = Box::new(DelayedState {
                    png: png.clone(),
                    dib: dib.clone(),
                    png_format,
                    was_read: was_read.clone(),
                });
                let delayed_ptr = Box::into_raw(delayed);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, delayed_ptr as isize);

                // Retry OpenClipboard briefly if another app holds it momentarily.
                let mut opened = false;
                for _ in 0..8 {
                    if OpenClipboard(hwnd) != 0 {
                        opened = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !opened {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    DestroyWindow(hwnd);
                    drop(Box::from_raw(delayed_ptr));
                    return Err(MachineError::internal("Could not open Windows clipboard."));
                }
                EmptyClipboard();
                // Delayed rendering: NULL handle causes Windows to send WM_RENDERFORMAT on paste!
                SetClipboardData(png_format, ptr::null_mut());
                SetClipboardData(CF_DIB, ptr::null_mut());
                CloseClipboard();

                let send_res = send_key();
                if send_res.is_ok() {
                    let deadline = Instant::now() + Duration::from_secs(8);
                    let mut msg: MSG = std::mem::zeroed();
                    while !was_read.load(Ordering::SeqCst)
                        && !closed.load(Ordering::SeqCst)
                        && GetClipboardOwner() == hwnd
                        && Instant::now() < deadline
                    {
                        while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }

                // Materialize both formats before destroying the owner window so subsequent pastes work.
                if GetClipboardOwner() == hwnd && OpenClipboard(hwnd) != 0 {
                    let _ = set_global_clipboard_bytes(png_format, &png);
                    let _ = set_global_clipboard_bytes(CF_DIB, &dib);
                    CloseClipboard();
                }

                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                DestroyWindow(hwnd);
                drop(Box::from_raw(delayed_ptr));
                send_res?;
                Ok(was_read.load(Ordering::SeqCst))
            }
        })
        .await
        .map_err(|e| MachineError::internal(e.to_string()))?
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}
