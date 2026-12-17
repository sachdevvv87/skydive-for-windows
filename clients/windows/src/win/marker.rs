//! The on-screen marker: a blue ring drawn where iBot is about to click,
//! drag or scroll (and, in dry run, where it would). A small topmost window
//! that mouse clicks pass through, never activated, and left out of screen
//! capture (WDA_EXCLUDEFROMCAPTURE), so the model never sees it. It runs on a
//! thread of its own; showing it posts a message, so a slow window never
//! holds up input.

use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, Ellipse, EndPaint, FillRect, GetStockObject, HGDIOBJ,
    NULL_BRUSH, PAINTSTRUCT, PS_SOLID, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, KillTimer,
    LWA_COLORKEY, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE, WM_DESTROY, WM_PAINT, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

const WM_SHOW: u32 = WM_APP + 7;
const SIZE: i32 = 56;
const RING: i32 = 5;
const HIDE_TIMER: usize = 1;
const SHOW_MS: u32 = 900;
/// Painted where the window should be see-through (the colour key).
const KEY: COLORREF = COLORREF(0x00FF00FF);
/// iBot blue, 0x00BBGGRR.
const BLUE: COLORREF = COLORREF(0x00FF8542);

pub struct Marker {
    hwnd: isize,
    handle: Option<thread::JoinHandle<()>>,
}

impl Marker {
    /// Starts the marker thread. None if the window cannot be made: the
    /// marker is a help, never a reason to fail a run.
    pub fn start() -> Option<Marker> {
        let (tx, rx) = channel::<isize>();
        let handle = thread::Builder::new()
            .name("ibot-marker".into())
            .spawn(move || marker_thread(tx))
            .ok()?;
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(h) if h != 0 => Some(Marker { hwnd: h, handle: Some(handle) }),
            _ => None,
        }
    }

    /// Shows the ring centred on `(x, y)`, virtual-desktop pixels.
    pub fn show(&self, x: f64, y: f64) {
        let (x, y) = (x.round() as i32, y.round() as i32);
        // SAFETY: posting to the marker window this struct created.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_SHOW,
                WPARAM(x as isize as usize),
                LPARAM(y as isize),
            );
        }
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        // SAFETY: closing the window this struct created; its thread then ends.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn marker_thread(ready: std::sync::mpsc::Sender<isize>) {
    // SAFETY: one window and its message loop, on this thread.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            let _ = ready.send(0);
            return;
        };
        let class = w!("iBotMarker");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = match CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("iBot marker"),
            WS_POPUP,
            0,
            0,
            SIZE,
            SIZE,
            None,
            None,
            Some(instance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = ready.send(0);
                return;
            }
        };
        let _ = SetLayeredWindowAttributes(hwnd, KEY, 0, LWA_COLORKEY);
        // Older Windows (before 10 2004) refuses this: then no marker at all,
        // so it can never end up in a frame sent to the model.
        if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
            let _ = DestroyWindow(hwnd);
            let _ = ready.send(0);
            return;
        }
        let _ = ready.send(hwnd.0 as isize);
        let mut msg = MSG::default();
        while crate::hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) == crate::hooks::Pumped::Message {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by Windows on the marker thread for the marker window.
    unsafe {
        match msg {
            WM_SHOW => {
                let (x, y) = (wparam.0 as isize as i32, lparam.0 as i32);
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    x - SIZE / 2,
                    y - SIZE / 2,
                    SIZE,
                    SIZE,
                    SWP_NOACTIVATE,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                SetTimer(Some(hwnd), HIDE_TIMER, SHOW_MS, None);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == HIDE_TIMER => {
                let _ = KillTimer(Some(hwnd), HIDE_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let key = CreateSolidBrush(KEY);
                FillRect(dc, &ps.rcPaint, key);
                let pen = CreatePen(PS_SOLID, RING, BLUE);
                let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
                let _ = Ellipse(dc, RING, RING, SIZE - RING, SIZE - RING);
                SelectObject(dc, old_brush);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let _ = DeleteObject(HGDIOBJ(key.0));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
