//! The player inside the app's window.
//!
//! The app makes one child window of its main window (the *host*), black,
//! and mpv is started with `--wid` on it ([`crate::player::PlayRequest::wid`]):
//! mpv's own window becomes a child of the host and fills it, so the video,
//! mpv's OSC and the danmaku (libass) are drawn by mpv as before, only
//! inside the app. The web view says where the video area is on the page
//! (`player_view`, CSS pixels), the host is placed there in device pixels
//! (the window's scale factor, so DPI and a move to another display are
//! right), on top of the web view's own window; off the page (nothing
//! plays, or the page has no video area) it is hidden.
//!
//! Full screen: mpv's own `fullscreen` does nothing to an embedded window,
//! so the app follows the property instead ([`crate::player::Progress::fullscreen`]):
//! mpv's OSC button, its `f` key and a double-click flip the property, the
//! app puts its window into full screen (the display the window is on) and
//! the page lets the video area cover everything; `ESC` in mpv flips it
//! back. The page's own button sets mpv's property, so there is one source
//! of truth while something plays.
//!
//! All Win32 calls on the host run on the main thread (`run_on_main_thread`):
//! a window belongs to the thread that made it, and moving it from another
//! thread would wait on the main thread's queue.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Where the page shows the video, in CSS pixels of the web view (what the
/// page measured with `getBoundingClientRect`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// The host's place in device pixels, relative to the main window's client area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// CSS pixels to device pixels at `scale`: each edge is rounded on its own,
/// so the host's edges meet the page's neighbours (a width rounded by
/// itself could leave a one-pixel gap or overlap). `None` when there is
/// nothing to show (an empty rect, or a scale that makes no sense).
pub fn to_device(r: ViewRect, scale: f64) -> Option<DeviceRect> {
    if !(scale.is_finite() && scale > 0.0) || !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
        return None;
    }
    let left = (r.x * scale).round() as i32;
    let top = (r.y * scale).round() as i32;
    let right = ((r.x + r.w) * scale).round() as i32;
    let bottom = ((r.y + r.h) * scale).round() as i32;
    let (w, h) = (right - left, bottom - top);
    (w > 0 && h > 0).then_some(DeviceRect { x: left, y: top, w, h })
}

/// Shared by queued UI callbacks so a late dispatch always sees the latest request.
#[derive(Clone, Default)]
pub struct View(Arc<Mutex<(u64, Option<ViewRect>)>>);

impl View {
    fn current(&self) -> Option<ViewRect> {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).1
    }

    fn set(&self, seq: u64, rect: Option<ViewRect>) -> bool {
        let mut view = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if seq < view.0 {
            return false;
        }
        *view = (seq, rect);
        true
    }

    /// Where the host goes now, for a window at `scale`; `None`: hide it.
    pub fn device(&self, scale: f64) -> Option<DeviceRect> {
        self.current().and_then(|r| to_device(r, scale))
    }
}

/// What the host can do (the real one is a Win32 child window of the main
/// window, [`WinHost`]; tests record the calls).
pub trait Host: Send + Sync {
    /// the handle mpv draws into (`--wid`)
    fn wid(&self) -> isize;
    /// Resolve the view and scale together on the window thread, then place or hide.
    fn update_view(&self, view: View);
    /// the app's window full-screen or back
    fn set_fullscreen(&self, on: bool);
    /// bring the app's window to the front (播放 pressed again for what plays)
    fn focus(&self);
}

/// The embedded player's state: the host, the view the page asked for, and
/// whether the app's window is full-screen for the video.
pub struct Embed {
    host: OnceLock<Box<dyn Host>>,
    /// the video area the page asked for last (`None`: hidden), and the
    /// number of that request: the page's requests run as separate
    /// commands and may arrive out of order, an older one never wins
    view: View,
    fullscreen: AtomicBool,
}

impl Default for Embed {
    fn default() -> Self {
        Embed { host: OnceLock::new(), view: View::default(), fullscreen: AtomicBool::new(false) }
    }
}

impl Embed {
    /// The host, once the window exists (once).
    pub fn attach(&self, host: Box<dyn Host>) {
        let _ = self.host.set(host);
    }

    pub fn attached(&self) -> bool {
        self.host.get().is_some()
    }

    /// The window mpv is given (`--wid`); `None` before the window exists.
    pub fn wid(&self) -> Option<isize> {
        self.host.get().map(|h| h.wid())
    }

    /// The page says where the video area is now (`None`: no video area on
    /// the page, the host hides); `seq` numbers the page's requests, one
    /// older than the last applied is ignored. Remembered, so a scale
    /// change can place it again ([`Embed::replace`]). Returns whether it
    /// was taken.
    pub fn set_view(&self, r: Option<ViewRect>, seq: u64) -> bool {
        if !self.view.set(seq, r) {
            return false;
        }
        self.replace();
        true
    }

    /// Place the host where the page last asked, at the window's scale now
    /// (called again when the scale factor changes).
    pub fn replace(&self) {
        let Some(h) = self.host.get() else { return };
        h.update_view(self.view.clone());
    }

    /// The app's window full-screen for the video (`true`) or back. Returns
    /// whether that changed anything.
    pub fn set_fullscreen(&self, on: bool) -> bool {
        if self.fullscreen.swap(on, Ordering::SeqCst) == on {
            return false;
        }
        if let Some(h) = self.host.get() {
            h.set_fullscreen(on);
        }
        true
    }

    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.load(Ordering::SeqCst)
    }

    /// Bring the app's window to the front.
    pub fn focus(&self) {
        if let Some(h) = self.host.get() {
            h.focus();
        }
    }
}

/// The real host: a black child window of the main window (Win32).
#[cfg(all(windows, feature = "tauri"))]
pub mod win {
    use super::{Host, View};
    use tauri::{AppHandle, Manager};
    use windows_sys::core::PCWSTR;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, FillRect, GetStockObject, BLACK_BRUSH, HBRUSH, PAINTSTRUCT};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, RegisterClassExW, SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, HWND_TOP, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND,
        WM_PAINT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    };

    /// The window class of the host.
    const CLASS: &[u16] = &[
        0x41, 0x6e, 0x69, 0x6d, 0x65, 0x44, 0x65, 0x73, 0x6b, 0x74, 0x6f, 0x70, 0x50, 0x6c, 0x61, 0x79, 0x65, 0x72, 0x48, 0x6f, 0x73, 0x74, 0, // "AnimeDesktopPlayerHost\0"
    ];

    /// Black, nothing else: mpv's window covers it while something plays.
    unsafe extern "system" fn host_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: plain calls on the window that got the message
        unsafe {
            match msg {
                WM_ERASEBKGND => 1,
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let dc = BeginPaint(h, &mut ps);
                    if !dc.is_null() {
                        FillRect(dc, &ps.rcPaint, GetStockObject(BLACK_BRUSH) as HBRUSH);
                        EndPaint(h, &ps);
                    }
                    0
                }
                _ => DefWindowProcW(h, msg, w, l),
            }
        }
    }

    /// Make the host as a hidden child of `parent` (the main window). Must
    /// run on the thread that owns `parent` (Tauri's main thread).
    pub fn create_host(parent: isize) -> anyhow::Result<isize> {
        // SAFETY: plain Win32 calls; the class is registered once (a second
        // registration fails and is ignored, the class is there)
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(host_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: GetStockObject(BLACK_BRUSH) as HBRUSH,
                lpszMenuName: std::ptr::null(),
                lpszClassName: CLASS.as_ptr() as PCWSTR,
                hIconSm: std::ptr::null_mut(),
            };
            let _ = RegisterClassExW(&class);
            let h = CreateWindowExW(
                0,
                CLASS.as_ptr() as PCWSTR,
                std::ptr::null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent as HWND,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if h.is_null() {
                anyhow::bail!("建立播放器的子視窗失敗：{}", std::io::Error::last_os_error());
            }
            Ok(h as isize)
        }
    }

    /// The host in the app's main window.
    pub struct WinHost {
        app: AppHandle,
        hwnd: isize,
    }

    impl WinHost {
        pub fn new(app: AppHandle, hwnd: isize) -> WinHost {
            WinHost { app, hwnd }
        }

        fn window(&self) -> Option<tauri::WebviewWindow> {
            self.app.get_webview_window("main")
        }
    }

    impl Host for WinHost {
        fn wid(&self) -> isize {
            self.hwnd
        }

        fn update_view(&self, view: View) {
            let h = self.hwnd;
            let app = self.app.clone();
            let _ = self.app.run_on_main_thread(move || {
                let scale = app.get_webview_window("main").and_then(|w| w.scale_factor().ok()).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0);
                // SAFETY: our own window, on its thread
                unsafe {
                    if let Some(r) = view.device(scale) {
                        SetWindowPos(h as HWND, HWND_TOP, r.x, r.y, r.w, r.h, SWP_SHOWWINDOW | SWP_NOACTIVATE);
                    } else {
                        ShowWindow(h as HWND, SW_HIDE);
                    }
                }
            });
        }

        fn set_fullscreen(&self, on: bool) {
            if let Some(w) = self.window() {
                let _ = w.set_fullscreen(on);
            }
        }

        fn focus(&self) {
            if let Some(w) = self.window() {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub mod testing {
    use super::*;

    /// A host that records what it was asked (tests).
    #[derive(Default)]
    pub struct Recorder {
        pub scale: Mutex<f64>,
        pub placed: Mutex<Vec<DeviceRect>>,
        pub hidden: Mutex<usize>,
        pub fullscreen: Mutex<Vec<bool>>,
        pub focused: Mutex<usize>,
    }

    impl Recorder {
        pub fn at(scale: f64) -> Arc<Recorder> {
            Arc::new(Recorder { scale: Mutex::new(scale), ..Default::default() })
        }
    }

    impl Host for Arc<Recorder> {
        fn wid(&self) -> isize {
            0x5151
        }
        fn update_view(&self, view: View) {
            match view.device(*self.scale.lock().unwrap()) {
                Some(r) => self.placed.lock().unwrap().push(r),
                None => *self.hidden.lock().unwrap() += 1,
            }
        }
        fn set_fullscreen(&self, on: bool) {
            self.fullscreen.lock().unwrap().push(on);
        }
        fn focus(&self) {
            *self.focused.lock().unwrap() += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Recorder;
    use super::*;

    /// CSS → device pixels: edges rounded on their own; nothing for an
    /// empty area or a bad scale.
    #[test]
    fn css_pixels_become_device_pixels_edge_by_edge() {
        let r = ViewRect { x: 16.0, y: 56.5, w: 1168.0, h: 657.0 };
        assert_eq!(to_device(r, 1.0), Some(DeviceRect { x: 16, y: 57, w: 1168, h: 657 }), "y 56.5→57, bottom 713.5→714");
        assert_eq!(to_device(r, 1.5), Some(DeviceRect { x: 24, y: 85, w: 1752, h: 985 }), "150 %: 84.75→85, bottom 1070.25→1070");
        assert_eq!(to_device(r, 2.0), Some(DeviceRect { x: 32, y: 113, w: 2336, h: 1314 }));
        // the right edge is the neighbour's left edge, whatever the width rounds to
        let a = to_device(ViewRect { x: 0.0, y: 0.0, w: 10.3, h: 10.0 }, 1.25).unwrap();
        let b = to_device(ViewRect { x: 10.3, y: 0.0, w: 10.3, h: 10.0 }, 1.25).unwrap();
        assert_eq!(a.x + a.w, b.x);
        assert_eq!(to_device(ViewRect { x: 0.0, y: 0.0, w: 0.0, h: 100.0 }, 1.0), None, "nothing to show");
        assert_eq!(to_device(ViewRect { x: 0.0, y: 0.0, w: 0.2, h: 100.0 }, 1.0), None, "rounds to nothing");
        assert_eq!(to_device(r, 0.0), None);
        assert_eq!(to_device(r, f64::NAN), None);
        assert_eq!(to_device(ViewRect { x: f64::INFINITY, y: 0.0, w: 1.0, h: 1.0 }, 1.0), None);
    }

    /// The host is placed where the page says, at the window's scale; hidden
    /// when the page has no video area; placed again at a new scale (another
    /// display) without the page having to say anything.
    #[test]
    fn the_host_follows_the_page_and_the_scale() {
        let e = Embed::default();
        assert_eq!(e.wid(), None, "no window yet");
        assert!(e.set_view(Some(ViewRect { x: 1.0, y: 2.0, w: 3.0, h: 4.0 }), 1));
        let rec = Recorder::at(1.0);
        e.attach(Box::new(rec.clone()));
        assert_eq!(e.wid(), Some(0x5151));
        assert!(rec.placed.lock().unwrap().is_empty(), "attaching places nothing by itself");
        assert!(e.set_view(Some(ViewRect { x: 16.0, y: 100.0, w: 800.0, h: 450.0 }), 3));
        assert_eq!(rec.placed.lock().unwrap().last().copied(), Some(DeviceRect { x: 16, y: 100, w: 800, h: 450 }));
        assert!(!e.set_view(None, 2), "an older request (the page's commands may arrive out of order) changes nothing");
        assert_eq!(*rec.hidden.lock().unwrap(), 0);
        *rec.scale.lock().unwrap() = 2.0;
        e.replace();
        assert_eq!(rec.placed.lock().unwrap().last().copied(), Some(DeviceRect { x: 32, y: 200, w: 1600, h: 900 }), "the same view at the new scale");
        assert!(e.set_view(None, 4));
        assert_eq!(*rec.hidden.lock().unwrap(), 1);
        assert_eq!(e.view.current(), None);
        e.replace();
        assert_eq!(*rec.hidden.lock().unwrap(), 2, "still hidden");
        assert_eq!(rec.placed.lock().unwrap().len(), 2);
    }

    #[test]
    fn delayed_placement_and_dpi_callbacks_resolve_the_latest_view() {
        let e = Embed::default();
        let rec = Recorder::at(1.0);
        e.attach(Box::new(rec.clone()));
        let rect = ViewRect { x: 1.0, y: 2.0, w: 318.0, h: 179.0 };
        assert!(e.set_view(Some(rect), 1));
        // Hold the same view handle a queued WinHost callback receives.
        let delayed_placement = e.view.clone();
        assert!(e.set_view(None, 2));
        let delayed_hide = e.view.clone();
        rec.update_view(delayed_placement);
        assert_eq!(rec.placed.lock().unwrap().len(), 1, "a late placement cannot undo the hide");
        assert!(e.set_view(Some(rect), 3));
        *rec.scale.lock().unwrap() = 2.0;
        rec.update_view(delayed_hide);
        assert_eq!(rec.placed.lock().unwrap().last().copied(), to_device(rect, 2.0));
    }

    /// Full screen is set once per change, and nothing is asked when it does not change.
    #[test]
    fn fullscreen_changes_once_per_switch() {
        let e = Embed::default();
        let rec = Recorder::at(1.0);
        e.attach(Box::new(rec.clone()));
        assert!(!e.is_fullscreen());
        assert!(e.set_fullscreen(true));
        assert!(!e.set_fullscreen(true), "already");
        assert!(e.is_fullscreen());
        assert!(e.set_fullscreen(false));
        assert!(!e.set_fullscreen(false));
        assert_eq!(*rec.fullscreen.lock().unwrap(), vec![true, false]);
        e.focus();
        assert_eq!(*rec.focused.lock().unwrap(), 1);
    }
}
