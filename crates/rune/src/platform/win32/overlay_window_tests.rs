#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune_win32::Win32::Foundation::{HWND, LPARAM, WPARAM};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWL_EXSTYLE, GetForegroundWindow, GetWindowInfo, GetWindowLongPtrW, SW_SHOWNOACTIVATE, SendMessageW, ShowWindow,
    WINDOWINFO, WM_NCACTIVATE, WS_ACTIVECAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use winit::platform::windows::{
    Win32ChromeHook, Win32Next, create_standalone_hwnd, set_hwnd_chrome_hook, set_hwnd_overlay_hook,
};

use super::{Input, OverlayHook, OverlayWindow, sync_nc_active};
use crate::input::pointer_observer::FollowMode;
use crate::{KeyPolicy, OverlayInput, OverlayLevel, OverlaySupport};

#[derive(Default)]
struct LowerProbe {
    nc_activate_wparams: RefCell<Vec<WPARAM>>,
    nc_activate_lparams: RefCell<Vec<LPARAM>>,
}

impl LowerProbe {
    fn clear(&self) {
        self.nc_activate_wparams.borrow_mut().clear();
        self.nc_activate_lparams.borrow_mut().clear();
    }
}

struct LowerProbeHook(Rc<LowerProbe>);

impl Win32ChromeHook for LowerProbeHook {
    fn around_message(
        &self,
        _hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        next: &mut Win32Next<'_>,
    ) -> isize {
        if msg == WM_NCACTIVATE {
            self.0.nc_activate_wparams.borrow_mut().push(wparam);
            self.0.nc_activate_lparams.borrow_mut().push(lparam);
        }
        next.call()
    }
}

struct TestOverlayHwnd {
    hwnd: HWND,
    input: Rc<Input>,
    probe: Rc<LowerProbe>,
}

impl TestOverlayHwnd {
    fn new() -> Self {
        let raw = create_standalone_hwnd(
            WS_POPUP,
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            [40, 40, 200, 120],
            false,
        )
        .expect("create_standalone_hwnd failed");
        let hwnd = raw as HWND;

        let probe = Rc::new(LowerProbe::default());
        assert!(set_hwnd_chrome_hook(raw, Some(Rc::new(LowerProbeHook(Rc::clone(&probe))))));

        let input = Rc::new(Input {
            hwnd,
            regions: RefCell::default(),
            scale: Cell::new(1.0),
            clicks: RefCell::default(),
            captured: Cell::new(false),
            visible: Cell::new(false),
            input: Cell::new(OverlayInput::None),
            follow: Cell::new(FollowMode::None),
            level: OverlayLevel::Status,
            fading: Cell::new(false),
            backdrop_active: Cell::new(false),
            destroyed: Cell::new(false),
            message: None,
        });
        assert!(set_hwnd_overlay_hook(raw, Some(Rc::new(OverlayHook(Rc::clone(&input))))));

        // SAFETY: shows the popup without activating it on this thread.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        input.visible.set(true);

        Self { hwnd, input, probe }
    }
}

impl Drop for TestOverlayHwnd {
    fn drop(&mut self) {
        // SAFETY: destroys the test window owned by this thread (`WM_NCDESTROY` tears down hooks).
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

fn has_active_caption(hwnd: HWND) -> bool {
    // SAFETY: `WINDOWINFO` is a plain Win32 C struct whose `cbSize` is initialized before calling
    // `GetWindowInfo` on a live `hwnd` owned by this thread.
    unsafe {
        let mut info: WINDOWINFO = std::mem::zeroed();
        info.cbSize = size_of::<WINDOWINFO>() as u32;
        assert_ne!(GetWindowInfo(hwnd, &mut info), 0, "GetWindowInfo failed");
        (info.dwWindowStatus & WS_ACTIVECAPTION) != 0
    }
}

#[test]
fn backdrop_active_tracks_ws_activecaption_without_stealing_focus_or_tricking_winit() {
    let overlay = TestOverlayHwnd::new();

    assert!(
        !has_active_caption(overlay.hwnd),
        "newly shown non-activating overlay must not start with WS_ACTIVECAPTION",
    );
    // SAFETY: `GetActiveWindow` is thread-safe.
    assert_ne!(
        unsafe { GetActiveWindow() },
        overlay.hwnd,
        "non-activating overlay must not be the active window",
    );

    overlay.probe.clear();
    // SAFETY: `GetForegroundWindow` is safe on any thread.
    let fg_before = unsafe { GetForegroundWindow() };
    overlay.input.backdrop_active.set(true);
    // SAFETY: `overlay.hwnd` is a live visible window owned by this thread.
    unsafe { sync_nc_active(overlay.hwnd, true) };

    assert!(
        has_active_caption(overlay.hwnd),
        "enabling backdrop_active must set WS_ACTIVECAPTION for DWM live backdrop rendering",
    );
    // SAFETY: read-only Win32 focus/activation queries.
    unsafe {
        assert_eq!(
            GetForegroundWindow(),
            fg_before,
            "sync_nc_active(true) must not steal foreground focus",
        );
        assert_ne!(
            GetActiveWindow(),
            overlay.hwnd,
            "sync_nc_active(true) must not activate the overlay window",
        );
    }
    assert!(
        overlay.probe.nc_activate_wparams.borrow().is_empty(),
        "sync_nc_active(true) must call DefWindowProcW directly without routing through RuneWndProc",
    );

    overlay.probe.clear();
    // SAFETY: synchronous message delivery to a live window owned by this thread.
    let ret = unsafe { SendMessageW(overlay.hwnd, WM_NCACTIVATE, 0, 0) };
    assert_eq!(ret, 1, "WM_NCACTIVATE while backdrop_active must return 1 (TRUE)");
    assert_eq!(
        *overlay.probe.nc_activate_wparams.borrow(),
        vec![0],
        "lower hook must observe genuine wparam == 0",
    );
    assert_eq!(
        *overlay.probe.nc_activate_lparams.borrow(),
        vec![-1],
        "lower hook must receive lparam == -1 to avoid painting classic chrome",
    );
    assert!(
        has_active_caption(overlay.hwnd),
        "WS_ACTIVECAPTION must stay asserted after WM_NCACTIVATE(0) while backdrop_active is true",
    );

    overlay.probe.clear();
    overlay.input.backdrop_active.set(false);
    // SAFETY: `overlay.hwnd` is a live visible window owned by this thread.
    unsafe { sync_nc_active(overlay.hwnd, false) };
    assert!(
        !has_active_caption(overlay.hwnd),
        "disabling backdrop_active must clear WS_ACTIVECAPTION when the overlay is inactive",
    );
    assert!(
        overlay.probe.nc_activate_wparams.borrow().is_empty(),
        "sync_nc_active(false) must bypass RuneWndProc",
    );
}
thread_local! {
    static HOOKED: RefCell<Vec<(isize, u32, usize, isize)>> = const { RefCell::new(Vec::new()) };
}

const ANSWERED: u32 = rune_win32::Win32::UI::WindowsAndMessaging::WM_APP + 7;
const PASSED: u32 = rune_win32::Win32::UI::WindowsAndMessaging::WM_APP + 8;

fn app_hook(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if message < rune_win32::Win32::UI::WindowsAndMessaging::WM_APP {
        return None;
    }
    HOOKED.with_borrow_mut(|seen| seen.push((hwnd, message, wparam, lparam)));
    (message == ANSWERED).then_some(42)
}

struct LowerApp(Rc<RefCell<Vec<u32>>>);

impl Win32ChromeHook for LowerApp {
    fn around_message(&self, _hwnd: isize, msg: u32, _wparam: usize, _lparam: isize, next: &mut Win32Next<'_>) -> isize {
        if msg >= rune_win32::Win32::UI::WindowsAndMessaging::WM_APP {
            self.0.borrow_mut().push(msg);
        }
        next.call()
    }
}

#[test]
fn win32_message_hook_sees_messages_first_and_answers_or_passes_them() {
    let raw = create_standalone_hwnd(WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, [40, 40, 200, 120], false)
        .expect("create_standalone_hwnd failed");
    let hwnd = raw as HWND;
    let lower = Rc::new(RefCell::new(Vec::new()));
    assert!(set_hwnd_chrome_hook(raw, Some(Rc::new(LowerApp(Rc::clone(&lower))))));
    let input = Rc::new(Input {
        hwnd,
        regions: RefCell::default(),
        scale: Cell::new(1.0),
        clicks: RefCell::default(),
        captured: Cell::new(false),
        visible: Cell::new(false),
        input: Cell::new(OverlayInput::All),
        follow: Cell::new(FollowMode::None),
        level: OverlayLevel::Status,
        fading: Cell::new(false),
        backdrop_active: Cell::new(false),
        destroyed: Cell::new(false),
        message: Some(app_hook),
    });
    assert!(set_hwnd_overlay_hook(raw, Some(Rc::new(OverlayHook(input)))));
    HOOKED.with_borrow_mut(Vec::clear);

    // SAFETY: synchronous delivery to a live hidden window owned by this thread.
    let answered = unsafe { SendMessageW(hwnd, ANSWERED, 3, 4) };
    // SAFETY: as above.
    unsafe { SendMessageW(hwnd, PASSED, 5, 6) };

    assert_eq!(answered, 42, "the hook's answer is the message's result");
    assert_eq!(
        HOOKED.with_borrow(Clone::clone),
        vec![(raw, ANSWERED, 3, 4), (raw, PASSED, 5, 6)],
        "the hook sees both messages with their handle and parameters",
    );
    assert_eq!(*lower.borrow(), vec![PASSED], "an answered message never reaches Rune's own handling");
    // SAFETY: destroys the test window owned by this thread.
    unsafe { DestroyWindow(hwnd) };
}

#[test]
fn a_frame_keeps_the_clicks_a_window_takes() {
    const EVERYWHERE: [f32; 4] = [-1e6, -1e6, 2e6, 2e6];
    let raw = create_standalone_hwnd(WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, [40, 40, 200, 120], false)
        .expect("create_standalone_hwnd failed");
    let hwnd = raw as HWND;
    // SAFETY: reads a style of a live hidden window owned by this thread.
    let through = || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT != 0 };
    let window = OverlayWindow {
        watch: None,
        wake: None,
        input: Rc::new(Input {
            hwnd,
            regions: RefCell::default(),
            scale: Cell::new(1.0),
            clicks: RefCell::default(),
            captured: Cell::new(false),
            visible: Cell::new(true),
            input: Cell::new(OverlayInput::All),
            follow: Cell::new(FollowMode::None),
            level: OverlayLevel::Status,
            fading: Cell::new(false),
            backdrop_active: Cell::new(false),
            destroyed: Cell::new(false),
            message: None,
        }),
        observing: false,
        exclusion: OverlaySupport::Unknown,
        keys: KeyPolicy::None,
        layered_cpu: true,
    };

    window.input.switch(false);
    window.set_regions(&[], 1.5);
    assert!(!through(), "a window that takes every click has no use for regions");
    assert_eq!(window.input.scale.get(), 1.5);
    window.fade(100);
    window.set_regions(&[EVERYWHERE], 1.5);
    assert!(through(), "clicks pass through one that fades out");

    window.input.fading.set(false);
    window.input.input.set(OverlayInput::Regions);
    window.set_regions(&[EVERYWHERE], 1.0);
    assert!(!through(), "clicks land in a region");
    window.set_regions(&[], 1.0);
    assert!(through(), "and pass by outside them");
    drop(window);
    // SAFETY: destroys the test window owned by this thread.
    unsafe { DestroyWindow(hwnd) };
}
