//! The short white flash some Mac apps draw around the pointer on every click. Its own thread
//! owns a tiny layered, click-through window that it moves to wherever the click was.
use crate::util;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: i32 = 180;
const HALF: i32 = SIZE / 2;
const MS: f32 = 530.0;
const TIMER: usize = 1;
/// Four dashes, equally spaced, clustered over the pointer's upper-left (in degrees, 0° = right, 90° = down).
const ANGLES: [f32; 4] = [195.0, 225.0, 255.0, 285.0];

static THREAD: AtomicU32 = AtomicU32::new(0);
/// Whether a click should flash at all; the hook stays installed either way.
pub static ON: AtomicBool = AtomicBool::new(true);

thread_local! {
    static WINDOW: Cell<Option<HWND>> = const { Cell::new(None) };
    static START: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// A `SIZE`×`SIZE` premultiplied BGRA frame: four short dashes over the upper-left, further out
/// and fainter as `t` grows, each along its own radial direction.
fn frame(t: f32) -> Vec<u8> {
    let mut buf = vec![0u8; (SIZE * SIZE * 4) as usize];
    let fade = 1.0 - t;
    if fade <= 0.0 {
        return buf;
    }
    let r = 14.0 + 24.0 * t;
    let len = 13.0 - 4.0 * t;
    let (cx, cy) = (HALF as f32, HALF as f32);
    for deg in ANGLES {
        let a = deg.to_radians();
        let (dx, dy) = (a.cos(), a.sin());
        line(&mut buf, cx + dx * r, cy + dy * r, cx + dx * (r + len), cy + dy * (r + len), fade);
    }
    buf
}
fn line(buf: &mut [u8], x0: f32, y0: f32, x1: f32, y1: f32, fade: f32) {
    let steps = 20;
    for s in 0..=steps {
        let f = s as f32 / steps as f32;
        dot(buf, x0 + (x1 - x0) * f, y0 + (y1 - y0) * f, 1.7, fade);
    }
}
fn dot(buf: &mut [u8], x: f32, y: f32, r: f32, fade: f32) {
    let x0 = ((x - r).floor() as i32).max(0);
    let x1 = ((x + r).ceil() as i32).min(SIZE - 1);
    let y0 = ((y - r).floor() as i32).max(0);
    let y1 = ((y + r).ceil() as i32).min(SIZE - 1);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = (((px as f32) - x).powi(2) + ((py as f32) - y).powi(2)).sqrt();
            if d <= r {
                let a = ((1.0 - d / r) * fade * 255.0) as u8;
                let i = ((py * SIZE + px) * 4) as usize;
                for c in 0..4 {
                    buf[i + c] = buf[i + c].max(a);
                }
            }
        }
    }
}

fn paint(hwnd: HWND, t: f32) {
    unsafe {
        let buf = frame(t);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: SIZE, biHeight: -SIZE, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(buf.as_ptr(), bits as *mut u8, buf.len());
            let old = SelectObject(mem, bmp.into());
            let size = SIZE { cx: SIZE, cy: SIZE };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(hwnd, Some(screen), None, Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_TIMER {
            let elapsed = START.with(|s| s.get()).map_or(MS, |t| t.elapsed().as_secs_f32() * 1000.0);
            let t = (elapsed / MS).min(1.0);
            if t >= 1.0 {
                let _ = KillTimer(Some(hwnd), TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                paint(hwnd, t);
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}

unsafe extern "system" fn hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == HC_ACTION as i32 && w.0 as u32 == WM_LBUTTONDOWN && ON.load(Relaxed) {
            let m = &*(l.0 as *const MSLLHOOKSTRUCT);
            if let Some(hwnd) = WINDOW.with(|c| c.get()) {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), m.pt.x - HALF, m.pt.y - HALF, SIZE, SIZE, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                START.with(|s| s.set(Some(Instant::now())));
                paint(hwnd, 0.0);
                let _ = SetTimer(Some(hwnd), TIMER, 16, None);
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}

/// Install the hook and its window. Does nothing if it is already there.
pub fn start() {
    if THREAD.load(Relaxed) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    util::thread("click-fx", move || unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class = windows::core::w!("SmoothClickFx");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            SIZE,
            SIZE,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default();
        WINDOW.with(|c| c.set(Some(hwnd)));
        let h = SetWindowsHookExW(WH_MOUSE_LL, Some(hook), None, 0);
        THREAD.store(GetCurrentThreadId(), Relaxed);
        let _ = tx.send(());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Ok(h) = h {
            let _ = UnhookWindowsHookEx(h);
        }
        THREAD.store(0, Relaxed);
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
}

/// Remove the hook and its window entirely.
pub fn stop() {
    let t = THREAD.load(Relaxed);
    if t != 0 {
        unsafe {
            let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        for _ in 0..50 {
            if THREAD.load(Relaxed) == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}
